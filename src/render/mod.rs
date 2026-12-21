pub mod icons;
pub mod text;

use tiny_skia::{
    FillRule, Paint, Path, PathBuilder, Pixmap, PixmapMut, Rect as SkiaRect, Stroke, Transform,
};

use crate::state::Rect;
use crate::theme::RgbaColor;

/// Copies a premultiplied-RGBA `tiny-skia` `Pixmap` into a Wayland `wl_shm::Format::Argb8888`
/// buffer (premultiplied BGRA byte order on little-endian systems).
///
/// Always use this helper for Wayland buffer uploads so coral `#ff7f6b` never swaps red/blue.
pub fn blit_pixmap_to_argb8888(pixmap: &Pixmap, dst: &mut [u8]) {
    let src = pixmap.data();
    debug_assert!(
        dst.len() >= src.len(),
        "destination shm buffer ({}) smaller than pixmap ({})",
        dst.len(),
        src.len()
    );
    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
        d[0] = s[2]; // B
        d[1] = s[1]; // G
        d[2] = s[0]; // R
        d[3] = s[3]; // A
    }
}

/// Builds a closed rounded-rectangle path in physical pixel space.
pub fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = radius.clamp(0.0, (w * 0.5).min(h * 0.5));
    let mut pb = PathBuilder::new();
    if r <= 0.01 {
        let rect = SkiaRect::from_xywh(x, y, w, h)?;
        pb.push_rect(rect);
        return pb.finish();
    }

    // Standard cubic Bezier circular arc approximation constant: 4/3 * tan(pi/8)
    const K: f32 = 0.552_284_8;
    let c = r * K;
    let x2 = x + w;
    let y2 = y + h;

    pb.move_to(x + r, y);
    pb.line_to(x2 - r, y);
    pb.cubic_to(x2 - r + c, y, x2, y + r - c, x2, y + r);
    pb.line_to(x2, y2 - r);
    pb.cubic_to(x2, y2 - r + c, x2 - r + c, y2, x2 - r, y2);
    pb.line_to(x + r, y2);
    pb.cubic_to(x + r - c, y2, x, y2 - r + c, x, y2 - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - c, x + r - c, y, x + r, y);
    pb.close();
    pb.finish()
}

/// Fills a logical-coordinate rounded rectangle scaled by `scale`.
pub fn fill_rounded_rect(
    pixmap: &mut PixmapMut<'_>,
    rect: Rect,
    radius: f32,
    color: RgbaColor,
    scale: f32,
) {
    let Some(path) = rounded_rect_path(
        rect.x * scale,
        rect.y * scale,
        rect.width * scale,
        rect.height * scale,
        radius * scale,
    ) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color.to_tiny_skia());
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

/// Strokes a logical-coordinate rounded rectangle (inset by half stroke width so border stays crisp).
pub fn stroke_rounded_rect(
    pixmap: &mut PixmapMut<'_>,
    rect: Rect,
    radius: f32,
    stroke_width: f32,
    color: RgbaColor,
    scale: f32,
) {
    let half = stroke_width * 0.5;
    let inset_w = (rect.width - stroke_width).max(0.0);
    let inset_h = (rect.height - stroke_width).max(0.0);
    let Some(path) = rounded_rect_path(
        (rect.x + half) * scale,
        (rect.y + half) * scale,
        inset_w * scale,
        inset_h * scale,
        (radius - half).max(0.0) * scale,
    ) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color.to_tiny_skia());
    paint.anti_alias = true;
    let stroke = Stroke {
        width: (stroke_width * scale).max(1.0),
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

/// Fills an axis-aligned rectangle in logical coordinates.
pub fn fill_rect(pixmap: &mut PixmapMut<'_>, rect: Rect, color: RgbaColor, scale: f32) {
    let Some(sk_rect) = SkiaRect::from_xywh(
        rect.x * scale,
        rect.y * scale,
        rect.width * scale,
        rect.height * scale,
    ) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color.to_tiny_skia());
    paint.anti_alias = true;
    pixmap.fill_rect(sk_rect, &paint, Transform::identity(), None);
}

/// Fills a circle centered at logical `(cx, cy)` with logical `radius`.
pub fn fill_circle(
    pixmap: &mut PixmapMut<'_>,
    cx: f32,
    cy: f32,
    radius: f32,
    color: RgbaColor,
    scale: f32,
) {
    let Some(path) = PathBuilder::from_circle(cx * scale, cy * scale, radius * scale) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color.to_tiny_skia());
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blit_swaps_rgba_to_little_endian_argb8888() {
        let mut pixmap = Pixmap::new(1, 1).unwrap();
        // Coral #ff7f6b at full opacity
        pixmap.fill(RgbaColor::rgb(0xff, 0x7f, 0x6b).to_tiny_skia());
        let mut shm = [0u8; 4];
        blit_pixmap_to_argb8888(&pixmap, &mut shm);
        // Little-endian ARGB8888 byte order is [B, G, R, A]
        assert_eq!(shm, [0x6b, 0x7f, 0xff, 0xff]);
    }

    #[test]
    fn rounded_rect_handles_degenerate_and_clamped_radii() {
        assert!(rounded_rect_path(0.0, 0.0, 0.0, 30.0, 10.0).is_none());
        assert!(rounded_rect_path(0.0, 0.0, 40.0, 30.0, 0.0).is_some());
        assert!(rounded_rect_path(0.0, 0.0, 40.0, 30.0, 999.0).is_some());
    }
}
