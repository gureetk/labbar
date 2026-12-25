pub mod bar;
pub mod clipboard;
pub mod popup;
pub mod toplevels;
pub mod workspaces;

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        pointer::{
            AxisScroll, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, PointerEvent, PointerEventKind,
            PointerHandler,
        },
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        xdg::{
            XdgShell,
            popup::{Popup, PopupConfigure, PopupHandler},
            window::{Window, WindowConfigure, WindowHandler},
        },
    },
    shm::{Shm, ShmHandler},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, event_created_child,
    globals::GlobalList,
    protocol::{
        wl_callback::{self, WlCallback},
        wl_keyboard::{self, WlKeyboard},
        wl_output::{self, WlOutput},
        wl_pointer::WlPointer,
        wl_seat::WlSeat,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    ext::workspace::v1::client::{
        ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1},
        ext_workspace_handle_v1::{self, ExtWorkspaceHandleV1},
        ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
    },
    wp::{
        fractional_scale::v1::client::{
            wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
            wp_fractional_scale_v1::{self, WpFractionalScaleV1},
        },
        viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
    },
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};

use tokio::sync::mpsc;

use crate::backends::BackendEvent;
use crate::render::text::TextRenderer;
use crate::state::{AppState, BarHitTarget, PopupKind, Rect, UiAction};
use crate::ui::{PopupOutcome, bar_view};
use crate::wayland::{
    bar::BarSurface, clipboard::ClipboardState, popup::ActivePopup, toplevels::ToplevelsState,
    workspaces::WorkspacesState,
};

/// Linux evdev keycode for Escape (`KEY_ESC`).
const EVDEV_KEY_ESC: u32 = 1;

/// Tag distinguishing bar vs popup `wp_fractional_scale_v1` callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceRole {
    Bar,
    Popup,
}

/// Tags the `wl_display.sync` callback behind [`WaylandState::track_focus`].
struct FocusSettled;

/// Complete Wayland client state dispatched by `wayland_client::EventQueue`.
pub struct WaylandState {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    compositor: CompositorState,
    shm: Shm,
    layer_shell: LayerShell,
    xdg_shell: XdgShell,
    viewporter: Option<WpViewporter>,
    fractional_scale_mgr: Option<WpFractionalScaleManagerV1>,
    workspaces: WorkspacesState,
    toplevels: ToplevelsState,
    pub clipboard: ClipboardState,
    /// Focused window and its workspace when `track_focus` last looked.
    tracked_focus: Option<(u32, u32)>,
    focus_sync_pending: bool,

    primary_seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    keyboard: Option<WlKeyboard>,

    pub bar: BarSurface,
    /// Display the bar is on, once known.
    bar_output: Option<WlOutput>,
    /// The bar lost its display and waits for another one to appear.
    bar_lost: bool,
    bar_scroll: ScrollAccumulator,
    /// Whether the pointer is over the bar or the popover.
    pointer_inside: bool,
    pub popup: Option<ActivePopup>,
    pub app: AppState,
    pub text: TextRenderer,
    pub pending_actions: Vec<UiAction>,
}

impl WaylandState {
    pub fn new(
        globals: &GlobalList,
        qh: &QueueHandle<Self>,
        mut app: AppState,
        events: mpsc::UnboundedSender<BackendEvent>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let registry_state = RegistryState::new(globals);
        let output_state = OutputState::new(globals, qh);
        let seat_state = SeatState::new(globals, qh);
        let compositor = CompositorState::bind(globals, qh)?;
        let shm = Shm::bind(globals, qh)?;
        let layer_shell = LayerShell::bind(globals, qh)?;
        let xdg_shell = XdgShell::bind(globals, qh)?;

        let viewporter: Option<WpViewporter> = globals.bind(qh, 1..=1, ()).ok();
        let fractional_scale_mgr: Option<WpFractionalScaleManagerV1> =
            globals.bind(qh, 1..=1, ()).ok();
        let workspaces = WorkspacesState::bind(globals, qh);
        let toplevels = ToplevelsState::bind(globals, qh);
        let clipboard = ClipboardState::bind(globals, qh, events, &mut app);

        // Single bar on the compositor's default output (`output = None`).
        let bar = Self::create_bar(
            &compositor,
            &layer_shell,
            &shm,
            viewporter.as_ref(),
            fractional_scale_mgr.as_ref(),
            &app,
            None,
            qh,
        )?;

        let mut state = Self {
            registry_state,
            output_state,
            seat_state,
            compositor,
            shm,
            layer_shell,
            xdg_shell,
            viewporter,
            fractional_scale_mgr,
            workspaces,
            toplevels,
            clipboard,
            tracked_focus: None,
            focus_sync_pending: false,
            primary_seat: None,
            pointer: None,
            keyboard: None,
            bar,
            bar_output: None,
            bar_lost: false,
            bar_scroll: ScrollAccumulator::default(),
            pointer_inside: false,
            popup: None,
            app,
            text: TextRenderer::new(),
            pending_actions: Vec::new(),
        };
        // `new_seat` is only called for seats that show up later.
        if let Some(seat) = state.seat_state.seats().next() {
            state.adopt_seat(&seat, qh);
        }
        Ok(state)
    }

