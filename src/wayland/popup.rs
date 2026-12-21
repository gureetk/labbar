use smithay_client_toolkit::{
    compositor::{CompositorState, SurfaceData},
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
    Dispatch, QueueHandle,
    protocol::{wl_seat::WlSeat, wl_shm, wl_surface::WlSurface},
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
use crate::ui::{PopupView, create_popup_view};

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
    pub width: u32,
    pub height: u32,
    pub scale_120: u32,
    pub configured: bool,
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
        let (width, height) = view.desired_size(state);
        let width = width.max(1);
        let height = height.max(1);

        let positioner = XdgPositioner::new(xdg_shell)?;
        positioner.set_size(width as i32, height as i32);

        let (ax, ay, aw, ah) = anchor_rect.to_anchor_i32();
        positioner.set_anchor_rect(ax, ay, aw, ah);

        // Right-side widgets align their popup's top-right corner with the widget's bottom-right.
        let is_right_half = anchor_rect.x + anchor_rect.width * 0.5 >= (bar_width as f32) * 0.5;
        if is_right_half {
            positioner.set_anchor(xdg_positioner::Anchor::BottomRight);
            positioner.set_gravity(xdg_positioner::Gravity::BottomLeft);
        } else {
            positioner.set_anchor(xdg_positioner::Anchor::BottomLeft);
            positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
        }
        positioner.set_offset(0, 6);
        positioner.set_constraint_adjustment(
            xdg_positioner::ConstraintAdjustment::SlideX
                | xdg_positioner::ConstraintAdjustment::SlideY
                | xdg_positioner::ConstraintAdjustment::FlipY,
        );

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
            width,
            height,
            scale_120: initial_scale_120.max(120),
            configured: false,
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

    pub fn collect_close_actions(&mut self) -> Vec<UiAction> {
        self.view.on_close()
    }

    /// Renders the popup into its dedicated `wl_shm` buffer and commits once.
    pub fn render(&mut self, state: &AppState, text: &mut TextRenderer) {
        if !self.configured || self.width == 0 || self.height == 0 {
            return;
        }

        let scale = self.scale();
        let (phys_w, phys_h) = self.physical_size();
        let Some(mut pixmap) = Pixmap::new(phys_w, phys_h) else {
            return;
        };
        pixmap.fill(Color::TRANSPARENT);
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
        surface.commit();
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
