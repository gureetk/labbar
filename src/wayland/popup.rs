use smithay_client_toolkit::{
    compositor::{CompositorState, FrameCallbackData, SurfaceData},
    shell::{
        wlr_layer::LayerSurface,
        xdg::{
            XdgPositioner, XdgShell,
            popup::{Popup, PopupData},
        },
    },
    shm::{Shm, slot::SlotPool},
};
use tiny_skia::{Color, Pixmap};
use wayland_client::{
    Dispatch, Proxy, QueueHandle,
    protocol::{wl_callback::WlCallback, wl_seat::WlSeat, wl_shm, wl_surface::WlSurface},
};
use wayland_protocols::{
    wp::{
        fractional_scale::v1::client::{
            wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
            wp_fractional_scale_v1::WpFractionalScaleV1,
        },
        viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
    },
    xdg::shell::client::{xdg_popup, xdg_positioner, xdg_surface},
};

use crate::render::{blit_pixmap_to_argb8888, text::TextRenderer};
use crate::state::{AppState, PopupKind, Rect, UiAction};
use crate::ui::{PopupView, create_popup_view, widgets::MAX_POPUP_HEIGHT};

/// Clamps logical popover dimensions to valid non-zero bounds capped at [`MAX_POPUP_HEIGHT`].
pub fn clamp_popup_size(width: u32, height: u32) -> (u32, u32) {
    (width.max(1), height.clamp(1, MAX_POPUP_HEIGHT))
}

/// Which corner or edge of the clicked widget the popover hangs from, and which way it grows.
fn placement(
    kind: PopupKind,
    anchor_rect: Rect,
    bar_width: u32,
) -> (xdg_positioner::Anchor, xdg_positioner::Gravity) {
    use xdg_positioner::{Anchor, Gravity};

    if kind == PopupKind::Calendar {
        // The clock sits in the middle of the bar.
        return (Anchor::Bottom, Gravity::Bottom);
    }
    // Right-side widgets align their popup's top-right corner with the widget's bottom-right.
    let is_right_half = anchor_rect.x + anchor_rect.width * 0.5 >= (bar_width as f32) * 0.5;
    if is_right_half {
        (Anchor::BottomRight, Gravity::BottomLeft)
    } else {
        (Anchor::BottomLeft, Gravity::BottomRight)
    }
}

fn build_positioner(
    xdg_shell: &XdgShell,
    kind: PopupKind,
    width: u32,
    height: u32,
    anchor_rect: Rect,
    bar_width: u32,
) -> Result<XdgPositioner, Box<dyn std::error::Error>> {
    let positioner = XdgPositioner::new(xdg_shell)?;
    positioner.set_size(width as i32, height as i32);

    let (ax, ay, aw, ah) = anchor_rect.to_anchor_i32();
    positioner.set_anchor_rect(ax, ay, aw, ah);

    let (anchor, gravity) = placement(kind, anchor_rect, bar_width);
    positioner.set_anchor(anchor);
    positioner.set_gravity(gravity);
    positioner.set_offset(0, 6);
    positioner.set_constraint_adjustment(
        xdg_positioner::ConstraintAdjustment::SlideX
            | xdg_positioner::ConstraintAdjustment::SlideY
            | xdg_positioner::ConstraintAdjustment::FlipY,
    );
    Ok(positioner)
}

/// Ephemeral native `xdg_popup` and its **dedicated** `wl_shm` `SlotPool`.
///
/// Dropping `ActivePopup` immediately destroys `xdg_popup`, `xdg_surface`, `wl_surface`,
/// `wp_viewport`, `wp_fractional_scale`, and unmaps/closes the popup's shm pool (zero idle RAM).
pub struct ActivePopup {
    pub kind: PopupKind,
    pub popup: Popup,
    viewport: Option<WpViewport>,
    fractional_scale: Option<WpFractionalScaleV1>,
    pool: SlotPool,
    pub view: Box<dyn PopupView>,
    anchor_rect: Rect,
    bar_width: u32,
    reposition_token: u32,
    last_requested_size: (u32, u32),
    pub width: u32,
    pub height: u32,
    pub scale_120: u32,
    pub configured: bool,
    /// `true` from a commit until the compositor is ready for the next frame.
    pub frame_pending: bool,
    /// Logical position relative to the bar surface, as placed by the compositor.
    pub position: (i32, i32),
    /// Last pointer position seen by `view`, in popup coordinates.
    pub last_pointer: (f32, f32),
    /// Whether the pointer is over the popover right now.
    pub pointer_over: bool,
}