    /// Creates the bar's layer surface on `output`, or where the compositor prefers.
    #[allow(clippy::too_many_arguments)]
    fn create_bar(
        compositor: &CompositorState,
        layer_shell: &LayerShell,
        shm: &Shm,
        viewporter: Option<&WpViewporter>,
        fractional_scale_mgr: Option<&WpFractionalScaleManagerV1>,
        app: &AppState,
        output: Option<&WlOutput>,
        qh: &QueueHandle<Self>,
    ) -> Result<BarSurface, Box<dyn std::error::Error>> {
        let bar_height = app.theme.bar_surface_height();
        let surface = compositor.create_surface(qh);
        let viewport = viewporter.map(|vp| vp.get_viewport(&surface, qh, ()));
        let fractional_scale = fractional_scale_mgr
            .map(|fsm| fsm.get_fractional_scale(&surface, qh, SurfaceRole::Bar));

        let layer_surface =
            layer_shell.create_layer_surface(qh, surface, Layer::Top, Some("labbar"), output);
        layer_surface.set_anchor(Anchor::TOP | Anchor::LEFT | Anchor::RIGHT);
        layer_surface.set_size(0, bar_height);
        layer_surface.set_exclusive_zone(app.theme.exclusive_zone() as i32);
        layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer_surface.commit();

        BarSurface::new(layer_surface, viewport, fractional_scale, shm, bar_height)
    }

    /// Re-creates the bar on `output` after its previous surface went away.
    fn place_bar(&mut self, output: WlOutput, qh: &QueueHandle<Self>) {
        match Self::create_bar(
            &self.compositor,
            &self.layer_shell,
            &self.shm,
            self.viewporter.as_ref(),
            self.fractional_scale_mgr.as_ref(),
            &self.app,
            Some(&output),
            qh,
        ) {
            Ok(bar) => {
                self.bar = bar; // Rendered upon LayerShellHandler::configure.
                self.bar_output = Some(output);
                self.bar_lost = false;
            }
            Err(err) => log::error!("failed to re-create the bar: {err}"),
        }
    }

    /// Moves the bar to another display after the compositor removed it.
    ///
    /// Without another display, retries the same one if `retry_same` is set. Otherwise the bar
    /// comes back with the next display that is connected.
    fn relocate_bar(&mut self, retry_same: bool, qh: &QueueHandle<Self>) {
        self.bar.configured = false;
        self.bar_lost = true;
        self.close_popup();
        bar_view::clear_bar_hover(&mut self.app);

        let previous = self.bar_output.take();
        let other = self
            .output_state
            .outputs()
            .find(|output| Some(output) != previous.as_ref());
        match other.or(previous.filter(|_| retry_same)) {
            Some(output) => {
                log::info!("bar surface was removed; re-creating it");
                self.place_bar(output, qh);
            }
            None => log::info!("bar surface was removed; waiting for a display"),
        }
    }

