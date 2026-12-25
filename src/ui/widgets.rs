use tiny_skia::{Color, Pixmap, PixmapMut, PixmapPaint, Transform};

use crate::render::text::TextRenderer;
use crate::render::{fill_circle, fill_rounded_rect, stroke_rounded_rect};
use crate::state::{Rect, clamp_unit};
use crate::theme::{RgbaColor, Theme};

/// Maximum logical height (px) for any popover surface before internal scrolling takes over.
pub const MAX_POPUP_HEIGHT: u32 = 420;
/// Standard inner padding (logical px) around popover content.
pub const POPUP_PADDING: f32 = 12.0;
/// Corner radius (logical px) for the outer popover frame.
pub const POPUP_RADIUS: f32 = 10.0;
/// Default toggle pill width (logical px).
pub const TOGGLE_WIDTH: f32 = 36.0;
/// Default toggle pill height (logical px).
pub const TOGGLE_HEIGHT: f32 = 20.0;
/// Default interactive slider hit-area height (logical px).
pub const SLIDER_HEIGHT: f32 = 20.0;
/// Corner radius (logical px) for selectable popover list rows.
pub const ROW_RADIUS: f32 = 7.0;
/// Corner radius (logical px) for Control Center quick-action grid tiles.
pub const TILE_RADIUS: f32 = 8.0;
/// Height (logical px) of the box drawn by [`draw_error_banner`].
pub const ERROR_BANNER_HEIGHT: f32 = 28.0;

const ERROR_BANNER_PAD_X: f32 = 8.0;
const SLIDER_TRACK_HEIGHT: f32 = 6.0;
const SLIDER_HANDLE_RADIUS: f32 = 7.0;
const SCROLLBAR_WIDTH: f32 = 3.0;
const SCROLLBAR_MARGIN_RIGHT: f32 = 2.0;
const SCROLLBAR_PAD_Y: f32 = 2.0;
const SCROLLBAR_MIN_THUMB_HEIGHT: f32 = 16.0;

/// Draws the solid dark popover background with a crisp `1px` border at `POPUP_RADIUS`.
pub fn draw_popover_frame(
    pixmap: &mut PixmapMut<'_>,
    width: u32,
    height: u32,
    theme: &Theme,
    scale: f32,
) {
    if width == 0 || height == 0 || !is_positive_finite(scale) {
        return;
    }
    let bounds = Rect::new(0.0, 0.0, width as f32, height as f32);
    let colors = &theme.colors;
    fill_rounded_rect(pixmap, bounds, POPUP_RADIUS, colors.bg, scale);
    stroke_rounded_rect(pixmap, bounds, POPUP_RADIUS, 1.0, colors.border, scale);
}

/// Draws a red box that says on one line why the last action did not work.
pub fn draw_error_banner(
    pixmap: &mut PixmapMut<'_>,
    text: &mut TextRenderer,
    rect: Rect,
    message: &str,
    theme: &Theme,
    scale: f32,
) {
    let red = theme.colors.red;
    fill_rounded_rect(pixmap, rect, ROW_RADIUS, red.with_alpha(0.14), scale);
    stroke_rounded_rect(pixmap, rect, ROW_RADIUS, 1.0, red.with_alpha(0.45), scale);

    let family = &theme.font.family;
    let size = theme.font.size - 1.5;
    let max_width = (rect.width - ERROR_BANNER_PAD_X * 2.0).max(0.0);
    let line = text.fit_line(message, max_width, family, size, false, scale);
    text.draw_text_centered(pixmap, &line, rect, family, size, false, red, scale);
}

/// Draws a crisp `1px` logical horizontal divider in `colors.border`.
pub fn draw_divider(
    pixmap: &mut PixmapMut<'_>,
    x: f32,
    y: f32,
    width: f32,
    theme: &Theme,
    scale: f32,
) {
    if !x.is_finite()
        || !y.is_finite()
        || !width.is_finite()
        || width <= 0.0
        || !is_positive_finite(scale)
    {
        return;
    }
    crate::render::fill_rect(
        pixmap,
        Rect::new(x, y, width, 1.0),
        theme.colors.border,
        scale,
    );
}

