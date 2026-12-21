use tiny_skia::PixmapMut;

use crate::render::{fill_rounded_rect, text::TextRenderer};
use crate::state::{AppState, BarHitTarget, Rect};

/// Computed hit regions from the latest top bar render pass.
#[derive(Debug, Default, Clone)]
pub struct BarLayout {
    pub regions: Vec<(Rect, BarHitTarget)>,
}

impl BarLayout {
    /// Returns the hit target and its logical bounding rectangle containing `(x, y)`.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<(Rect, BarHitTarget)> {
        self.regions
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(x, y))
            .cloned()
    }
}

/// Renders the floating translucent dark pill top bar and returns updated hit regions.
///
/// Milestone 1 (`PR-1.3`) extends this view with full-color taskbar icons, exact Font Awesome
/// glyph states, and DND pill polish; Milestone 2 (`PR-2.6`) wires live backend icons/colors.
pub fn render_bar(
    pixmap: &mut PixmapMut<'_>,
    text: &mut TextRenderer,
    state: &AppState,
    logical_width: u32,
    scale: f32,
) -> BarLayout {
    let mut layout = BarLayout::default();
    if logical_width == 0 {
        return layout;
    }

    let bar = &state.theme.bar;
    let colors = &state.theme.colors;
    let font = &state.theme.font;

    let pill_y = bar.margin_top as f32;
    let pill_h = bar.height as f32;
    let pill_bg = colors.bg_color().with_alpha(bar.alpha);
    let hover_bg = colors.hover_color();
    let pad_x = bar.pill_padding_x as f32;
    let gap = bar.pill_gap as f32;

    // -----------------------------------------------------------------------
    // Left Zone: Apps pill (+ Workspaces pill if present)
    // -----------------------------------------------------------------------
    let mut left_x = bar.margin_x as f32;

    let apps_label = "Apps";
    let (apps_tw, _) = text.measure_line(apps_label, &font.family, font.size, false, scale);
    let apps_rect = Rect::new(left_x, pill_y, apps_tw + pad_x * 2.0, pill_h);
    let apps_bg = if state.hovered_bar_target == Some(BarHitTarget::Apps) {
        hover_bg
    } else {
        pill_bg
    };
    fill_rounded_rect(pixmap, apps_rect, bar.pill_radius, apps_bg, scale);
    text.draw_text_centered(
        pixmap,
        apps_label,
        apps_rect,
        &font.family,
        font.size,
        false,
        colors.fg_color(),
        scale,
    );
    layout.regions.push((apps_rect, BarHitTarget::Apps));
    left_x += apps_rect.width + gap;

    if !state.workspaces.is_empty() {
        let ws_pad = bar.workspace_padding_x as f32;
        let item_w = 24.0;
        let item_gap = 2.0;
        let count = state.workspaces.len() as f32;
        let total_w = ws_pad * 2.0 + count * item_w + (count - 1.0).max(0.0) * item_gap;
        let ws_pill = Rect::new(left_x, pill_y, total_w, pill_h);
        fill_rounded_rect(pixmap, ws_pill, bar.pill_radius, pill_bg, scale);

        let mut wx = left_x + ws_pad;
        for ws in &state.workspaces {
            let item_rect = Rect::new(wx, pill_y + 3.0, item_w, (pill_h - 6.0).max(1.0));
            let target = BarHitTarget::Workspace(ws.id);
            let is_hovered = state.hovered_bar_target.as_ref() == Some(&target);

            let text_color = if ws.active {
                fill_rounded_rect(pixmap, item_rect, 7.0, colors.accent_color(), scale);
                colors.bg_color()
            } else if ws.urgent {
                fill_rounded_rect(pixmap, item_rect, 7.0, colors.red_color(), scale);
                colors.bg_color()
            } else {
                if is_hovered {
                    fill_rounded_rect(pixmap, item_rect, 7.0, hover_bg, scale);
                }
                colors.muted_color()
            };

            text.draw_text_centered(
                pixmap,
                &ws.name,
                item_rect,
                &font.family,
                font.size,
                ws.active,
                text_color,
                scale,
            );
            layout.regions.push((item_rect, target));
            wx += item_w + item_gap;
        }
    }

    // -----------------------------------------------------------------------
    // Center Zone: Clock pill (+ DND pill when active)
    // -----------------------------------------------------------------------
    let (clock_tw, _) = text.measure_line(&state.clock_text, &font.family, font.size, false, scale);
    let clock_w = clock_tw + pad_x * 2.0;
    let clock_x = ((logical_width as f32 - clock_w) * 0.5).max(0.0);
    let clock_rect = Rect::new(clock_x, pill_y, clock_w, pill_h);
    let clock_bg = if state.hovered_bar_target == Some(BarHitTarget::Clock) {
        hover_bg
    } else {
        pill_bg
    };
    fill_rounded_rect(pixmap, clock_rect, bar.pill_radius, clock_bg, scale);
    text.draw_text_centered(
        pixmap,
        &state.clock_text,
        clock_rect,
        &font.family,
        font.size,
        false,
        colors.fg_color(),
        scale,
    );
    layout.regions.push((clock_rect, BarHitTarget::Clock));

    if state.dnd_active {
        let dnd_rect = Rect::new(clock_rect.x + clock_rect.width + gap, pill_y, 32.0, pill_h);
        let dnd_bg = if state.hovered_bar_target == Some(BarHitTarget::Dnd) {
            hover_bg
        } else {
            pill_bg
        };
        fill_rounded_rect(pixmap, dnd_rect, bar.pill_radius, dnd_bg, scale);
        text.draw_text_centered(
            pixmap,
            "DND",
            dnd_rect,
            &font.family,
            font.size - 2.0,
            true,
            colors.amber_color(),
            scale,
        );
        layout.regions.push((dnd_rect, BarHitTarget::Dnd));
    }

    // -----------------------------------------------------------------------
    // Right Zone: Unified Status Cluster pill + Sliders (Control Center) pill
    // -----------------------------------------------------------------------
    let sliders_label = "CC";
    let (sl_tw, _) = text.measure_line(sliders_label, &font.family, font.size, false, scale);
    let sliders_w = (sl_tw + pad_x * 2.0).max(34.0);
    let sliders_x = (logical_width as f32 - bar.margin_x as f32 - sliders_w).max(0.0);
    let sliders_rect = Rect::new(sliders_x, pill_y, sliders_w, pill_h);
    let sliders_bg = if state.hovered_bar_target == Some(BarHitTarget::ControlCenter) {
        hover_bg
    } else {
        pill_bg
    };
    fill_rounded_rect(pixmap, sliders_rect, bar.pill_radius, sliders_bg, scale);
    text.draw_text_centered(
        pixmap,
        sliders_label,
        sliders_rect,
        &font.family,
        font.size,
        false,
        colors.fg_color(),
        scale,
    );
    layout
        .regions
        .push((sliders_rect, BarHitTarget::ControlCenter));

    let item_pad = bar.cluster_item_padding_x as f32;
    let cluster_items: [(&str, BarHitTarget); 5] = [
        ("WiFi", BarHitTarget::Wifi),
        ("BT", BarHitTarget::Bluetooth),
        ("Vol", BarHitTarget::Volume),
        ("Bri", BarHitTarget::Brightness),
        ("Bat", BarHitTarget::Battery),
    ];

    let mut measured = Vec::with_capacity(cluster_items.len());
    let mut cluster_w = 0.0_f32;
    for (label, target) in cluster_items {
        let (tw, _) = text.measure_line(label, &font.family, font.size - 1.0, false, scale);
        let w = tw + item_pad * 2.0;
        cluster_w += w;
        measured.push((label, target, w));
    }

    let cluster_x = (sliders_rect.x - gap - cluster_w).max(0.0);
    let cluster_rect = Rect::new(cluster_x, pill_y, cluster_w, pill_h);
    fill_rounded_rect(pixmap, cluster_rect, bar.pill_radius, pill_bg, scale);

    let mut cx = cluster_x;
    for (label, target, w) in measured {
        let item_rect = Rect::new(cx, pill_y, w, pill_h);
        if state.hovered_bar_target.as_ref() == Some(&target) {
            fill_rounded_rect(pixmap, item_rect, bar.pill_radius, hover_bg, scale);
        }
        text.draw_text_centered(
            pixmap,
            label,
            item_rect,
            &font.family,
            font.size - 1.0,
            false,
            colors.muted_color(),
            scale,
        );
        layout.regions.push((item_rect, target));
        cx += w;
    }

    layout
}