    /// Strict dirty-flag rendering pass: only redraws surfaces whose state actually changed.
    ///
    /// Each surface draws at most once per compositor frame. Input that arrives faster only updates
    /// state, so the event loop stays free to run timers and backend tasks. The frame callback is
    /// requested with each draw, not in a loop, so an idle bar still causes no wakeups.
    pub fn render_if_dirty(&mut self, qh: &QueueHandle<Self>) {
        if self.app.bar_dirty && self.bar.configured && !self.bar.frame_pending {
            self.bar.render(&self.app, &mut self.text, qh);
            self.app.bar_dirty = false;
        }
        if self.app.popup_dirty {
            if let Some(popup) = self.popup.as_mut() {
                if popup.configured && !popup.frame_pending {
                    if !popup.sync_desired_size(&self.app, &self.xdg_shell) {
                        popup.render(&self.app, &mut self.text, qh);
                    }
                    self.app.popup_dirty = false;
                }
            } else {
                self.app.popup_dirty = false;
            }
        }
    }

    /// Opens `kind` anchored at `anchor_rect`, or closes it if the same popover is already open.
    pub fn toggle_popup(
        &mut self,
        kind: PopupKind,
        anchor_rect: Rect,
        serial: u32,
        qh: &QueueHandle<Self>,
    ) {
        if self.popup.as_ref().is_some_and(|p| p.kind == kind) {
            self.close_popup();
            return;
        }
        self.drop_popup();

        let Some(seat) = self.primary_seat.clone() else {
            log::warn!("cannot open popup: no wl_seat bound yet");
            self.set_bar_keyboard_focus(false);
            return;
        };

        // The popup grab does not move keyboard focus and blocks focus changes once it starts, so
        // the bar takes the focus first. Otherwise Esc would go to the window below.
        self.set_bar_keyboard_focus(true);

        match ActivePopup::open(
            kind,
            anchor_rect,
            self.bar.width,
            self.bar.scale_120,
            serial,
            &seat,
            &self.bar.layer_surface,
            &self.compositor,
            &self.xdg_shell,
            &self.shm,
            self.viewporter.as_ref(),
            self.fractional_scale_mgr.as_ref(),
            SurfaceRole::Popup,
            &self.app,
            qh,
        ) {
            Ok(mut active) => {
                self.app.active_popup = Some(kind);
                let open_actions = active.collect_open_actions(&self.app);
                self.pending_actions.extend(open_actions);
                self.popup = Some(active);
                self.app.popup_dirty = false; // Will render upon PopupHandler::configure
            }
            Err(err) => {
                log::error!("failed to open xdg_popup ({kind:?}): {err}");
                self.set_bar_keyboard_focus(false);
            }
        }
    }

    /// Closes the active popover, if any, and hands keyboard focus back to the compositor.
    pub fn close_popup(&mut self) {
        let was_open = self.popup.is_some();
        self.drop_popup();
        if was_open {
            self.set_bar_keyboard_focus(false);
        }
    }

    fn set_bar_keyboard_focus(&self, focus: bool) {
        if !self.bar.configured {
            return;
        }
        self.bar.layer_surface.set_keyboard_interactivity(if focus {
            KeyboardInteractivity::Exclusive
        } else {
            KeyboardInteractivity::None
        });
        self.bar.layer_surface.commit();
    }

    /// Destroys the active `xdg_popup` and immediately drops its dedicated `wl_shm` `SlotPool`.
    fn drop_popup(&mut self) {
        if let Some(mut active) = self.popup.take() {
            let cleanup = active.collect_close_actions();
            self.pending_actions.extend(cleanup);
            drop(active);
        }
        self.app.active_popup = None;
        self.app.popup_error = None;
        self.app.armed_confirm = None;
        self.app.popup_dirty = false;
    }

    /// Uses `seat` from now on if there is no other one.
    fn adopt_seat(&mut self, seat: &WlSeat, qh: &QueueHandle<Self>) {
        if self.primary_seat.is_none() {
            self.primary_seat = Some(seat.clone());
            self.clipboard.follow_seat(seat, qh);
        }
    }

    /// Returns the primary bound `wl_seat`, if available.
    pub fn primary_seat(&self) -> Option<&WlSeat> {
        self.primary_seat.as_ref()
    }

    /// Requests activation of workspace `id` via `ext_workspace_v1` (no-op if absent).
    pub fn activate_workspace(&self, id: u32) {
        self.workspaces.activate_workspace(id);
    }