impl ActivePopup {
    #[allow(clippy::too_many_arguments)]
    pub fn open<D, FData>(
        kind: PopupKind,
        anchor_rect: Rect,
        bar_width: u32,
        initial_scale_120: u32,
        serial: u32,
        seat: &WlSeat,
        parent_layer: &LayerSurface,
        compositor: &CompositorState,
        xdg_shell: &XdgShell,
        shm: &Shm,
        viewporter: Option<&WpViewporter>,
        fractional_scale_mgr: Option<&WpFractionalScaleManagerV1>,
        fractional_scale_data: FData,
        state: &AppState,
        qh: &QueueHandle<D>,
    ) -> Result<Self, Box<dyn std::error::Error>>
    where
        D: Dispatch<WlSurface, SurfaceData<()>>
            + Dispatch<xdg_surface::XdgSurface, PopupData>
            + Dispatch<xdg_popup::XdgPopup, PopupData>
            + Dispatch<WpViewport, ()>
            + Dispatch<WpFractionalScaleV1, FData>
            + 'static,
        FData: Send + Sync + 'static,
    {
        let view = create_popup_view(kind);
        let (raw_w, raw_h) = view.desired_size(state);
        let (width, height) = clamp_popup_size(raw_w, raw_h);
        let positioner = build_positioner(xdg_shell, kind, width, height, anchor_rect, bar_width)?;

        let surface = compositor.create_surface(qh);
        let viewport = viewporter.map(|vp| vp.get_viewport(&surface, qh, ()));
        let fractional_scale = fractional_scale_mgr
            .map(|fsm| fsm.get_fractional_scale(&surface, qh, fractional_scale_data));

        // Parentless xdg_popup linked to the wlr-layer-shell bar before initial commit.
        let popup = Popup::from_surface(None, &positioner, qh, surface, xdg_shell)?;
        parent_layer.get_popup(popup.xdg_popup());
        popup.xdg_popup().grab(seat, serial);
        popup.wl_surface().commit();

        let scale = (initial_scale_120 as f32 / 120.0).max(1.0);
        let phys_w = ((width as f32) * scale).round().max(1.0) as usize;
        let phys_h = ((height as f32) * scale).round().max(1.0) as usize;
        let pool = SlotPool::new(phys_w * phys_h * 4, shm)?;

        Ok(Self {
            kind,
            popup,
            viewport,
            fractional_scale,
            pool,
            view,
            anchor_rect,
            bar_width,
            reposition_token: 0,
            last_requested_size: (width, height),
            width,
            height,
            scale_120: initial_scale_120.max(120),
            configured: false,
            frame_pending: false,
            position: (0, 0),
            last_pointer: (0.0, 0.0),
            pointer_over: false,
        })
    }

    pub fn wl_surface(&self) -> &WlSurface {
        self.popup.wl_surface()
    }

    pub fn scale(&self) -> f32 {
        (self.scale_120 as f32 / 120.0).max(1.0)
    }

    pub fn physical_size(&self) -> (u32, u32) {
        let scale = self.scale();
        let w = ((self.width as f32) * scale).round().max(1.0) as u32;
        let h = ((self.height as f32) * scale).round().max(1.0) as u32;
        (w, h)
    }

    pub fn collect_open_actions(&mut self, state: &AppState) -> Vec<UiAction> {
        self.view.on_open(state)
    }

    pub fn collect_close_actions(&mut self) -> Vec<UiAction> {
        self.view.on_close()
    }

    /// Synchronizes popup dimensions with `view.desired_size(state)`.
    ///
    /// Returns `true` when an `xdg_popup::reposition` request (v3+) was sent so rendering waits
    /// for the compositor's follow-up `configure` event before attaching a new-sized buffer.
    pub fn sync_desired_size(&mut self, state: &AppState, xdg_shell: &XdgShell) -> bool {
        let (raw_w, raw_h) = self.view.desired_size(state);
        let (desired_w, desired_h) = clamp_popup_size(raw_w, raw_h);
        if desired_w == self.width && desired_h == self.height {
            self.last_requested_size = (desired_w, desired_h);
            return false;
        }
        // Avoid re-requesting the exact same size if the compositor constrained `configure`.
        if (desired_w, desired_h) == self.last_requested_size {
            return false;
        }

        self.last_requested_size = (desired_w, desired_h);
        self.width = desired_w;
        self.height = desired_h;
        self.popup
            .xdg_surface()
            .set_window_geometry(0, 0, desired_w as i32, desired_h as i32);

        if self.popup.xdg_popup().version() >= 3 {
            match build_positioner(
                xdg_shell,
                self.kind,
                desired_w,
                desired_h,
                self.anchor_rect,
                self.bar_width,
            ) {
                Ok(positioner) => {
                    self.reposition_token = self.reposition_token.wrapping_add(1);
                    self.popup
                        .xdg_popup()
                        .reposition(&positioner, self.reposition_token);
                    return true;
                }
                Err(err) => {
                    log::warn!("failed to build xdg_positioner for popup reposition: {err}");
                }
            }
        }

        false
    }

