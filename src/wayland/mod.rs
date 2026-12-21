pub mod bar;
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
        wl_keyboard::{self, WlKeyboard},
        wl_output,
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

use crate::render::text::TextRenderer;
use crate::state::{AppState, BarHitTarget, PopupKind, Rect, UiAction};
use crate::ui::bar_view;
use crate::wayland::{
    bar::BarSurface, popup::ActivePopup, toplevels::ToplevelsState, workspaces::WorkspacesState,
};

/// Linux evdev keycode for Escape (`KEY_ESC`).
const EVDEV_KEY_ESC: u32 = 1;

/// Tag distinguishing bar vs popup `wp_fractional_scale_v1` callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceRole {
    Bar,
    Popup,
}

/// Complete Wayland client state dispatched by `wayland_client::EventQueue`.
pub struct WaylandState {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    compositor: CompositorState,
    shm: Shm,
    #[allow(dead_code)]
    layer_shell: LayerShell,
    xdg_shell: XdgShell,
    viewporter: Option<WpViewporter>,
    fractional_scale_mgr: Option<WpFractionalScaleManagerV1>,
    workspaces: WorkspacesState,
    toplevels: ToplevelsState,

    primary_seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    keyboard: Option<WlKeyboard>,

    pub bar: BarSurface,
    pub popup: Option<ActivePopup>,
    pub app: AppState,
    pub text: TextRenderer,
    pub pending_actions: Vec<UiAction>,
    pub should_exit: bool,
}

impl WaylandState {
    pub fn new(
        globals: &GlobalList,
        qh: &QueueHandle<Self>,
        app: AppState,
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

        let bar_height = app.theme.bar_surface_height();
        let surface = compositor.create_surface(qh);
        let viewport = viewporter
            .as_ref()
            .map(|vp| vp.get_viewport(&surface, qh, ()));
        let fractional_scale = fractional_scale_mgr
            .as_ref()
            .map(|fsm| fsm.get_fractional_scale(&surface, qh, SurfaceRole::Bar));

        // Single bar on compositor's default output (`output = None`).
        let layer_surface =
            layer_shell.create_layer_surface(qh, surface, Layer::Top, Some("labbar"), None);
        layer_surface.set_anchor(Anchor::TOP | Anchor::LEFT | Anchor::RIGHT);
        layer_surface.set_size(0, bar_height);
        layer_surface.set_exclusive_zone(app.theme.exclusive_zone() as i32);
        layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer_surface.commit();

        let bar = BarSurface::new(layer_surface, viewport, fractional_scale, &shm, bar_height)?;

        Ok(Self {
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
            primary_seat: None,
            pointer: None,
            keyboard: None,
            bar,
            popup: None,
            app,
            text: TextRenderer::new(),
            pending_actions: Vec::new(),
            should_exit: false,
        })
    }