    /// Toggles minimize/focus state for toplevel `id` via `zwlr_foreign_toplevel_manager_v1`.
    pub fn toggle_toplevel(&self, id: u32, seat: &WlSeat) {
        self.toplevels.toggle_toplevel(id, seat);
    }

    /// Requests closing toplevel `id` via `zwlr_foreign_toplevel_manager_v1`.
    pub fn close_toplevel(&self, id: u32) {
        self.toplevels.close_toplevel(id);
    }

    /// Call once the compositor has announced the windows that were open before `labbar` started.
    pub fn mark_started(&mut self) {
        self.toplevels.mark_started();
    }

    /// Notices when another window or workspace takes the focus, to learn which workspace the
    /// focused window is on.
    ///
    /// The compositor reports windows and workspaces separately, and the two reports can arrive in
    /// separate reads. The answer to `wl_display.sync` comes after both.
    fn track_focus(&mut self, conn: &Connection, qh: &QueueHandle<Self>) {
        let focus = self.app.focused_toplevel();
        if focus == self.tracked_focus {
            return;
        }
        self.tracked_focus = focus;
        if focus.is_some() && !self.focus_sync_pending {
            conn.display().sync(qh, FocusSettled);
            self.focus_sync_pending = true;
        }
    }

    fn handle_bar_pointer_event(&mut self, event: &PointerEvent) {
        let (x, y) = (event.position.0 as f32, event.position.1 as f32);

        // A slider drag that wandered onto the bar still belongs to the popover.
        if let Some(popup) = self.popup.as_ref().filter(|p| p.view.is_dragging()) {
            let (left, top) = (popup.position.0 as f32, popup.position.1 as f32);
            if !matches!(event.kind, PointerEventKind::Leave { .. }) {
                self.apply_popup_pointer(&event.kind, x - left, y - top);
            }
            return;
        }

        match event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                bar_view::update_bar_hover(&mut self.app, &self.bar.layout, x, y);
            }
            PointerEventKind::Leave { .. } => {
                bar_view::clear_bar_hover(&mut self.app);
            }
            PointerEventKind::Press { button, serial, .. } => {
                let Some((rect, target)) = self.bar.hit_test(x, y) else {
                    return;
                };
                self.dispatch_bar_click(target, rect, button, serial);
            }
            PointerEventKind::Axis { vertical, .. } => {
                let Some((_, target)) = self.bar.hit_test(x, y) else {
                    return;
                };
                let steps = self.bar_scroll.push(target, vertical);
                if steps == 0.0 {
                    return;
                }
                match target {
                    BarHitTarget::Volume => {
                        self.pending_actions
                            .push(UiAction::AudioAdjustSinkVolume(steps * 0.05));
                    }
                    // Both open the popover with the brightness slider.
                    BarHitTarget::Battery | BarHitTarget::ControlCenter => {
                        self.pending_actions
                            .push(UiAction::AdjustDisplayBrightness(steps * 0.05));
                    }
                    _ => {}
                }
            }
            PointerEventKind::Release { .. } => {}
        }
    }

    fn dispatch_bar_click(&mut self, target: BarHitTarget, rect: Rect, button: u32, serial: u32) {
        match (target, button) {
            (BarHitTarget::Apps, BTN_LEFT) => self.pending_actions.push(UiAction::SpawnLauncher),
            (BarHitTarget::Workspace(id), BTN_LEFT) => {
                self.pending_actions.push(UiAction::ActivateWorkspace(id));
            }
            (BarHitTarget::Toplevel(id), BTN_LEFT) => {
                self.pending_actions.push(UiAction::ToggleToplevel(id));
            }
            (BarHitTarget::Toplevel(id), BTN_MIDDLE) => {
                self.pending_actions.push(UiAction::CloseToplevel(id));
            }
            (BarHitTarget::Clock, BTN_LEFT) => {
                self.pending_actions.push(UiAction::TogglePopup {
                    kind: PopupKind::Calendar,
                    anchor_rect: rect,
                    serial,
                });
            }
            (BarHitTarget::Clock, BTN_RIGHT) => {
                self.pending_actions.push(UiAction::SpawnNotifications);
            }
            (BarHitTarget::Dnd, BTN_LEFT) => {
                self.pending_actions.push(UiAction::ToggleDnd);
            }
            (BarHitTarget::Clipboard, BTN_LEFT) => {
                self.pending_actions.push(UiAction::TogglePopup {
                    kind: PopupKind::Clipboard,
                    anchor_rect: rect,
                    serial,
                });
            }
            (BarHitTarget::Wifi, BTN_LEFT) => {
                self.pending_actions.push(UiAction::TogglePopup {
                    kind: PopupKind::Wifi,
                    anchor_rect: rect,
                    serial,
                });
            }
            (BarHitTarget::Wifi, BTN_RIGHT) => {
                let next = !self.app.wifi.powered;
                self.pending_actions.push(UiAction::WifiSetPowered(next));
            }
            (BarHitTarget::Bluetooth, BTN_LEFT) => {
                self.pending_actions.push(UiAction::TogglePopup {
                    kind: PopupKind::Bluetooth,
                    anchor_rect: rect,
                    serial,
                });
            }
            (BarHitTarget::Bluetooth, BTN_RIGHT) => {
                let next = !self.app.bluetooth.powered;
                self.pending_actions.push(UiAction::BtSetPowered(next));
            }
            (BarHitTarget::Volume, BTN_LEFT) => {
                self.pending_actions.push(UiAction::TogglePopup {
                    kind: PopupKind::Audio,
                    anchor_rect: rect,
                    serial,
                });
            }
            (BarHitTarget::Volume, BTN_RIGHT) => {
                self.pending_actions.push(UiAction::AudioToggleSinkMute);
            }
            (BarHitTarget::Battery | BarHitTarget::ControlCenter, BTN_LEFT) => {
                self.pending_actions.push(UiAction::TogglePopup {
                    kind: PopupKind::ControlCenter,
                    anchor_rect: rect,
                    serial,
                });
            }
            _ => {}
        }
    }

    fn handle_popup_pointer_event(&mut self, event: &PointerEvent) {
        let (x, y) = (event.position.0 as f32, event.position.1 as f32);
        self.apply_popup_pointer(&event.kind, x, y);
    }

    /// Ends a slider drag whose button release will never arrive because the pointer left labbar.
    ///
    /// Compositors keep sending events to the pressed surface during a drag, or move the pointer
    /// from the popover to the bar. Being over neither means that the drag is over.
    pub fn finish_orphaned_drag(&mut self) {
        if self.pointer_inside {
            return;
        }
        if let Some(popup) = self.popup.as_mut().filter(|p| p.view.is_dragging()) {
            let (x, y) = popup.last_pointer;
            let outcome = popup.view.on_pointer_up(x, y, BTN_LEFT, &self.app);
            self.apply_popup_outcome(outcome);
        }
    }

    fn apply_popup_pointer(&mut self, kind: &PointerEventKind, x: f32, y: f32) {
        let Some(popup) = self.popup.as_mut() else {
            return;
        };
        let outcome = match *kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                popup.last_pointer = (x, y);
                popup.pointer_over = true;
                popup.view.on_pointer_move(x, y, &self.app)
            }
            PointerEventKind::Leave { .. } => {
                popup.pointer_over = false;
                popup.view.on_pointer_leave()
            }
            PointerEventKind::Press { button, .. } => {
                popup.view.on_pointer_down(x, y, button, &self.app)
            }
            PointerEventKind::Release { button, .. } => {
                popup.view.on_pointer_up(x, y, button, &self.app)
            }
            PointerEventKind::Axis { vertical, .. } => {
                let dy = if vertical.absolute.abs() > 0.0 {
                    vertical.absolute as f32
                } else if vertical.value120 != 0 {
                    (vertical.value120 as f32 / 120.0) * 24.0
                } else {
                    (vertical.discrete as f32) * 24.0
                };
                popup.view.on_scroll(dy, &self.app)
            }
        };
        self.apply_popup_outcome(outcome);
    }

    fn apply_popup_outcome(&mut self, outcome: PopupOutcome) {
        if outcome.dirty {
            self.app.popup_dirty = true;
        }
        self.pending_actions.extend(outcome.actions);
    }
}

