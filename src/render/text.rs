use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Weight, Wrap,
};
use tiny_skia::{PixmapMut, PremultipliedColorU8};

use crate::state::Rect;
use crate::theme::RgbaColor;

/// CPU glyph shaper and rasterizer backed by `cosmic-text`.
pub struct TextRenderer {
    font_system: FontSystem,
    swash_cache: SwashCache,
}

impl TextRenderer {
    pub fn new() -> Self {
        Self {
            font_system: FontSystem::new(),
            swash_cache: SwashCache::new(),
        }
    }

    fn resolve_family(font_family: &str) -> Family<'_> {
        match font_family.trim().to_ascii_lowercase().as_str() {
            "sans-serif" | "sans" | "" => Family::SansSerif,
            "serif" => Family::Serif,
            "monospace" | "mono" => Family::Monospace,
            _ => Family::Name(font_family),
        }
    }

    fn shape_line(
        &mut self,
        text: &str,
        font_family: &str,
        size: f32,
        bold: bool,
        max_width_phys: Option<f32>,
        scale: f32,
    ) -> Buffer {
        let phys_size = (size * scale).max(1.0);
        let line_height = (phys_size * 1.25).ceil();
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(phys_size, line_height));
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        buffer.set_size(&mut self.font_system, max_width_phys, Some(line_height));

        let mut attrs = Attrs::new().family(Self::resolve_family(font_family));
        if bold {
            attrs = attrs.weight(Weight::BOLD);
        }
        buffer.set_text(&mut self.font_system, text, &attrs, Shaping::Advanced);
        buffer.shape_until_scroll(&mut self.font_system, false);
        buffer
    }

    /// Measures a single line of text, returning `(logical_width, logical_height)`.
    pub fn measure_line(
        &mut self,
        text: &str,
        font_family: &str,
        size: f32,
        bold: bool,
        scale: f32,
    ) -> (f32, f32) {
        if text.is_empty() {
            return (0.0, size * 1.25);
        }
        let scale = scale.max(0.5);
        let buffer = self.shape_line(text, font_family, size, bold, None, scale);
        let mut max_w: f32 = 0.0;
        let mut total_h: f32 = 0.0;
        for run in buffer.layout_runs() {
            max_w = max_w.max(run.line_w);
            total_h += run.line_height;
        }
        if total_h <= 0.0 {
            total_h = size * 1.25 * scale;
        }
        (max_w / scale, total_h / scale)
    }

    /// Draws a single line of text at logical `(x, y)` (top-left of line box).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        pixmap: &mut PixmapMut<'_>,
        text: &str,
        x: f32,
        y: f32,
        max_width: Option<f32>,
        font_family: &str,
        size: f32,
        bold: bool,
        color: RgbaColor,
        scale: f32,
    ) {
        if text.is_empty() || color.a == 0 {
            return;
        }
        let scale = scale.max(0.5);
        let max_width_phys = max_width.map(|w| (w * scale).max(1.0));
        let buffer = self.shape_line(text, font_family, size, bold, max_width_phys, scale);

        let origin_x = (x * scale).round() as i32;
        let origin_y = (y * scale).round() as i32;
        let clip_right = max_width_phys
            .map(|w| origin_x + w.ceil() as i32)
            .unwrap_or(pixmap.width() as i32)
            .min(pixmap.width() as i32);

        let pm_w = pixmap.width() as i32;
        let pm_h = pixmap.height() as i32;
        let pixels = pixmap.pixels_mut();

        for run in buffer.layout_runs() {
            for glyph in run.glyphs.iter() {
                let physical = glyph.physical((0.0, 0.0), 1.0);
                let Some(image) = self
                    .swash_cache
                    .get_image(&mut self.font_system, physical.cache_key)
                else {
                    continue;
                };

                let glyph_x = origin_x + physical.x + image.placement.left;
                let glyph_y =
                    origin_y + run.line_y.round() as i32 + physical.y - image.placement.top;
                let gw = image.placement.width as i32;
                let gh = image.placement.height as i32;

                match image.content {
                    SwashContent::Mask => {
                        for row in 0..gh {
                            let py = glyph_y + row;
                            if py < 0 || py >= pm_h {
                                continue;
                            }
                            let row_off = (py * pm_w) as usize;
                            let img_row = (row * gw) as usize;
                            for col in 0..gw {
                                let px = glyph_x + col;
                                if px < 0 || px >= clip_right {
                                    continue;
                                }
                                let cov = image.data[img_row + col as usize];
                                if cov == 0 {
                                    continue;
                                }
                                let src_a =
                                    ((u16::from(cov) * u16::from(color.a) + 127) / 255) as u8;
                                if src_a == 0 {
                                    continue;
                                }
                                let idx = row_off + px as usize;
                                pixels[idx] =
                                    blend_over(pixels[idx], color.r, color.g, color.b, src_a);
                            }
                        }
                    }
                    SwashContent::Color => {
                        for row in 0..gh {
                            let py = glyph_y + row;
                            if py < 0 || py >= pm_h {
                                continue;
                            }
                            let row_off = (py * pm_w) as usize;
                            let img_row = (row * gw * 4) as usize;
                            for col in 0..gw {
                                let px = glyph_x + col;
                                if px < 0 || px >= clip_right {
                                    continue;
                                }
                                let off = img_row + (col as usize) * 4;
                                let r = image.data[off];
                                let g = image.data[off + 1];
                                let b = image.data[off + 2];
                                let a = ((u16::from(image.data[off + 3]) * u16::from(color.a)
                                    + 127)
                                    / 255) as u8;
                                if a == 0 {
                                    continue;
                                }
                                let idx = row_off + px as usize;
                                pixels[idx] = blend_over(pixels[idx], r, g, b, a);
                            }
                        }
                    }
                    SwashContent::SubpixelMask => {
                        // Treat average RGB coverage as grayscale mask for wl_shm transparency safety.
                        for row in 0..gh {
                            let py = glyph_y + row;
                            if py < 0 || py >= pm_h {
                                continue;
                            }
                            let row_off = (py * pm_w) as usize;
                            let img_row = (row * gw * 3) as usize;
                            for col in 0..gw {
                                let px = glyph_x + col;
                                if px < 0 || px >= clip_right {
                                    continue;
                                }
                                let off = img_row + (col as usize) * 3;
                                let cov = ((u16::from(image.data[off])
                                    + u16::from(image.data[off + 1])
                                    + u16::from(image.data[off + 2]))
                                    / 3) as u8;
                                if cov == 0 {
                                    continue;
                                }
                                let src_a =
                                    ((u16::from(cov) * u16::from(color.a) + 127) / 255) as u8;
                                if src_a == 0 {
                                    continue;
                                }
                                let idx = row_off + px as usize;
                                pixels[idx] =
                                    blend_over(pixels[idx], color.r, color.g, color.b, src_a);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Draws a single line centered horizontally and vertically inside `rect`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_centered(
        &mut self,
        pixmap: &mut PixmapMut<'_>,
        text: &str,
        rect: Rect,
        font_family: &str,
        size: f32,
        bold: bool,
        color: RgbaColor,
        scale: f32,
    ) {
        let (tw, th) = self.measure_line(text, font_family, size, bold, scale);
        let x = rect.x + ((rect.width - tw) * 0.5).max(0.0);
        let y = rect.y + ((rect.height - th) * 0.5).max(0.0);
        self.draw_text(
            pixmap,
            text,
            x,
            y,
            Some(rect.width),
            font_family,
            size,
            bold,
            color,
            scale,
        );
    }
}

impl Default for TextRenderer {
    fn default() -> Self {
        Self::new()
    }
}

/// Premultiplied Porter-Duff `src-over` compositing into a `tiny_skia` pixel.
#[inline]
fn blend_over(dst: PremultipliedColorU8, sr: u8, sg: u8, sb: u8, sa: u8) -> PremultipliedColorU8 {
    let sa16 = u16::from(sa);
    let inv_a = 255u16 - sa16;

    let pr = (u16::from(sr) * sa16 + 127) / 255;
    let pg = (u16::from(sg) * sa16 + 127) / 255;
    let pb = (u16::from(sb) * sa16 + 127) / 255;

    let out_r = (pr + (u16::from(dst.red()) * inv_a + 127) / 255).min(255) as u8;
    let out_g = (pg + (u16::from(dst.green()) * inv_a + 127) / 255).min(255) as u8;
    let out_b = (pb + (u16::from(dst.blue()) * inv_a + 127) / 255).min(255) as u8;
    let out_a = (sa16 + (u16::from(dst.alpha()) * inv_a + 127) / 255).min(255) as u8;

    PremultipliedColorU8::from_rgba(out_r.min(out_a), out_g.min(out_a), out_b.min(out_a), out_a)
        .unwrap_or(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_over_opaque_replaces_destination() {
        let dst = PremultipliedColorU8::from_rgba(10, 20, 30, 255).unwrap();
        let out = blend_over(dst, 255, 127, 107, 255);
        assert_eq!(
            (out.red(), out.green(), out.blue(), out.alpha()),
            (255, 127, 107, 255)
        );
    }

    #[test]
    fn blend_over_transparent_preserves_destination() {
        let dst = PremultipliedColorU8::from_rgba(10, 20, 30, 200).unwrap();
        let out = blend_over(dst, 255, 127, 107, 0);
        assert_eq!(out, dst);
    }
}