    /// Strict dirty-flag rendering pass: only redraws surfaces whose state actually changed.
    pub fn render_if_dirty(&mut self) {
        if self.app.bar_dirty && self.bar.configured {
            self.bar.render(&self.app, &mut self.text);
            self.app.bar_dirty = false;
        }
        if self.app.popup_dirty {
            if let Some(popup) = self.popup.as_mut() {
                if popup.configured {
                    if !popup.sync_desired_size(&self.app, &self.xdg_shell) {
                        popup.render(&self.app, &mut self.text);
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
        let was_same = self.popup.as_ref().is_some_and(|p| p.kind == kind);
        self.close_popup();
        if was_same {
            return;
        }

        let Some(seat) = self.primary_seat.clone() else {
            log::warn!("cannot open popup: no wl_seat bound yet");
            return;
        };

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
            }
        }
    }

    /// Destroys the active `xdg_popup` and immediately drops its dedicated `wl_shm` `SlotPool`.
    pub fn close_popup(&mut self) {
        if let Some(mut active) = self.popup.take() {
            let cleanup = active.collect_close_actions();
            self.pending_actions.extend(cleanup);
            drop(active);
        }
        self.app.active_popup = None;
        self.app.armed_confirm = None;
        self.app.popup_dirty = false;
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

    fn handle_bar_pointer_event(&mut self, event: &PointerEvent) {
        let (x, y) = (event.position.0 as f32, event.position.1 as f32);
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
                let steps = scroll_steps(vertical);
                if steps == 0.0 {
                    return;
                }
                match target {
                    BarHitTarget::Volume => {
                        self.pending_actions
                            .push(UiAction::AudioAdjustSinkVolume(steps * 0.05));
                    }
                    BarHitTarget::Brightness => {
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
                self.pending_actions.push(UiAction::SpawnNotifications);
            }
            (BarHitTarget::Dnd, BTN_LEFT) => {
                self.pending_actions.push(UiAction::ToggleDnd);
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
            (
                BarHitTarget::Brightness | BarHitTarget::Battery | BarHitTarget::ControlCenter,
                BTN_LEFT,
            ) => {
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
        let Some(popup) = self.popup.as_mut() else {
            return;
        };
        let (x, y) = (event.position.0 as f32, event.position.1 as f32);
        let outcome = match event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                popup.view.on_pointer_move(x, y, &self.app)
            }
            PointerEventKind::Leave { .. } => popup.view.on_pointer_leave(),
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

        if outcome.dirty {
            self.app.popup_dirty = true;
        }
        self.pending_actions.extend(outcome.actions);
    }
}

/// Converts a Wayland vertical axis scroll into signed step units (`+1.0` = scroll up / increase).
fn scroll_steps(axis: AxisScroll) -> f32 {
    if axis.value120 != 0 {
        -(axis.value120 as f32) / 120.0
    } else if axis.discrete != 0 {
        -(axis.discrete as f32)
    } else if axis.absolute.abs() >= 1.0 {
        if axis.absolute < 0.0 { 1.0 } else { -1.0 }
    } else {
        0.0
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
        } else if let Some(popup) = self.popup.as_mut() {
            if surface == popup.wl_surface() && popup.scale_120 != scale_120 {
                popup.scale_120 = scale_120;
                self.app.popup_dirty = true;
            }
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
        _surface: &WlSurface,
        _time: u32,
    ) {
        // Intentionally empty: labbar never runs a continuous frame callback loop (0% idle CPU).
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for WaylandState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }
}

impl ShmHandler for WaylandState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl LayerShellHandler for WaylandState {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _layer: &LayerSurface) {
        self.close_popup();
        self.should_exit = true;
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
        active.configured = true;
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

    fn new_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, seat: WlSeat) {
        if self.primary_seat.is_none() {
            self.primary_seat = Some(seat);
        }
    }

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        if self.primary_seat.is_none() {
            self.primary_seat = Some(seat.clone());
        }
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
        if capability == Capability::Pointer {
            if let Some(ptr) = self.pointer.take() {
                ptr.release();
            }
        }
        if capability == Capability::Keyboard {
            if let Some(kbd) = self.keyboard.take() {
                kbd.release();
            }
        }
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, seat: WlSeat) {
        if self.primary_seat.as_ref() == Some(&seat) {
            self.primary_seat = None;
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
        {
            if state.popup.is_some() {
                state.close_popup();
            }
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
                    if let Some(popup) = state.popup.as_mut() {
                        if popup.scale_120 != scale_120 {
                            popup.scale_120 = scale_120;
                            state.app.popup_dirty = true;
                        }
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
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.workspaces.handle_manager_event(event, &mut state.app);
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
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state
            .toplevels
            .handle_toplevel_event(proxy, event, &mut state.app);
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

    #[test]
    fn scroll_steps_prefers_value120_and_inverts_up_to_positive() {
        let up = AxisScroll {
            value120: -120,
            ..AxisScroll::default()
        };
        assert_eq!(scroll_steps(up), 1.0);

        let down = AxisScroll {
            value120: 120,
            ..AxisScroll::default()
        };
        assert_eq!(scroll_steps(down), -1.0);

        let discrete_up = AxisScroll {
            discrete: -2,
            ..AxisScroll::default()
        };
        assert_eq!(scroll_steps(discrete_up), 2.0);
    }
}