/// Touchpad distance, in logical pixels, that counts as one wheel notch.
const TOUCHPAD_PIXELS_PER_STEP: f64 = 20.0;
/// Units per wheel notch in `wl_pointer.axis_value120`.
const UNITS_PER_STEP: f64 = 120.0;

/// Turns wheel and touchpad scrolling over a bar widget into whole steps.
///
/// Touchpads and high-resolution wheels send many small events per gesture, so the distance adds
/// up here until it is worth a step.
#[derive(Debug, Default)]
struct ScrollAccumulator {
    target: Option<BarHitTarget>,
    units: f64,
}

impl ScrollAccumulator {
    /// Adds one vertical scroll event over `target` and returns the completed steps
    /// (`+1.0` = scroll up / increase).
    fn push(&mut self, target: BarHitTarget, axis: AxisScroll) -> f32 {
        let units = if axis.value120 != 0 {
            f64::from(axis.value120)
        } else if axis.discrete != 0 {
            f64::from(axis.discrete) * UNITS_PER_STEP
        } else {
            axis.absolute * (UNITS_PER_STEP / TOUCHPAD_PIXELS_PER_STEP)
        };

        // Leftover distance only carries over within one gesture.
        if self.target != Some(target) || self.units * units < 0.0 {
            self.units = 0.0;
        }
        self.target = Some(target);
        self.units += units;

        let steps = (self.units / UNITS_PER_STEP).trunc();
        self.units -= steps * UNITS_PER_STEP;
        if axis.stop {
            self.units = 0.0;
        }
        if steps == 0.0 { 0.0 } else { -steps as f32 }
    }
}