/// Draws a capsule toggle switch (`36×20px` default) with coral ON track and left/right knob.
pub fn draw_toggle_pill(
    pixmap: &mut PixmapMut<'_>,
    rect: Rect,
    enabled: bool,
    hovered: bool,
    theme: &Theme,
    scale: f32,
) {
    if !is_valid_rect(rect) || !is_positive_finite(scale) {
        return;
    }
    let colors = &theme.colors;
    let radius = rect.height * 0.5;

    let track_color = if enabled {
        if hovered {
            blend_rgb(colors.accent, colors.fg, 0.14)
        } else {
            colors.accent
        }
    } else if hovered {
        blend_rgb(colors.hover, colors.fg, 0.12)
    } else {
        colors.border
    };

    fill_rounded_rect(pixmap, rect, radius, track_color, scale);
    if !enabled {
        let outline = blend_rgb(
            colors.border,
            colors.muted,
            if hovered { 0.45 } else { 0.25 },
        );
        stroke_rounded_rect(pixmap, rect, radius, 1.0, outline, scale);
    }

    let pad = (rect.height * 0.15)
        .min(rect.height * 0.4)
        .min(rect.width * 0.4);
    let knob_r = ((rect.height - 2.0 * pad) * 0.5).max(0.0);
    if knob_r <= 0.0 {
        return;
    }
    let knob_cx = if enabled {
        rect.x + rect.width - pad - knob_r
    } else {
        rect.x + pad + knob_r
    };
    let knob_cy = rect.y + rect.height * 0.5;
    fill_circle(pixmap, knob_cx, knob_cy, knob_r, colors.fg, scale);
}

/// Draws a centered horizontal `6px` rounded slider track with coral fill and `14px` handle.
pub fn draw_slider(
    pixmap: &mut PixmapMut<'_>,
    rect: Rect,
    value: f32,
    hovered_or_dragging: bool,
    theme: &Theme,
    scale: f32,
) {
    if !is_valid_rect(rect) || !is_positive_finite(scale) {
        return;
    }
    let colors = &theme.colors;
    let clamped = if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    };

    let track_h = SLIDER_TRACK_HEIGHT.min(rect.height);
    let track_y = rect.y + (rect.height - track_h) * 0.5;
    let track_radius = track_h * 0.5;
    let track_rect = Rect::new(rect.x, track_y, rect.width, track_h);
    fill_rounded_rect(pixmap, track_rect, track_radius, colors.border, scale);

    let fill_w = rect.width * clamped;
    if fill_w > 0.0 {
        let fill_rect = Rect::new(rect.x, track_y, fill_w, track_h);
        fill_rounded_rect(pixmap, fill_rect, track_radius, colors.accent, scale);
    }

    let handle_cx = rect.x + fill_w;
    let handle_cy = rect.y + rect.height * 0.5;
    if hovered_or_dragging {
        fill_circle(
            pixmap,
            handle_cx,
            handle_cy,
            SLIDER_HANDLE_RADIUS + 4.0,
            colors.accent.with_alpha(0.26),
            scale,
        );
        fill_circle(
            pixmap,
            handle_cx,
            handle_cy,
            SLIDER_HANDLE_RADIUS + 1.5,
            colors.accent,
            scale,
        );
    }
    fill_circle(
        pixmap,
        handle_cx,
        handle_cy,
        SLIDER_HANDLE_RADIUS,
        colors.fg,
        scale,
    );
}

/// Computes normalized slider position `(x - rect.x) / rect.width` clamped to `0.0..=1.0`.
///
/// Returns `0.0` safely when `rect.width <= 0.0` or any input is non-finite.
pub fn slider_value_at_x(rect: Rect, x: f32) -> f32 {
    if !rect.x.is_finite() || !rect.width.is_finite() || !x.is_finite() || rect.width <= 0.0 {
        return 0.0;
    }
    clamp_unit((x - rect.x) / rect.width)
}