#[cfg(test)]
mod tests {
    use chrono::Local;
    use tiny_skia::Pixmap;

    use super::*;
    use crate::theme::Theme;

    #[test]
    fn bar_layout_places_left_center_right_hit_targets() {
        let state = AppState::new(Theme::default(), Local::now());
        let mut pixmap = Pixmap::new(1280, 36).unwrap();
        let mut text = TextRenderer::new();

        let layout = render_bar(&mut pixmap.as_mut(), &mut text, &state, 1280, 1.0);

        // Apps is on the far left
        let apps = layout
            .regions
            .iter()
            .find(|(_, t)| *t == BarHitTarget::Apps)
            .expect("Apps target missing");
        assert_eq!(apps.0.x, 8.0);
        assert_eq!(apps.0.y, 6.0);
        assert_eq!(apps.0.height, 30.0);

        // Clock is centered horizontally
        let clock = layout
            .regions
            .iter()
            .find(|(_, t)| *t == BarHitTarget::Clock)
            .expect("Clock target missing");
        let clock_center = clock.0.x + clock.0.width * 0.5;
        assert!((clock_center - 640.0).abs() <= 1.0);

        // DND is hidden when inactive
        assert!(!layout.regions.iter().any(|(_, t)| *t == BarHitTarget::Dnd));

        // Control Center sliders pill sits 8px from right edge
        let cc = layout
            .regions
            .iter()
            .find(|(_, t)| *t == BarHitTarget::ControlCenter)
            .expect("ControlCenter target missing");
        assert!(((cc.0.x + cc.0.width) - (1280.0 - 8.0)).abs() <= 1.0);
    }
}