// ---------------------------------------------------------------------------
// smithay-client-toolkit 0.21.1 Handler Implementations
// ---------------------------------------------------------------------------

impl CompositorHandler for WaylandState {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &WlSurface,
        new_factor: i32,
    ) {
        // Only apply integer scale when fractional-scale protocol is unavailable.
        if self.fractional_scale_mgr.is_some() {
            return;
        }
        let scale_120 = (new_factor.max(1) as u32) * 120;
        if surface == self.bar.wl_surface() && self.bar.set_scale_120(scale_120) {
            self.app.bar_dirty = true;
        } else if let Some(popup) = self.popup.as_mut()
            && surface == popup.wl_surface()
            && popup.scale_120 != scale_120
        {
            popup.scale_120 = scale_120;
            self.app.popup_dirty = true;
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &WlSurface,
        _time: u32,
    ) {
        if surface == self.bar.wl_surface() {
            self.bar.frame_pending = false;
        } else if let Some(popup) = self.popup.as_mut()
            && surface == popup.wl_surface()
        {
            popup.frame_pending = false;
        }
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &WlSurface,
        output: &WlOutput,
    ) {
        if surface == self.bar.wl_surface() {
            self.bar_output = Some(output.clone());
        }
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &WlSurface,
        _output: &WlOutput,
    ) {
    }
}

impl OutputHandler for WaylandState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _conn: &Connection, qh: &QueueHandle<Self>, output: WlOutput) {
        if self.bar_lost {
            self.place_bar(output, qh);
        }
    }

    fn update_output(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _output: WlOutput) {}

    fn output_destroyed(&mut self, _conn: &Connection, qh: &QueueHandle<Self>, output: WlOutput) {
        // labwc drops the bar together with its display, without a layer surface `closed` event.
        if self.bar_output.as_ref() == Some(&output) {
            self.relocate_bar(false, qh);
        }
    }
}

impl ShmHandler for WaylandState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl LayerShellHandler for WaylandState {
    fn closed(&mut self, _conn: &Connection, qh: &QueueHandle<Self>, layer: &LayerSurface) {
        if *layer == self.bar.layer_surface {
            // A surface that was refused before it was ever shown is not retried right away.
            let was_shown = self.bar.configured;
            self.relocate_bar(was_shown, qh);
        }
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let new_w = configure.new_size.0;
        let new_h = if configure.new_size.1 > 0 {
            configure.new_size.1
        } else {
            self.app.theme.bar_surface_height()
        };

        if !self.bar.configured || self.bar.width != new_w || self.bar.height != new_h {
            self.bar.width = new_w;
            self.bar.height = new_h;
            self.bar.configured = true;
            self.bar.frame_pending = false;
            self.app.bar_dirty = true;
        }
    }
}