/// Draws a rounded selectable list row (`ROW_RADIUS`) with hover fill and active coral accent.
pub fn draw_list_row(
    pixmap: &mut PixmapMut<'_>,
    rect: Rect,
    hovered: bool,
    active: bool,
    theme: &Theme,
    scale: f32,
) {
    if !is_valid_rect(rect) || !is_positive_finite(scale) {
        return;
    }
    let colors = &theme.colors;
    if hovered {
        fill_rounded_rect(pixmap, rect, ROW_RADIUS, colors.hover, scale);
    }
    if active {
        let tint_alpha = if hovered { 0.20 } else { 0.14 };
        fill_rounded_rect(
            pixmap,
            rect,
            ROW_RADIUS,
            colors.accent.with_alpha(tint_alpha),
            scale,
        );
        let bar_w = 3.0_f32.min(rect.width);
        let bar_h = (rect.height - 10.0).max(rect.height * 0.5).min(rect.height);
        let bar_x = rect.x + 2.0_f32.min((rect.width - bar_w).max(0.0));
        let bar_y = rect.y + (rect.height - bar_h) * 0.5;
        fill_rounded_rect(
            pixmap,
            Rect::new(bar_x, bar_y, bar_w, bar_h),
            bar_w * 0.5,
            colors.accent,
            scale,
        );
    }
}

/// Draws a rounded quick-action grid tile (`TILE_RADIUS`) with optional active/destructive fill.
pub fn draw_action_tile(
    pixmap: &mut PixmapMut<'_>,
    rect: Rect,
    bg_override: Option<RgbaColor>,
    hovered: bool,
    theme: &Theme,
    scale: f32,
) {
    if !is_valid_rect(rect) || !is_positive_finite(scale) {
        return;
    }
    let colors = &theme.colors;
    match bg_override {
        Some(base) => {
            let fill = if hovered {
                blend_rgb(base, colors.fg, 0.14)
            } else {
                base
            };
            fill_rounded_rect(pixmap, rect, TILE_RADIUS, fill, scale);
            if hovered {
                let border = blend_rgb(base, colors.fg, 0.25);
                stroke_rounded_rect(pixmap, rect, TILE_RADIUS, 1.0, border, scale);
            }
        }
        None => {
            let fill = if hovered {
                colors.hover
            } else {
                blend_rgb(colors.bg, colors.hover, 0.65)
            };
            let border = if hovered {
                blend_rgb(colors.border, colors.muted, 0.35)
            } else {
                colors.border
            };
            fill_rounded_rect(pixmap, rect, TILE_RADIUS, fill, scale);
            stroke_rounded_rect(pixmap, rect, TILE_RADIUS, 1.0, border, scale);
        }
    }
}

/// Tracks vertical scroll offset and clamping for scrollable popover lists.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ScrollState {
    pub offset_y: f32,
    pub content_height: f32,
    pub viewport_height: f32,
}

impl ScrollState {
    pub fn new(viewport_height: f32) -> Self {
        Self {
            offset_y: 0.0,
            content_height: 0.0,
            viewport_height: sanitize_non_negative(viewport_height),
        }
    }

    pub fn max_offset(&self) -> f32 {
        let content = sanitize_non_negative(self.content_height);
        let viewport = sanitize_non_negative(self.viewport_height);
        (content - viewport).max(0.0)
    }

    /// Updates content and viewport heights, re-clamping `offset_y`.
    ///
    /// Returns `true` only if `offset_y` changed.
    pub fn set_heights(&mut self, content_height: f32, viewport_height: f32) -> bool {
        self.content_height = sanitize_non_negative(content_height);
        self.viewport_height = sanitize_non_negative(viewport_height);
        let prev = self.offset_y;
        let base = if prev.is_finite() { prev } else { 0.0 };
        let clamped = base.clamp(0.0, self.max_offset());
        self.offset_y = clamped;
        clamped != prev
    }

    /// Scrolls by `dy` (`+dy` = scroll down, matching Wayland vertical axis convention).
    ///
    /// Ignores non-finite `dy` and returns `true` only if `offset_y` actually changed.
    pub fn scroll_by(&mut self, dy: f32) -> bool {
        if !dy.is_finite() {
            return false;
        }
        let prev = if self.offset_y.is_finite() {
            self.offset_y
        } else {
            0.0
        };
        let next = (prev + dy).clamp(0.0, self.max_offset());
        if next != prev {
            self.offset_y = next;
            true
        } else {
            self.offset_y = prev;
            false
        }
    }