    /// Renders the popup into its dedicated `wl_shm` buffer and commits once.
    pub fn render<D>(&mut self, state: &AppState, text: &mut TextRenderer, qh: &QueueHandle<D>)
    where
        D: Dispatch<WlCallback, FrameCallbackData> + 'static,
    {
        if !self.configured || self.width == 0 || self.height == 0 {
            return;
        }

        let scale = self.scale();
        let (phys_w, phys_h) = self.physical_size();
        let Some(mut pixmap) = Pixmap::new(phys_w, phys_h) else {
            return;
        };
        pixmap.fill(Color::TRANSPARENT);
        if self.pointer_over && !self.view.is_dragging() {
            // Something else may be under the pointer now, such as the next row of a list.
            let (x, y) = self.last_pointer;
            self.view.on_pointer_move(x, y, state);
        }
        self.view.render(&mut pixmap.as_mut(), text, state, scale);

        let stride = (phys_w * 4) as i32;
        let (buffer, canvas) = match self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) {
            Ok(pair) => pair,
            Err(err) => {
                log::error!("failed to allocate popup wl_shm buffer: {err}");
                return;
            }
        };

        blit_pixmap_to_argb8888(&pixmap, canvas);

        let surface = self.popup.wl_surface();
        self.popup
            .xdg_surface()
            .set_window_geometry(0, 0, self.width as i32, self.height as i32);
        if let Some(viewport) = &self.viewport {
            surface.set_buffer_scale(1);
            viewport.set_destination(self.width as i32, self.height as i32);
        } else {
            let int_scale = scale.round().max(1.0) as i32;
            surface.set_buffer_scale(int_scale);
        }

        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        if let Err(err) = buffer.attach_to(surface) {
            log::error!("failed to attach popup buffer: {err}");
            return;
        }
        surface.frame(qh, FrameCallbackData(surface.clone()));
        surface.commit();
        self.frame_pending = true;
    }
}

impl Drop for ActivePopup {
    fn drop(&mut self) {
        if let Some(fs) = self.fractional_scale.take() {
            fs.destroy();
        }
        if let Some(vp) = self.viewport.take() {
            vp.destroy();
        }
        // `self.popup` Drop destroys `xdg_popup`, `xdg_surface`, and `wl_surface`;
        // `self.pool` Drop unmaps and closes the dedicated shm memfd immediately.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_is_centered_and_other_popovers_hang_from_the_near_corner() {
        use xdg_positioner::{Anchor, Gravity};
        let clock = Rect::new(570.0, 6.0, 140.0, 30.0);
        let battery = Rect::new(1180.0, 6.0, 50.0, 30.0);

        assert_eq!(
            placement(PopupKind::Calendar, clock, 1280),
            (Anchor::Bottom, Gravity::Bottom)
        );
        assert_eq!(
            placement(PopupKind::ControlCenter, battery, 1280),
            (Anchor::BottomRight, Gravity::BottomLeft)
        );
    }

    #[test]
    fn clamp_popup_size_enforces_min_one_and_max_height() {
        assert_eq!(clamp_popup_size(0, 0), (1, 1));
        assert_eq!(clamp_popup_size(280, 0), (280, 1));
        assert_eq!(clamp_popup_size(0, 120), (1, 120));
        assert_eq!(clamp_popup_size(320, 240), (320, 240));
        assert_eq!(
            clamp_popup_size(320, MAX_POPUP_HEIGHT),
            (320, MAX_POPUP_HEIGHT)
        );
        assert_eq!(
            clamp_popup_size(320, MAX_POPUP_HEIGHT + 500),
            (320, MAX_POPUP_HEIGHT)
        );
    }
}