impl PopupHandler for WaylandState {
    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        popup: &Popup,
        config: PopupConfigure,
    ) {
        let Some(active) = self.popup.as_mut() else {
            return;
        };
        if active.popup != *popup {
            return;
        }
        if config.width > 0 {
            active.width = config.width as u32;
        }
        if config.height > 0 {
            active.height = config.height as u32;
        }
        active.position = config.position;
        active.configured = true;
        active.frame_pending = false;
        self.app.popup_dirty = true;
    }

    fn done(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, popup: &Popup) {
        if self
            .popup
            .as_ref()
            .is_some_and(|active| active.popup == *popup)
        {
            self.close_popup();
        }
    }
}

impl WindowHandler for WaylandState {
    fn request_close(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _window: &Window) {}

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _window: &Window,
        _configure: WindowConfigure,
        _serial: u32,
    ) {
    }
}

impl SeatHandler for WaylandState {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _conn: &Connection, qh: &QueueHandle<Self>, seat: WlSeat) {
        self.adopt_seat(&seat, qh);
    }

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        self.adopt_seat(&seat, qh);
        if capability == Capability::Pointer && self.pointer.is_none() {
            match self.seat_state.get_pointer(qh, &seat) {
                Ok(ptr) => self.pointer = Some(ptr),
                Err(err) => log::warn!("failed to bind wl_pointer: {err}"),
            }
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            // Raw wl_keyboard listener avoids pulling in libxkbcommon; we only listen for KEY_ESC.
            self.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer
            && let Some(ptr) = self.pointer.take()
        {
            ptr.release();
            self.pointer_inside = false;
        }
        if capability == Capability::Keyboard
            && let Some(kbd) = self.keyboard.take()
        {
            kbd.release();
        }
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, seat: WlSeat) {
        if self.primary_seat.as_ref() == Some(&seat) {
            self.primary_seat = None;
            self.clipboard.unfollow_seat();
        }
    }
}

impl PointerHandler for WaylandState {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            match event.kind {
                PointerEventKind::Enter { .. } => self.pointer_inside = true,
                PointerEventKind::Leave { .. } => self.pointer_inside = false,
                _ => {}
            }
            if event.surface == *self.bar.wl_surface() {
                self.handle_bar_pointer_event(event);
            } else if self
                .popup
                .as_ref()
                .is_some_and(|p| event.surface == *p.wl_surface())
            {
                self.handle_popup_pointer_event(event);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Direct Protocol Dispatches (wl_keyboard, wp_viewporter, wp_fractional_scale)
// ---------------------------------------------------------------------------

impl Dispatch<WlKeyboard, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &WlKeyboard,
        event: wl_keyboard::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key: EVDEV_KEY_ESC,
            state: WEnum::Value(wl_keyboard::KeyState::Pressed),
            ..
        } = event
            && state.popup.is_some()
        {
            state.close_popup();
        }
    }
}

impl Dispatch<WpViewporter, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WpViewporter,
        _event: wayland_protocols::wp::viewporter::client::wp_viewporter::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpViewport, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WpViewport,
        _event: wayland_protocols::wp::viewporter::client::wp_viewport::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpFractionalScaleManagerV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WpFractionalScaleManagerV1,
        _event: wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpFractionalScaleV1, SurfaceRole> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        role: &SurfaceRole,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            let scale_120 = scale.max(120);
            match role {
                SurfaceRole::Bar => {
                    if state.bar.set_scale_120(scale_120) {
                        state.app.bar_dirty = true;
                    }
                }
                SurfaceRole::Popup => {
                    if let Some(popup) = state.popup.as_mut()
                        && popup.scale_120 != scale_120
                    {
                        popup.scale_120 = scale_120;
                        state.app.popup_dirty = true;
                    }
                }
            }
        }
    }
}