    /// Draws a subtle `3px` pill scrollbar along the right inner edge when content overflows.
    pub fn draw_scrollbar(
        &self,
        pixmap: &mut PixmapMut<'_>,
        viewport_rect: Rect,
        theme: &Theme,
        scale: f32,
    ) {
        let max_off = self.max_offset();
        if max_off <= 0.0 || !is_valid_rect(viewport_rect) || !is_positive_finite(scale) {
            return;
        }
        let content = sanitize_non_negative(self.content_height);
        if content <= 0.0 {
            return;
        }

        let pad_y = SCROLLBAR_PAD_Y.min(viewport_rect.height * 0.25);
        let track_h = (viewport_rect.height - pad_y * 2.0).max(0.0);
        if track_h <= 0.0 {
            return;
        }

        let thumb_h = ((viewport_rect.height / content) * track_h)
            .clamp(SCROLLBAR_MIN_THUMB_HEIGHT.min(track_h), track_h);
        let travel = (track_h - thumb_h).max(0.0);
        let progress = if self.offset_y.is_finite() {
            (self.offset_y / max_off).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let bar_w = SCROLLBAR_WIDTH.min(viewport_rect.width);
        let right_margin = SCROLLBAR_MARGIN_RIGHT.min((viewport_rect.width - bar_w).max(0.0));
        let thumb_x = viewport_rect.x + viewport_rect.width - bar_w - right_margin;
        let thumb_y = viewport_rect.y + pad_y + travel * progress;

        fill_rounded_rect(
            pixmap,
            Rect::new(thumb_x, thumb_y, bar_w, thumb_h),
            bar_w * 0.5,
            theme.colors.muted.with_alpha(0.45),
            scale,
        );
    }
}

/// Renders scrollable content into an isolated viewport-local `Pixmap` so direct pixel writes
/// (such as `TextRenderer::draw_text`) cannot bleed outside `viewport`.
///
/// Inside `draw_content`, coordinates are viewport-local logical pixels where scrolled items
/// render at `y - scroll.offset_y`. After compositing, the scrollbar is drawn along the right
/// inner edge of `viewport` when content overflows.
pub fn render_scrolled_viewport(
    pixmap: &mut PixmapMut<'_>,
    viewport: Rect,
    scroll: &ScrollState,
    theme: &Theme,
    scale: f32,
    draw_content: impl FnOnce(&mut PixmapMut<'_>),
) {
    if !is_valid_rect(viewport) || !is_positive_finite(scale) {
        return;
    }

    let dst_x = (viewport.x * scale).round() as i32;
    let dst_y = (viewport.y * scale).round() as i32;
    let dst_x2 = ((viewport.x + viewport.width) * scale).round() as i32;
    let dst_y2 = ((viewport.y + viewport.height) * scale).round() as i32;
    let phys_w = dst_x2 - dst_x;
    let phys_h = dst_y2 - dst_y;
    if phys_w <= 0 || phys_h <= 0 {
        return;
    }

    let Some(mut sub_pixmap) = Pixmap::new(phys_w as u32, phys_h as u32) else {
        return;
    };
    sub_pixmap.fill(Color::TRANSPARENT);
    draw_content(&mut sub_pixmap.as_mut());

    pixmap.draw_pixmap(
        dst_x,
        dst_y,
        sub_pixmap.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );
    scroll.draw_scrollbar(pixmap, viewport, theme, scale);
}

#[inline]
fn is_positive_finite(value: f32) -> bool {
    value.is_finite() && value > 0.0
}

#[inline]
fn is_valid_rect(rect: Rect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
}

#[inline]
fn sanitize_non_negative(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// Linearly blends the RGB channels of `base` toward `overlay` by `t`, preserving `base.a`.
pub fn blend_rgb(base: RgbaColor, overlay: RgbaColor, t: f32) -> RgbaColor {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    let mix = |a: u8, b: u8| -> u8 { (f32::from(a) * inv + f32::from(b) * t).round() as u8 };
    RgbaColor::rgba(
        mix(base.r, overlay.r),
        mix(base.g, overlay.g),
        mix(base.b, overlay.b),
        base.a,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::fill_rect;

    #[test]
    fn slider_value_at_x_clamps_and_guards_invalid_inputs() {
        let rect = Rect::new(20.0, 10.0, 100.0, SLIDER_HEIGHT);
        assert_eq!(slider_value_at_x(rect, 20.0), 0.0);
        assert!((slider_value_at_x(rect, 70.0) - 0.5).abs() < 1e-6);
        assert_eq!(slider_value_at_x(rect, 120.0), 1.0);
        assert_eq!(slider_value_at_x(rect, -50.0), 0.0);
        assert_eq!(slider_value_at_x(rect, 250.0), 1.0);

        let zero_w = Rect::new(20.0, 10.0, 0.0, SLIDER_HEIGHT);
        assert_eq!(slider_value_at_x(zero_w, 25.0), 0.0);

        let neg_w = Rect::new(20.0, 10.0, -40.0, SLIDER_HEIGHT);
        assert_eq!(slider_value_at_x(neg_w, 0.0), 0.0);

        assert_eq!(slider_value_at_x(rect, f32::NAN), 0.0);
        assert_eq!(slider_value_at_x(rect, f32::INFINITY), 0.0);
        assert_eq!(
            slider_value_at_x(Rect::new(f32::NAN, 0.0, 100.0, 20.0), 50.0),
            0.0
        );
        assert_eq!(
            slider_value_at_x(Rect::new(0.0, 0.0, f32::INFINITY, 20.0), 50.0),
            0.0
        );
    }

    #[test]
    fn scroll_state_clamps_and_reports_dirty_only_on_change() {
        let mut scroll = ScrollState::new(100.0);
        assert_eq!(scroll.max_offset(), 0.0);
        assert!(!scroll.scroll_by(20.0));
        assert!(!scroll.scroll_by(-20.0));

        // Content fits inside viewport -> cannot scroll.
        assert!(!scroll.set_heights(80.0, 100.0));
        assert_eq!(scroll.max_offset(), 0.0);
        assert!(!scroll.scroll_by(15.0));

        // Content overflows by 120px.
        assert!(!scroll.set_heights(220.0, 100.0));
        assert_eq!(scroll.max_offset(), 120.0);

        // Edge/no-op/non-finite checks at top.
        assert!(!scroll.scroll_by(0.0));
        assert!(!scroll.scroll_by(-10.0));
        assert!(!scroll.scroll_by(f32::NAN));
        assert!(!scroll.scroll_by(f32::INFINITY));
        assert_eq!(scroll.offset_y, 0.0);

        // Normal scroll down and clamp to bottom.
        assert!(scroll.scroll_by(45.0));
        assert_eq!(scroll.offset_y, 45.0);
        assert!(scroll.scroll_by(200.0));
        assert_eq!(scroll.offset_y, 120.0);
        assert!(!scroll.scroll_by(10.0));

        // Shrinking content re-clamps offset and reports dirty = true.
        assert!(scroll.set_heights(150.0, 100.0));
        assert_eq!(scroll.offset_y, 50.0);
        assert!(!scroll.set_heights(160.0, 100.0));
        assert_eq!(scroll.offset_y, 50.0);

        // Shrinking content to fit resets offset to 0.
        assert!(scroll.set_heights(90.0, 100.0));
        assert_eq!(scroll.offset_y, 0.0);
    }

    #[test]
    fn render_scrolled_viewport_clips_content_strictly_to_viewport() {
        let theme = Theme::default();
        let sentinel = RgbaColor::rgb(0x10, 0x20, 0x30);
        let fill = theme.colors.accent;
        let mut pixmap = Pixmap::new(100, 80).unwrap();
        pixmap.fill(sentinel.to_tiny_skia());

        let viewport = Rect::new(10.0, 15.0, 40.0, 30.0);
        let mut scroll = ScrollState::new(viewport.height);
        scroll.set_heights(120.0, viewport.height);
        scroll.scroll_by(20.0);

        render_scrolled_viewport(
            &mut pixmap.as_mut(),
            viewport,
            &scroll,
            &theme,
            1.0,
            |sub| {
                fill_rect(sub, Rect::new(-40.0, -40.0, 200.0, 200.0), fill, 1.0);
            },
        );

        let sentinel_px = sentinel.to_tiny_skia().premultiply().to_color_u8();
        for y in 0..80u32 {
            for x in 0..100u32 {
                let px = pixmap.pixel(x, y).unwrap();
                let inside = (10..50).contains(&x) && (15..45).contains(&y);
                if inside {
                    assert_ne!(px, sentinel_px, "expected pixel ({x}, {y}) to be drawn");
                } else {
                    assert_eq!(
                        px, sentinel_px,
                        "pixel ({x}, {y}) outside viewport was modified"
                    );
                }
            }
        }

        // Degenerate zero-sized viewport should be a safe no-op.
        render_scrolled_viewport(
            &mut pixmap.as_mut(),
            Rect::new(10.0, 15.0, 0.0, 30.0),
            &scroll,
            &theme,
            1.0,
            |sub| {
                fill_rect(sub, Rect::new(0.0, 0.0, 20.0, 20.0), fill, 1.0);
            },
        );
    }

    #[test]
    fn widget_primitives_smoke_render_without_panicking() {
        let theme = Theme::default();
        let mut pixmap = Pixmap::new(320, 260).unwrap();
        pixmap.fill(Color::TRANSPARENT);
        let mut pm = pixmap.as_mut();

        draw_popover_frame(&mut pm, 300, 240, &theme, 1.0);
        draw_divider(&mut pm, POPUP_PADDING, 40.0, 276.0, &theme, 1.0);
        draw_toggle_pill(
            &mut pm,
            Rect::new(20.0, 50.0, TOGGLE_WIDTH, TOGGLE_HEIGHT),
            false,
            false,
            &theme,
            1.0,
        );
        draw_toggle_pill(
            &mut pm,
            Rect::new(70.0, 50.0, TOGGLE_WIDTH, TOGGLE_HEIGHT),
            false,
            true,
            &theme,
            1.0,
        );
        draw_toggle_pill(
            &mut pm,
            Rect::new(120.0, 50.0, TOGGLE_WIDTH, TOGGLE_HEIGHT),
            true,
            false,
            &theme,
            1.0,
        );
        draw_toggle_pill(
            &mut pm,
            Rect::new(170.0, 50.0, TOGGLE_WIDTH, TOGGLE_HEIGHT),
            true,
            true,
            &theme,
            1.0,
        );
        draw_slider(
            &mut pm,
            Rect::new(20.0, 84.0, 220.0, SLIDER_HEIGHT),
            0.35,
            false,
            &theme,
            1.0,
        );
        draw_slider(
            &mut pm,
            Rect::new(20.0, 112.0, 220.0, SLIDER_HEIGHT),
            0.75,
            true,
            &theme,
            1.0,
        );
        draw_list_row(
            &mut pm,
            Rect::new(20.0, 142.0, 260.0, 28.0),
            true,
            false,
            &theme,
            1.0,
        );
        draw_list_row(
            &mut pm,
            Rect::new(20.0, 174.0, 260.0, 28.0),
            false,
            true,
            &theme,
            1.0,
        );
        draw_list_row(
            &mut pm,
            Rect::new(20.0, 206.0, 260.0, 28.0),
            true,
            true,
            &theme,
            1.0,
        );
        draw_action_tile(
            &mut pm,
            Rect::new(220.0, 48.0, 64.0, 32.0),
            None,
            false,
            &theme,
            1.0,
        );
        draw_action_tile(
            &mut pm,
            Rect::new(220.0, 84.0, 64.0, 32.0),
            Some(theme.colors.amber),
            false,
            &theme,
            1.0,
        );
        draw_action_tile(
            &mut pm,
            Rect::new(220.0, 120.0, 64.0, 32.0),
            Some(theme.colors.red),
            true,
            &theme,
            1.0,
        );

        assert!(pixmap.pixel(150, 120).unwrap().alpha() > 0);
    }
}
