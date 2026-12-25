use smithay_client_toolkit::{
    compositor::FrameCallbackData,
    shell::{WaylandSurface, wlr_layer::LayerSurface},
    shm::{Shm, slot::SlotPool},
};
use tiny_skia::{Color, Pixmap};
use wayland_client::{
    Dispatch, QueueHandle,
    protocol::{wl_callback::WlCallback, wl_shm, wl_surface::WlSurface},
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1,
    viewporter::client::wp_viewport::WpViewport,
};

use crate::render::{blit_pixmap_to_argb8888, icons::IconCache, text::TextRenderer};
use crate::state::{AppState, BarHitTarget, Rect};
use crate::ui::bar_view::{self, BarLayout};

/// Wayland `zwlr_layer_surface_v1` state and dedicated shm pool for the top bar.
pub struct BarSurface {
    pub layer_surface: LayerSurface,
    pub viewport: Option<WpViewport>,
    pub fractional_scale: Option<WpFractionalScaleV1>,
    pool: SlotPool,
    pixmap: Option<Pixmap>,
    icon_cache: IconCache,
    pub width: u32,
    pub height: u32,
    /// Scale stored in Wayland 1/120th units (`120` = 1.0x, `180` = 1.5x, `240` = 2.0x).
    pub scale_120: u32,
    pub configured: bool,
    /// `true` from a commit until the compositor is ready for the next frame.
    pub frame_pending: bool,
    pub layout: BarLayout,
}

impl BarSurface {
    pub fn new(
        layer_surface: LayerSurface,
        viewport: Option<WpViewport>,
        fractional_scale: Option<WpFractionalScaleV1>,
        shm: &Shm,
        initial_height: u32,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        // Initial small shm pool; automatically resizes to actual bar width on first configure.
        let initial_bytes = (1280 * initial_height.max(1) * 4) as usize;
        let pool = SlotPool::new(initial_bytes, shm)?;
        Ok(Self {
            layer_surface,
            viewport,
            fractional_scale,
            pool,
            pixmap: None,
            icon_cache: IconCache::new(),
            width: 0,
            height: initial_height,
            scale_120: 120,
            configured: false,
            frame_pending: false,
            layout: BarLayout::default(),
        })
    }

    pub fn wl_surface(&self) -> &WlSurface {
        self.layer_surface.wl_surface()
    }

    pub fn scale(&self) -> f32 {
        (self.scale_120 as f32 / 120.0).max(1.0)
    }

    /// Updates `scale_120` (clamped to `>= 120`) and drops cached rasterized icon pixmaps when it
    /// changes. Returns `true` when the scale changed.
    pub fn set_scale_120(&mut self, scale_120: u32) -> bool {
        let clamped = scale_120.max(120);
        if self.scale_120 == clamped {
            return false;
        }
        self.scale_120 = clamped;
        self.icon_cache.clear_pixmaps();
        true
    }

    pub fn physical_size(&self) -> (u32, u32) {
        let scale = self.scale();
        let w = ((self.width as f32) * scale).round().max(1.0) as u32;
        let h = ((self.height as f32) * scale).round().max(1.0) as u32;
        (w, h)
    }

    pub fn hit_test(&self, x: f32, y: f32) -> Option<(Rect, BarHitTarget)> {
        self.layout.hit_test(x, y)
    }

    /// Renders the bar into its `wl_shm` buffer and commits once (strict dirty-flag rule).
    pub fn render<D>(&mut self, state: &AppState, text: &mut TextRenderer, qh: &QueueHandle<D>)
    where
        D: Dispatch<WlCallback, FrameCallbackData> + 'static,
    {
        if !self.configured || self.width == 0 || self.height == 0 {
            return;
        }

        let scale = self.scale();
        let (phys_w, phys_h) = self.physical_size();

        let needs_new_pixmap = self
            .pixmap
            .as_ref()
            .is_none_or(|p| p.width() != phys_w || p.height() != phys_h);
        if needs_new_pixmap {
            self.pixmap = Pixmap::new(phys_w, phys_h);
        }
        let Some(pixmap) = self.pixmap.as_mut() else {
            return;
        };

        pixmap.fill(Color::TRANSPARENT);
        self.layout = bar_view::render_bar(
            &mut pixmap.as_mut(),
            text,
            &mut self.icon_cache,
            state,
            self.width,
            scale,
        );

        let stride = (phys_w * 4) as i32;
        let (buffer, canvas) = match self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) {
            Ok(pair) => pair,
            Err(err) => {
                log::error!("failed to allocate bar wl_shm buffer: {err}");
                return;
            }
        };

        blit_pixmap_to_argb8888(pixmap, canvas);

        let surface = self.layer_surface.wl_surface();
        if let Some(viewport) = &self.viewport {
            surface.set_buffer_scale(1);
            viewport.set_destination(self.width as i32, self.height as i32);
        } else {
            let int_scale = scale.round().max(1.0) as i32;
            surface.set_buffer_scale(int_scale);
        }

        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        if let Err(err) = buffer.attach_to(surface) {
            log::error!("failed to attach bar buffer: {err}");
            return;
        }
        surface.frame(qh, FrameCallbackData(surface.clone()));
        surface.commit();
        self.frame_pending = true;
    }
}

impl Drop for BarSurface {
    fn drop(&mut self) {
        if let Some(fs) = self.fractional_scale.take() {
            fs.destroy();
        }
        if let Some(vp) = self.viewport.take() {
            vp.destroy();
        }
    }
}