impl Dispatch<ExtWorkspaceManagerV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &ExtWorkspaceManagerV1,
        event: ext_workspace_manager_v1::Event,
        _data: &(),
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        state.workspaces.handle_manager_event(event, &mut state.app);
        state.track_focus(conn, qh);
    }

    event_created_child!(WaylandState, ExtWorkspaceManagerV1, [
        ext_workspace_manager_v1::EVT_WORKSPACE_GROUP_OPCODE => (ExtWorkspaceGroupHandleV1, ()),
        ext_workspace_manager_v1::EVT_WORKSPACE_OPCODE => (ExtWorkspaceHandleV1, ()),
    ]);
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &ExtWorkspaceGroupHandleV1,
        event: ext_workspace_group_handle_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.workspaces.handle_group_event(proxy, event);
    }
}

impl Dispatch<ExtWorkspaceHandleV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &ExtWorkspaceHandleV1,
        event: ext_workspace_handle_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.workspaces.handle_workspace_event(proxy, event);
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.toplevels.handle_manager_event(event, &mut state.app);
    }

    event_created_child!(WaylandState, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _data: &(),
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        state
            .toplevels
            .handle_toplevel_event(proxy, event, &mut state.app);
        state.track_focus(conn, qh);
    }
}

impl Dispatch<WlCallback, FocusSettled> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &WlCallback,
        event: wl_callback::Event,
        _data: &FocusSettled,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.focus_sync_pending = false;
            // An open popover holds the keyboard. labwc then keeps the last window marked as
            // focused, even after a switch to another workspace.
            if state.popup.is_none() {
                state.toplevels.file_focused(&mut state.app);
            }
        }
    }
}

delegate_registry!(WaylandState);

impl ProvidesRegistryState for WaylandState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_dispatch2!(WaylandState);

#[cfg(test)]
mod tests {
    use super::*;

    fn axis(absolute: f64, value120: i32) -> AxisScroll {
        AxisScroll {
            absolute,
            value120,
            ..AxisScroll::default()
        }
    }

    #[test]
    fn scroll_accumulator_steps_once_per_wheel_notch() {
        let mut scroll = ScrollAccumulator::default();
        // Wheels report pixels too; `value120` wins. Up is positive.
        assert_eq!(scroll.push(BarHitTarget::Volume, axis(-15.0, -120)), 1.0);
        assert_eq!(scroll.push(BarHitTarget::Volume, axis(15.0, 120)), -1.0);

        let discrete_up = AxisScroll {
            discrete: -2,
            ..AxisScroll::default()
        };
        assert_eq!(scroll.push(BarHitTarget::Volume, discrete_up), 2.0);

        // A high-resolution wheel sends one notch in small parts.
        let steps: f32 = (0..8)
            .map(|_| scroll.push(BarHitTarget::Volume, axis(-1.9, -15)))
            .sum();
        assert_eq!(steps, 1.0);
    }

    #[test]
    fn scroll_accumulator_adds_up_touchpad_distance() {
        let swipe = |scroll: &mut ScrollAccumulator, events: usize, pixels: f64| -> f32 {
            (0..events)
                .map(|_| scroll.push(BarHitTarget::Volume, axis(pixels, 0)))
                .sum()
        };

        // The same distance gives the same steps, fast or slow.
        assert_eq!(swipe(&mut ScrollAccumulator::default(), 10, 6.0), -3.0);
        assert_eq!(swipe(&mut ScrollAccumulator::default(), 120, 0.5), -3.0);

        // Leftover distance is dropped on a new direction, another widget, or a finished gesture.
        let mut scroll = ScrollAccumulator::default();
        assert_eq!(scroll.push(BarHitTarget::Volume, axis(19.0, 0)), 0.0);
        assert_eq!(scroll.push(BarHitTarget::Volume, axis(-19.0, 0)), 0.0);
        assert_eq!(scroll.push(BarHitTarget::Battery, axis(-19.0, 0)), 0.0);
        let stop = AxisScroll {
            stop: true,
            ..AxisScroll::default()
        };
        assert_eq!(scroll.push(BarHitTarget::Battery, stop), 0.0);
        assert_eq!(scroll.push(BarHitTarget::Battery, axis(-19.0, 0)), 0.0);
    }
}
