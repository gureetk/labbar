use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, SwashContent, Weight,
    Wrap,
};
use tiny_skia::{PixmapMut, PremultipliedColorU8};

use crate::state::Rect;
use crate::theme::RgbaColor;

/// Installed name and upright weights of a named font family.
///
/// `cosmic-text` only uses a face whose weight matches the request exactly. Asking for bold (700)
/// Font Awesome glyphs therefore misses `Free` (900) and `Brands` (400), and every icon goes
/// through a slow search of all installed fonts that may end in a missing-glyph box.
#[derive(Debug, Clone)]
struct ResolvedFamily {
    name: Rc<str>,
    weights: Rc<[u16]>,
}

/// CPU glyph shaper and rasterizer backed by `cosmic-text`.
pub struct TextRenderer {
    font_system: FontSystem,
    swash_cache: SwashCache,
    families: HashMap<String, ResolvedFamily>,
}

impl TextRenderer {
    pub fn new() -> Self {
        Self {
            font_system: FontSystem::new(),
            swash_cache: SwashCache::new(),
            families: HashMap::new(),
        }
    }

    fn generic_family(font_family: &str) -> Option<Family<'static>> {
        match font_family.trim().to_ascii_lowercase().as_str() {
            "sans-serif" | "sans" | "" => Some(Family::SansSerif),
            "serif" => Some(Family::Serif),
            "monospace" | "mono" => Some(Family::Monospace),
            _ => None,
        }
    }

    /// Looks up a named family once and remembers its installed name and weights.
    fn resolve_named_family(&mut self, font_family: &str) -> ResolvedFamily {
        if let Some(resolved) = self.families.get(font_family) {
            return resolved.clone();
        }

        let mut installed: HashMap<&str, Vec<u16>> = HashMap::new();
        for face in self.font_system.db().faces() {
            if face.style != Style::Normal {
                continue;
            }
            for (name, _) in &face.families {
                installed.entry(name).or_default().push(face.weight.0);
            }
        }
        let name = pick_installed_family(font_family, installed.keys().copied());
        let resolved = ResolvedFamily {
            name: Rc::from(name),
            weights: installed.remove(name).unwrap_or_default().into(),
        };
        if resolved.weights.is_empty() {
            log::warn!("font family `{font_family}` is not installed; using fallback fonts");
        } else if name != font_family {
            log::info!("font family `{font_family}` is not installed; using `{name}`");
        }

        self.families
            .insert(font_family.to_owned(), resolved.clone());
        resolved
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
        let wanted_weight = if bold { Weight::BOLD } else { Weight::NORMAL };
        let resolved;
        let (family, weight) = match Self::generic_family(font_family) {
            Some(generic) => (generic, wanted_weight),
            None => {
                resolved = self.resolve_named_family(font_family);
                let weight = closest_weight(&resolved.weights, wanted_weight.0);
                (
                    Family::Name(&resolved.name),
                    weight.map_or(wanted_weight, Weight),
                )
            }
        };

        let phys_size = (size * scale).max(1.0);
        let line_height = (phys_size * 1.25).ceil();
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(phys_size, line_height));
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        buffer.set_size(&mut self.font_system, max_width_phys, Some(line_height));

        let attrs = Attrs::new().family(family).weight(weight);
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

    /// Shortens `text` with an ellipsis so it fits in `max_width` logical pixels.
    pub fn fit_line<'a>(
        &mut self,
        text: &'a str,
        max_width: f32,
        font_family: &str,
        size: f32,
        bold: bool,
        scale: f32,
    ) -> Cow<'a, str> {
        if self.measure_line(text, font_family, size, bold, scale).0 <= max_width {
            return Cow::Borrowed(text);
        }
        let shortened = |end: usize| format!("{}…", text[..end].trim_end());
        let ends: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
        let fitting = ends.partition_point(|&end| {
            self.measure_line(&shortened(end), font_family, size, bold, scale)
                .0
                <= max_width
        });
        match fitting.checked_sub(1) {
            Some(last) => Cow::Owned(shortened(ends[last])),
            None => Cow::Borrowed(""),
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

/// Returns the installed family to use for `wanted`.
///
/// Font Awesome puts its major version in the family name, so when `Font Awesome 6 Free` is
/// missing but another major version of the same family is installed, the newest one is used.
/// Otherwise returns `wanted` unchanged.
fn pick_installed_family<'a>(
    wanted: &'a str,
    installed: impl Iterator<Item = &'a str> + Clone,
) -> &'a str {
    if installed.clone().any(|name| name == wanted) {
        return wanted;
    }
    let Some((_, wanted_style)) = split_font_awesome_family(wanted) else {
        return wanted;
    };
    installed
        .filter_map(|name| {
            let (version, style) = split_font_awesome_family(name)?;
            (style == wanted_style).then_some((version, name))
        })
        .max()
        .map_or(wanted, |(_, name)| name)
}

/// Splits `Font Awesome 6 Brands` into `(6, "Brands")`.
fn split_font_awesome_family(name: &str) -> Option<(u32, &str)> {
    let (version, style) = name.strip_prefix("Font Awesome ")?.split_once(' ')?;
    Some((version.parse().ok()?, style))
}

/// Picks the installed weight closest to `wanted`, following the CSS font matching order: at 500
/// or below prefer lighter faces, above that prefer heavier ones.
fn closest_weight(installed: &[u16], wanted: u16) -> Option<u16> {
    let lighter = installed.iter().copied().filter(|w| *w <= wanted).max();
    let heavier = installed.iter().copied().filter(|w| *w >= wanted).min();
    if wanted <= 500 {
        lighter.or(heavier)
    } else {
        heavier.or(lighter)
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

    #[test]
    fn fit_line_shortens_only_text_that_is_too_wide() {
        let mut text = TextRenderer::new();
        let line = "Download finished: alpine-uboot-edge-aarch64.tar.gz";
        let mut fit = |max| {
            let fitted = text.fit_line(line, max, "sans-serif", 13.0, false, 1.0);
            let (width, _) = text.measure_line(&fitted, "sans-serif", 13.0, false, 1.0);
            assert!(width <= max, "{fitted:?} is {width}px wide, limit {max}px");
            fitted
        };

        assert_eq!(fit(10_000.0), line);
        let short = fit(120.0);
        let start = short.strip_suffix('…').unwrap();
        assert!(start.len() > 5 && line.starts_with(start));
        assert_eq!(fit(1.0), "");
    }

    #[test]
    fn closest_weight_finds_font_awesome_faces_for_bold_icons() {
        assert_eq!(closest_weight(&[400, 900], 700), Some(900)); // Free: Regular + Solid
        assert_eq!(closest_weight(&[400], 700), Some(400)); // Brands: Regular only
        assert_eq!(closest_weight(&[400, 700], 700), Some(700));
        assert_eq!(closest_weight(&[300, 600], 400), Some(300));
        assert_eq!(closest_weight(&[900], 400), Some(900));
        assert_eq!(closest_weight(&[], 700), None);
    }

    #[test]
    fn pick_installed_family_falls_back_to_newest_font_awesome() {
        let pick = |wanted: &'static str, installed: &[&'static str]| {
            pick_installed_family(wanted, installed.iter().copied())
        };
        let both = ["Font Awesome 5 Free", "Font Awesome 7 Free", "Inter"];
        assert_eq!(pick("Font Awesome 6 Free", &both), "Font Awesome 7 Free");
        assert_eq!(pick("Font Awesome 5 Free", &both), "Font Awesome 5 Free");
        // A different style or an unrelated family is never substituted.
        assert_eq!(
            pick("Font Awesome 6 Brands", &both),
            "Font Awesome 6 Brands"
        );
        assert_eq!(pick("Symbols Nerd Font", &both), "Symbols Nerd Font");
    }
}
