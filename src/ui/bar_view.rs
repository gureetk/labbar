use tiny_skia::{BlendMode, FilterQuality, PixmapMut, PixmapPaint, Transform};

use crate::backends::{BatteryState, BatteryStatus};
use crate::render::{fill_rounded_rect, icons::IconCache, text::TextRenderer};
use crate::settings::TaskbarView;
use crate::state::{AppState, BarHitTarget, Rect, ToplevelInfo, WorkspaceInfo};
use crate::theme::{ColorPalette, RgbaColor};

/// Logical square icon size for taskbar entries (`18×18` logical px per SPEC.md).
const TASKBAR_ICON_PX: u32 = 18;
const TASKBAR_ITEM_WIDTH: f32 = 28.0;
const TASKBAR_ITEM_GAP: f32 = 2.0;
/// Space between two taskbar groups, with a divider line in the middle.
const TASKBAR_GROUP_GAP: f32 = 11.0;
const TASKBAR_DIVIDER_HEIGHT: f32 = 14.0;
/// Padding on each side of the workspace name in front of a taskbar group.
const TASKBAR_LABEL_PAD_X: f32 = 5.0;
const WORKSPACE_MIN_WIDTH: f32 = 24.0;
const WORKSPACE_ITEM_GAP: f32 = 2.0;
const ITEM_INSET_Y: f32 = 3.0;
const INNER_PILL_RADIUS: f32 = 7.0;
const ACTIVE_UNDERLINE_HEIGHT: f32 = 2.0;
const ACTIVE_UNDERLINE_INSET_X: f32 = 5.0;
const APPS_ICON_TEXT_GAP: f32 = 5.0;
const CLUSTER_ICON_TEXT_GAP: f32 = 4.0;

// Font Awesome 6 Free (Solid) / Brands glyph codepoints.
const ICON_APPS_GRID: &str = "\u{f009}"; // fa-table-cells-large
const ICON_WINDOW_FALLBACK: &str = "\u{f2d0}"; // fa-window-maximize
const ICON_BELL_SLASH: &str = "\u{f1f6}"; // fa-bell-slash
const ICON_WIFI: &str = "\u{f1eb}"; // fa-wifi
const ICON_BLUETOOTH: &str = "\u{f294}"; // fa-bluetooth-b (FA6 Brands)
const ICON_VOLUME_MUTE: &str = "\u{f6a9}"; // fa-volume-xmark
const ICON_VOLUME_LOW: &str = "\u{f027}"; // fa-volume-low
const ICON_VOLUME_HIGH: &str = "\u{f028}"; // fa-volume-high
const ICON_BATTERY_EMPTY: &str = "\u{f244}"; // fa-battery-empty
const ICON_BATTERY_QUARTER: &str = "\u{f243}"; // fa-battery-quarter
const ICON_BATTERY_HALF: &str = "\u{f242}"; // fa-battery-half
const ICON_BATTERY_THREE_QUARTERS: &str = "\u{f241}"; // fa-battery-three-quarters
const ICON_BATTERY_FULL: &str = "\u{f240}"; // fa-battery-full
const ICON_SLIDERS: &str = "\u{f1de}"; // fa-sliders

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

/// Updates `app.hovered_bar_target` from `layout.hit_test(x, y)`, setting `app.bar_dirty = true`
/// strictly when the hovered target changes.
///
/// Returns `true` when the hover state changed and dirtied the bar.
pub fn update_bar_hover(app: &mut AppState, layout: &BarLayout, x: f32, y: f32) -> bool {
    let hovered = layout.hit_test(x, y).map(|(_, target)| target);
    if hovered != app.hovered_bar_target {
        app.hovered_bar_target = hovered;
        app.bar_dirty = true;
        true
    } else {
        false
    }
}

/// Clears `app.hovered_bar_target` on pointer leave, setting `app.bar_dirty = true` only when a
/// target was previously hovered.
pub fn clear_bar_hover(app: &mut AppState) -> bool {
    if app.hovered_bar_target.take().is_some() {
        app.bar_dirty = true;
        true
    } else {
        false
    }
}

/// Selects the Font Awesome speaker glyph and semantic color for the bar Volume item.
pub fn volume_visual(volume: f32, muted: bool, colors: &ColorPalette) -> (&'static str, RgbaColor) {
    if muted || !volume.is_finite() || volume <= 0.005 {
        (ICON_VOLUME_MUTE, colors.muted_color())
    } else if volume < 0.5 {
        (ICON_VOLUME_LOW, colors.fg_color())
    } else {
        (ICON_VOLUME_HIGH, colors.fg_color())
    }
}

/// Selects the 5-level Font Awesome battery glyph, semantic color, and optional percentage label.
pub fn battery_visual(
    battery: Option<&BatteryState>,
    colors: &ColorPalette,
) -> (&'static str, RgbaColor, Option<String>) {
    let Some(bat) = battery else {
        return (ICON_BATTERY_FULL, colors.muted_color(), None);
    };
    let pct = bat.percent.min(100);
    let icon = match pct {
        0..=10 => ICON_BATTERY_EMPTY,
        11..=35 => ICON_BATTERY_QUARTER,
        36..=60 => ICON_BATTERY_HALF,
        61..=85 => ICON_BATTERY_THREE_QUARTERS,
        _ => ICON_BATTERY_FULL,
    };
    let color = match bat.status {
        BatteryStatus::Charging | BatteryStatus::Full => colors.green_color(),
        BatteryStatus::Discharging if pct <= 10 => colors.red_color(),
        BatteryStatus::Discharging if pct <= 20 => colors.amber_color(),
        BatteryStatus::Discharging | BatteryStatus::NotCharging | BatteryStatus::Unknown => {
            colors.fg_color()
        }
    };
    (icon, color, Some(format!("{pct}%")))
}

/// A window in the taskbar and the workspace it is on, if known.
#[derive(Debug, Clone, Copy, PartialEq)]
struct TaskbarEntry<'a> {
    window: &'a ToplevelInfo,
    workspace: Option<&'a WorkspaceInfo>,
}

/// Lists the windows for the chosen taskbar view, ordered by workspace.
///
/// Windows on an unknown workspace come last. Both views include them, so they stay reachable.
fn taskbar_entries(state: &AppState) -> Vec<TaskbarEntry<'_>> {
    let show_all = state.settings.taskbar_view == TaskbarView::AllWorkspaces;
    let known = state
        .workspaces
        .iter()
        .filter(|ws| show_all || ws.active)
        .flat_map(|ws| {
            let on_workspace = |tl: &&ToplevelInfo| tl.workspace == Some(ws.id);
            state
                .toplevels
                .iter()
                .filter(on_workspace)
                .map(|window| TaskbarEntry {
                    window,
                    workspace: Some(ws),
                })
        });
    let unknown = state
        .toplevels
        .iter()
        .filter(|tl| {
            !state
                .workspaces
                .iter()
                .any(|ws| tl.workspace == Some(ws.id))
        })
        .map(|window| TaskbarEntry {
            window,
            workspace: None,
        });
    known.chain(unknown).collect()
}

/// Picks the `max_slots` entries to show when there is no room for all, without reordering them.
/// The focused window comes first, then windows on the current workspace, then the rest.
fn select_visible_entries<'a>(
    entries: &[TaskbarEntry<'a>],
    max_slots: usize,
) -> Vec<TaskbarEntry<'a>> {
    let mut picked: Vec<usize> = (0..entries.len()).collect();
    picked.sort_by_key(|&idx| {
        let entry = entries[idx];
        let on_current = entry.workspace.is_some_and(|ws| ws.active);
        (!entry.window.activated, !on_current)
    });
    picked.truncate(max_slots);
    picked.sort_unstable();
    picked.into_iter().map(|idx| entries[idx]).collect()
}

/// Splits ordered entries into one slice per workspace.
fn taskbar_groups<'e, 'a>(
    entries: &'e [TaskbarEntry<'a>],
) -> impl Iterator<Item = &'e [TaskbarEntry<'a>]> {
    entries.chunk_by(|a, b| a.workspace.map(|ws| ws.id) == b.workspace.map(|ws| ws.id))
}

/// Renders the floating translucent dark pill top bar and returns updated hit regions.
pub fn render_bar(
    pixmap: &mut PixmapMut<'_>,
    text: &mut TextRenderer,
    icons: &mut IconCache,
    state: &AppState,
    logical_width: u32,
    scale: f32,
) -> BarLayout {
    let mut layout = BarLayout::default();
    if logical_width == 0 {
        return layout;
    }
    let scale = if scale.is_finite() {
        scale.max(0.5)
    } else {
        1.0
    };

    let bar = &state.theme.bar;
    let colors = &state.theme.colors;
    let font = &state.theme.font;

    let pill_y = bar.margin_top as f32;
    let pill_h = bar.height as f32;
    let inner_y = pill_y + ITEM_INSET_Y;
    let inner_h = (pill_h - ITEM_INSET_Y * 2.0).max(1.0);
    let pill_bg = colors.bg_color().with_alpha(bar.alpha);
    let hover_bg = colors.hover_color();
    let pad_x = bar.pill_padding_x as f32;
    let gap = bar.pill_gap as f32;

    // -----------------------------------------------------------------------
    // Left Zone: Apps pill -> Workspaces pill -> Taskbar pill (when non-empty)
    // -----------------------------------------------------------------------
    let mut left_x = bar.margin_x as f32;

    let apps_label = "Apps";
    let (apps_icon_raw_w, _) =
        text.measure_line(ICON_APPS_GRID, &font.icon_family, font.size, true, scale);
    let apps_icon_w = apps_icon_raw_w.max(font.size);
    let (apps_label_w, _) = text.measure_line(apps_label, &font.family, font.size, false, scale);
    let apps_w = pad_x * 2.0 + apps_icon_w + APPS_ICON_TEXT_GAP + apps_label_w;
    let apps_rect = Rect::new(left_x, pill_y, apps_w, pill_h);
    let apps_bg = if state.hovered_bar_target == Some(BarHitTarget::Apps) {
        hover_bg
    } else {
        pill_bg
    };
    fill_rounded_rect(pixmap, apps_rect, bar.pill_radius, apps_bg, scale);

    let apps_icon_rect = Rect::new(left_x + pad_x, pill_y, apps_icon_w, pill_h);
    text.draw_text_centered(
        pixmap,
        ICON_APPS_GRID,
        apps_icon_rect,
        &font.icon_family,
        font.size,
        true,
        colors.fg_color(),
        scale,
    );
    let apps_label_rect = Rect::new(
        apps_icon_rect.x + apps_icon_rect.width + APPS_ICON_TEXT_GAP,
        pill_y,
        apps_label_w,
        pill_h,
    );
    text.draw_text_centered(
        pixmap,
        apps_label,
        apps_label_rect,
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
        let mut ws_widths = Vec::with_capacity(state.workspaces.len());
        let mut total_items_w = 0.0_f32;
        for ws in &state.workspaces {
            let bold = ws.active || ws.urgent;
            let (tw, _) = text.measure_line(&ws.name, &font.family, font.size, bold, scale);
            let w = (tw + 12.0).max(WORKSPACE_MIN_WIDTH);
            total_items_w += w;
            ws_widths.push(w);
        }
        let gaps_w = ((state.workspaces.len().saturating_sub(1)) as f32) * WORKSPACE_ITEM_GAP;
        let ws_pill = Rect::new(
            left_x,
            pill_y,
            ws_pad * 2.0 + total_items_w + gaps_w,
            pill_h,
        );
        fill_rounded_rect(pixmap, ws_pill, bar.pill_radius, pill_bg, scale);

        let mut wx = left_x + ws_pad;
        for (ws, item_w) in state.workspaces.iter().zip(ws_widths) {
            let item_rect = Rect::new(wx, inner_y, item_w, inner_h);
            let target = BarHitTarget::Workspace(ws.id);
            let is_hovered = state.hovered_bar_target.as_ref() == Some(&target);

            let (bold, text_color) = if ws.active {
                fill_rounded_rect(
                    pixmap,
                    item_rect,
                    INNER_PILL_RADIUS,
                    colors.accent_color(),
                    scale,
                );
                (true, colors.bg_color())
            } else if ws.urgent {
                fill_rounded_rect(
                    pixmap,
                    item_rect,
                    INNER_PILL_RADIUS,
                    colors.red_color(),
                    scale,
                );
                (true, colors.bg_color())
            } else {
                if is_hovered {
                    fill_rounded_rect(pixmap, item_rect, INNER_PILL_RADIUS, hover_bg, scale);
                }
                (false, colors.muted_color())
            };

            text.draw_text_centered(
                pixmap,
                &ws.name,
                item_rect,
                &font.family,
                font.size,
                bold,
                text_color,
                scale,
            );
            layout.regions.push((item_rect, target));
            wx += item_w + WORKSPACE_ITEM_GAP;
        }
        left_x += ws_pill.width + gap;
    }

    // Pre-compute the centered clock pill bounds so the left taskbar pill can cap cleanly
    // before `clock_rect.x - gap` when many windows are open on narrow displays.
    let (clock_tw, _) = text.measure_line(&state.clock_text, &font.family, font.size, false, scale);
    let clock_w = clock_tw + pad_x * 2.0;
    let clock_x = ((logical_width as f32 - clock_w) * 0.5).max(0.0);
    let clock_rect = Rect::new(clock_x, pill_y, clock_w, pill_h);

    let entries = taskbar_entries(state);
    if !entries.is_empty() {
        let tb_pad = bar.workspace_padding_x as f32;
        let max_tb_w = (clock_rect.x - gap - left_x).max(0.0);
        let total = entries.len();

        // Group names only help when several workspaces are on show.
        let small_font_size = (font.size - 1.5).max(9.5);
        let show_labels = state.settings.taskbar_view == TaskbarView::AllWorkspaces;
        let label_widths: Vec<(u32, f32)> = state
            .workspaces
            .iter()
            .filter(|_| show_labels)
            .map(|ws| {
                let (w, _) =
                    text.measure_line(&ws.name, &font.family, small_font_size, ws.active, scale);
                (ws.id, w + TASKBAR_LABEL_PAD_X * 2.0)
            })
            .collect();
        let label_width = |ws: Option<&WorkspaceInfo>| -> f32 {
            ws.and_then(|ws| label_widths.iter().find(|(id, _)| *id == ws.id))
                .map_or(0.0, |(_, w)| *w)
        };
        let items_width = |visible: &[TaskbarEntry]| -> f32 {
            let groups_w: f32 = taskbar_groups(visible)
                .map(|group| {
                    label_width(group[0].workspace)
                        + (group.len() as f32) * TASKBAR_ITEM_WIDTH
                        + ((group.len() - 1) as f32) * TASKBAR_ITEM_GAP
                })
                .sum();
            let group_gaps = taskbar_groups(visible).count().saturating_sub(1);
            tb_pad * 2.0 + groups_w + (group_gaps as f32) * TASKBAR_GROUP_GAP
        };

        let (visible, overflow_badge, tb_w) = if items_width(&entries) <= max_tb_w {
            let w = items_width(&entries);
            (entries, None, w)
        } else {
            let mut chosen: Option<(Vec<TaskbarEntry>, String, f32, f32)> = None;
            for slots in (1..total).rev() {
                let visible = select_visible_entries(&entries, slots);
                let badge = format!("+{}", total - slots);
                let (bw, _) =
                    text.measure_line(&badge, &font.family, small_font_size, false, scale);
                let badge_w = bw + 6.0;
                let candidate_w = items_width(&visible) + TASKBAR_ITEM_GAP + badge_w;
                if candidate_w <= max_tb_w {
                    chosen = Some((visible, badge, badge_w, candidate_w));
                    break;
                }
            }
            if let Some((visible, badge, badge_w, w)) = chosen {
                (visible, Some((badge, badge_w)), w)
            } else {
                let single = select_visible_entries(&entries, 1);
                let w = items_width(&single);
                if w <= max_tb_w {
                    (single, None, w)
                } else {
                    (Vec::new(), None, 0.0)
                }
            }
        };

        if !visible.is_empty() {
            let tb_pill = Rect::new(left_x, pill_y, tb_w, pill_h);
            fill_rounded_rect(pixmap, tb_pill, bar.pill_radius, pill_bg, scale);

            let divider_color = colors.muted_color().with_alpha(0.4);
            let mut tx = left_x + tb_pad;
            for (idx, group) in taskbar_groups(&visible).enumerate() {
                if idx > 0 {
                    // The previous item already added its own gap.
                    tx -= TASKBAR_ITEM_GAP;
                    let divider = Rect::new(
                        tx + (TASKBAR_GROUP_GAP - 1.0) * 0.5,
                        pill_y + (pill_h - TASKBAR_DIVIDER_HEIGHT) * 0.5,
                        1.0,
                        TASKBAR_DIVIDER_HEIGHT,
                    );
                    fill_rounded_rect(pixmap, divider, 0.0, divider_color, scale);
                    tx += TASKBAR_GROUP_GAP;
                }
                if let Some(ws) = group[0].workspace.filter(|_| show_labels) {
                    let label_rect = Rect::new(tx, inner_y, label_width(Some(ws)), inner_h);
                    let label_color = if ws.active {
                        colors.accent_color()
                    } else {
                        colors.muted_color()
                    };
                    text.draw_text_centered(
                        pixmap,
                        &ws.name,
                        label_rect,
                        &font.family,
                        small_font_size,
                        ws.active,
                        label_color,
                        scale,
                    );
                    tx += label_rect.width;
                }
                for TaskbarEntry { window: tl, .. } in group {
                    let item_rect = Rect::new(tx, inner_y, TASKBAR_ITEM_WIDTH, inner_h);
                    let target = BarHitTarget::Toplevel(tl.id);
                    let is_hovered = state.hovered_bar_target.as_ref() == Some(&target);

                    if tl.activated {
                        fill_rounded_rect(pixmap, item_rect, INNER_PILL_RADIUS, hover_bg, scale);
                        let underline_rect = Rect::new(
                            item_rect.x + ACTIVE_UNDERLINE_INSET_X,
                            item_rect.y + item_rect.height - ACTIVE_UNDERLINE_HEIGHT,
                            (item_rect.width - ACTIVE_UNDERLINE_INSET_X * 2.0).max(1.0),
                            ACTIVE_UNDERLINE_HEIGHT,
                        );
                        fill_rounded_rect(
                            pixmap,
                            underline_rect,
                            ACTIVE_UNDERLINE_HEIGHT * 0.5,
                            colors.accent_color(),
                            scale,
                        );
                    } else if is_hovered {
                        fill_rounded_rect(pixmap, item_rect, INNER_PILL_RADIUS, hover_bg, scale);
                    }

                    if let Some(icon) = icons.get_or_load(&tl.app_id, TASKBAR_ICON_PX, scale) {
                        let icon_w = icon.width() as f32;
                        let icon_h = icon.height() as f32;
                        let dst_x = (item_rect.x * scale + (item_rect.width * scale - icon_w) * 0.5)
                            .round() as i32;
                        let dst_y = (item_rect.y * scale
                            + (item_rect.height * scale - icon_h) * 0.5)
                            .round() as i32;
                        let paint = PixmapPaint {
                            opacity: if tl.minimized { 0.5 } else { 1.0 },
                            blend_mode: BlendMode::SourceOver,
                            quality: FilterQuality::Nearest,
                        };
                        pixmap.draw_pixmap(
                            dst_x,
                            dst_y,
                            icon.as_ref().as_ref(),
                            &paint,
                            Transform::identity(),
                            None,
                        );
                    } else {
                        let base_color = if tl.activated {
                            colors.fg_color()
                        } else {
                            colors.muted_color()
                        };
                        let glyph_color = if tl.minimized {
                            base_color.with_alpha(0.5)
                        } else {
                            base_color
                        };
                        text.draw_text_centered(
                            pixmap,
                            ICON_WINDOW_FALLBACK,
                            item_rect,
                            &font.icon_family,
                            font.size,
                            true,
                            glyph_color,
                            scale,
                        );
                    }

                    layout.regions.push((item_rect, target));
                    tx += TASKBAR_ITEM_WIDTH + TASKBAR_ITEM_GAP;
                }
            }

            if let Some((badge, badge_w)) = overflow_badge {
                let badge_rect = Rect::new(tx, inner_y, badge_w, inner_h);
                text.draw_text_centered(
                    pixmap,
                    &badge,
                    badge_rect,
                    &font.family,
                    small_font_size,
                    false,
                    colors.muted_color(),
                    scale,
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Center Zone: Clock pill (+ DND pill immediately to its right when active)
    // -----------------------------------------------------------------------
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
        let (dnd_tw, _) =
            text.measure_line(ICON_BELL_SLASH, &font.icon_family, font.size, true, scale);
        let dnd_w = (dnd_tw.max(font.size) + pad_x * 2.0).max(pill_h);
        let dnd_rect = Rect::new(clock_rect.x + clock_rect.width + gap, pill_y, dnd_w, pill_h);
        let dnd_bg = if state.hovered_bar_target == Some(BarHitTarget::Dnd) {
            hover_bg
        } else {
            pill_bg
        };
        fill_rounded_rect(pixmap, dnd_rect, bar.pill_radius, dnd_bg, scale);
        text.draw_text_centered(
            pixmap,
            ICON_BELL_SLASH,
            dnd_rect,
            &font.icon_family,
            font.size,
            true,
            colors.amber_color(),
            scale,
        );
        layout.regions.push((dnd_rect, BarHitTarget::Dnd));
    }

    // -----------------------------------------------------------------------
    // Right Zone: Unified Status Cluster pill + Sliders (Control Center) pill
    // -----------------------------------------------------------------------
    let (sl_tw, _) = text.measure_line(ICON_SLIDERS, &font.icon_family, font.size, true, scale);
    let sliders_w = (sl_tw.max(font.size) + pad_x * 2.0).max(pill_h);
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
        ICON_SLIDERS,
        sliders_rect,
        &font.icon_family,
        font.size,
        true,
        colors.fg_color(),
        scale,
    );
    layout
        .regions
        .push((sliders_rect, BarHitTarget::ControlCenter));

    let wifi_color = if state.wifi.powered && state.wifi.connected_ssid.is_some() {
        colors.fg_color()
    } else {
        colors.muted_color()
    };
    let bt_color = if state.bluetooth.powered && state.bluetooth.paired.iter().any(|d| d.connected)
    {
        colors.fg_color()
    } else {
        colors.muted_color()
    };
    let (volume_icon, volume_color) =
        volume_visual(state.audio.sink_volume, state.audio.sink_muted, colors);
    let (battery_icon, battery_color, battery_label) =
        battery_visual(state.battery.as_ref(), colors);

    let item_pad = bar.cluster_item_padding_x as f32;
    let cluster_items: [(&str, &str, RgbaColor, Option<&str>, BarHitTarget); 4] = [
        (
            ICON_WIFI,
            &font.icon_family,
            wifi_color,
            None,
            BarHitTarget::Wifi,
        ),
        (
            ICON_BLUETOOTH,
            &font.brand_icon_family,
            bt_color,
            None,
            BarHitTarget::Bluetooth,
        ),
        (
            volume_icon,
            &font.icon_family,
            volume_color,
            None,
            BarHitTarget::Volume,
        ),
        (
            battery_icon,
            &font.icon_family,
            battery_color,
            battery_label.as_deref(),
            BarHitTarget::Battery,
        ),
    ];

    let mut measured = Vec::with_capacity(cluster_items.len());
    let mut cluster_w = 0.0_f32;
    for (glyph, family, icon_color, label, target) in cluster_items {
        let (tw, _) = text.measure_line(glyph, family, font.size, true, scale);
        let icon_w = tw.max(font.size);
        let label_w = label
            .map(|lbl| {
                text.measure_line(lbl, &font.family, font.size, false, scale)
                    .0
            })
            .unwrap_or(0.0);
        let w = if label.is_some() {
            item_pad * 2.0 + icon_w + CLUSTER_ICON_TEXT_GAP + label_w
        } else {
            icon_w + item_pad * 2.0
        };
        cluster_w += w;
        measured.push((glyph, family, icon_color, icon_w, label, label_w, target, w));
    }

    let cluster_x = (sliders_rect.x - gap - cluster_w).max(0.0);
    let cluster_rect = Rect::new(cluster_x, pill_y, cluster_w, pill_h);
    fill_rounded_rect(pixmap, cluster_rect, bar.pill_radius, pill_bg, scale);

    let mut cx = cluster_x;
    for (glyph, family, icon_color, icon_w, label, label_w, target, w) in measured {
        let item_rect = Rect::new(cx, pill_y, w, pill_h);
        let is_hovered = state.hovered_bar_target.as_ref() == Some(&target);
        if is_hovered {
            fill_rounded_rect(pixmap, item_rect, bar.pill_radius, hover_bg, scale);
        }
        if let Some(lbl) = label {
            let icon_rect = Rect::new(cx + item_pad, pill_y, icon_w, pill_h);
            text.draw_text_centered(
                pixmap, glyph, icon_rect, family, font.size, true, icon_color, scale,
            );
            let label_rect = Rect::new(
                icon_rect.x + icon_rect.width + CLUSTER_ICON_TEXT_GAP,
                pill_y,
                label_w,
                pill_h,
            );
            text.draw_text_centered(
                pixmap,
                lbl,
                label_rect,
                &font.family,
                font.size,
                false,
                icon_color,
                scale,
            );
        } else {
            text.draw_text_centered(
                pixmap, glyph, item_rect, family, font.size, true, icon_color, scale,
            );
        }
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
    use crate::state::{ToplevelInfo, WorkspaceInfo};
    use crate::theme::Theme;

    fn rects_overlap(a: Rect, b: Rect) -> bool {
        a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
    }

    fn assert_no_overlaps(layout: &BarLayout) {
        for i in 0..layout.regions.len() {
            for j in (i + 1)..layout.regions.len() {
                let (ra, ta) = &layout.regions[i];
                let (rb, tb) = &layout.regions[j];
                assert!(
                    !rects_overlap(*ra, *rb),
                    "hit regions overlap: {ta:?} ({ra:?}) and {tb:?} ({rb:?})"
                );
            }
        }
    }

    fn find_region(layout: &BarLayout, target: &BarHitTarget) -> Rect {
        layout
            .regions
            .iter()
            .find(|(_, t)| t == target)
            .unwrap_or_else(|| panic!("missing hit target {target:?}"))
            .0
    }

    fn sample_rgba(pixmap: &Pixmap, x: u32, y: u32) -> (u8, u8, u8, u8) {
        let p = pixmap.pixel(x, y).expect("pixel inside pixmap");
        (p.red(), p.green(), p.blue(), p.alpha())
    }

    #[test]
    fn bar_layout_places_left_center_right_hit_targets() {
        let state = AppState::new(Theme::default(), Local::now());
        let mut pixmap = Pixmap::new(1280, 36).unwrap();
        let mut text = TextRenderer::new();
        let mut icons = IconCache::new();

        let layout = render_bar(
            &mut pixmap.as_mut(),
            &mut text,
            &mut icons,
            &state,
            1280,
            1.0,
        );
        assert_no_overlaps(&layout);

        // Apps is on the far left
        let apps = find_region(&layout, &BarHitTarget::Apps);
        assert_eq!(apps.x, 8.0);
        assert_eq!(apps.y, 6.0);
        assert_eq!(apps.height, 30.0);

        // Clock is centered horizontally
        let clock = find_region(&layout, &BarHitTarget::Clock);
        let clock_center = clock.x + clock.width * 0.5;
        assert!((clock_center - 640.0).abs() <= 1.0);

        // DND is hidden when inactive
        assert!(!layout.regions.iter().any(|(_, t)| *t == BarHitTarget::Dnd));

        // All 4 right-cluster targets exist left-to-right before Sliders pill
        let ordered = [
            BarHitTarget::Wifi,
            BarHitTarget::Bluetooth,
            BarHitTarget::Volume,
            BarHitTarget::Battery,
            BarHitTarget::ControlCenter,
        ];
        for pair in ordered.windows(2) {
            let left = find_region(&layout, &pair[0]);
            let right = find_region(&layout, &pair[1]);
            assert!(
                left.x + left.width <= right.x + 0.01,
                "{:?} should be left of {:?}",
                pair[0],
                pair[1]
            );
        }

        // Control Center sliders pill sits 8px from right edge
        let cc = find_region(&layout, &BarHitTarget::ControlCenter);
        assert!(((cc.x + cc.width) - (1280.0 - 8.0)).abs() <= 1.0);
    }

    #[test]
    fn taskbar_collapses_when_empty_and_emits_regions_when_populated() {
        let mut state = AppState::new(Theme::default(), Local::now());
        let mut pixmap = Pixmap::new(1280, 36).unwrap();
        let mut text = TextRenderer::new();
        let mut icons = IconCache::new();

        // Empty toplevels => zero taskbar hit regions and transparent area next to Apps.
        let empty_layout = render_bar(
            &mut pixmap.as_mut(),
            &mut text,
            &mut icons,
            &state,
            1280,
            1.0,
        );
        assert_eq!(
            empty_layout
                .regions
                .iter()
                .filter(|(_, t)| matches!(t, BarHitTarget::Toplevel(_)))
                .count(),
            0
        );
        let apps = find_region(&empty_layout, &BarHitTarget::Apps);
        let probe_x = (apps.x + apps.width + state.theme.bar.pill_gap as f32 + 10.0) as u32;
        assert_eq!(sample_rgba(&pixmap, probe_x, 20).3, 0);

        // Populated toplevels => N regions in order, active gets coral underline.
        state.toplevels = vec![
            ToplevelInfo {
                id: 10,
                app_id: "labbar-missing-icon-a".into(),
                title: "Normal".into(),
                activated: false,
                minimized: false,
                workspace: None,
            },
            ToplevelInfo {
                id: 20,
                app_id: "labbar-missing-icon-b".into(),
                title: "Active".into(),
                activated: true,
                minimized: false,
                workspace: None,
            },
            ToplevelInfo {
                id: 30,
                app_id: "labbar-missing-icon-c".into(),
                title: "Minimized".into(),
                activated: false,
                minimized: true,
                workspace: None,
            },
        ];
        pixmap.fill(tiny_skia::Color::TRANSPARENT);
        let filled_layout = render_bar(
            &mut pixmap.as_mut(),
            &mut text,
            &mut icons,
            &state,
            1280,
            1.0,
        );
        assert_no_overlaps(&filled_layout);

        let tl_ids: Vec<u32> = filled_layout
            .regions
            .iter()
            .filter_map(|(_, t)| match t {
                BarHitTarget::Toplevel(id) => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(tl_ids, vec![10, 20, 30]);

        let active_rect = find_region(&filled_layout, &BarHitTarget::Toplevel(20));
        assert!(
            active_rect.x
                >= apps.x
                    + apps.width
                    + state.theme.bar.pill_gap as f32
                    + state.theme.bar.workspace_padding_x as f32
        );
        // Active taskbar pill shows solid coral (#ff7f6b) 2px bottom underline.
        let underline_x = (active_rect.x + active_rect.width * 0.5) as u32;
        let underline_y = (active_rect.y + active_rect.height - 1.0) as u32;
        assert_eq!(
            sample_rgba(&pixmap, underline_x, underline_y),
            (0xff, 0x7f, 0x6b, 0xff)
        );
        // Active taskbar pill background above the icon uses hover (#2a2c3a).
        let bg_y = (active_rect.y + 1.0) as u32;
        assert_eq!(
            sample_rgba(&pixmap, underline_x, bg_y),
            (0x2a, 0x2c, 0x3a, 0xff)
        );
    }

    #[test]
    fn dnd_pill_is_conditional_on_dnd_active() {
        let mut state = AppState::new(Theme::default(), Local::now());
        let mut pixmap = Pixmap::new(1280, 36).unwrap();
        let mut text = TextRenderer::new();
        let mut icons = IconCache::new();

        let off_layout = render_bar(
            &mut pixmap.as_mut(),
            &mut text,
            &mut icons,
            &state,
            1280,
            1.0,
        );
        assert_eq!(
            off_layout
                .regions
                .iter()
                .filter(|(_, t)| *t == BarHitTarget::Dnd)
                .count(),
            0
        );
        let clock_off = find_region(&off_layout, &BarHitTarget::Clock);
        let after_clock_x = (clock_off.x + clock_off.width + 12.0) as u32;
        assert_eq!(sample_rgba(&pixmap, after_clock_x, 20).3, 0);

        state.dnd_active = true;
        pixmap.fill(tiny_skia::Color::TRANSPARENT);
        let on_layout = render_bar(
            &mut pixmap.as_mut(),
            &mut text,
            &mut icons,
            &state,
            1280,
            1.0,
        );
        assert_no_overlaps(&on_layout);

        let dnd_hits: Vec<Rect> = on_layout
            .regions
            .iter()
            .filter_map(|(r, t)| (*t == BarHitTarget::Dnd).then_some(*r))
            .collect();
        assert_eq!(dnd_hits.len(), 1);

        let clock_on = find_region(&on_layout, &BarHitTarget::Clock);
        let dnd_rect = dnd_hits[0];
        assert_eq!(
            dnd_rect.x,
            clock_on.x + clock_on.width + state.theme.bar.pill_gap as f32
        );
        assert_eq!(dnd_rect.y, state.theme.bar.margin_top as f32);
        assert_eq!(dnd_rect.height, state.theme.bar.height as f32);
    }

    #[test]
    fn workspace_active_and_urgent_pills_are_present_and_non_overlapping() {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.workspaces = vec![
            WorkspaceInfo {
                id: 1,
                name: "1".into(),
                active: false,
                urgent: false,
                hidden: false,
                coordinates: vec![0],
            },
            WorkspaceInfo {
                id: 2,
                name: "2".into(),
                active: true,
                urgent: false,
                hidden: false,
                coordinates: vec![1],
            },
            WorkspaceInfo {
                id: 3,
                name: "3".into(),
                active: false,
                urgent: true,
                hidden: false,
                coordinates: vec![2],
            },
            WorkspaceInfo {
                id: 4,
                name: "4".into(),
                active: false,
                urgent: false,
                hidden: false,
                coordinates: vec![3],
            },
        ];
        state.toplevels = vec![ToplevelInfo {
            id: 99,
            app_id: "labbar-missing-icon-ws".into(),
            title: "Window".into(),
            activated: false,
            minimized: false,
            workspace: None,
        }];

        let mut pixmap = Pixmap::new(1280, 36).unwrap();
        let mut text = TextRenderer::new();
        let mut icons = IconCache::new();
        let layout = render_bar(
            &mut pixmap.as_mut(),
            &mut text,
            &mut icons,
            &state,
            1280,
            1.0,
        );
        assert_no_overlaps(&layout);

        for id in 1..=4 {
            let _ = find_region(&layout, &BarHitTarget::Workspace(id));
        }

        let active_ws = find_region(&layout, &BarHitTarget::Workspace(2));
        let urgent_ws = find_region(&layout, &BarHitTarget::Workspace(3));
        let tl = find_region(&layout, &BarHitTarget::Toplevel(99));
        assert!(urgent_ws.x + urgent_ws.width < tl.x);

        // Active workspace pill is coral (#ff7f6b); urgent workspace pill is red (#f7768e).
        assert_eq!(
            sample_rgba(
                &pixmap,
                (active_ws.x + active_ws.width * 0.5) as u32,
                (active_ws.y + 2.0) as u32
            ),
            (0xff, 0x7f, 0x6b, 0xff)
        );
        assert_eq!(
            sample_rgba(
                &pixmap,
                (urgent_ws.x + urgent_ws.width * 0.5) as u32,
                (urgent_ws.y + 2.0) as u32
            ),
            (0xf7, 0x76, 0x8e, 0xff)
        );
    }

    #[test]
    fn hover_diff_suppresses_dirty_flag_on_unchanged_target() {
        let mut state = AppState::new(Theme::default(), Local::now());
        let mut pixmap = Pixmap::new(1280, 36).unwrap();
        let mut text = TextRenderer::new();
        let mut icons = IconCache::new();
        let layout = render_bar(
            &mut pixmap.as_mut(),
            &mut text,
            &mut icons,
            &state,
            1280,
            1.0,
        );

        let apps = find_region(&layout, &BarHitTarget::Apps);
        let clock = find_region(&layout, &BarHitTarget::Clock);

        state.bar_dirty = false;
        assert!(update_bar_hover(
            &mut state,
            &layout,
            apps.x + 2.0,
            apps.y + 10.0
        ));
        assert_eq!(state.hovered_bar_target, Some(BarHitTarget::Apps));
        assert!(state.bar_dirty);

        // Moving inside the exact same Apps pill must not dirty the bar.
        state.bar_dirty = false;
        assert!(!update_bar_hover(
            &mut state,
            &layout,
            apps.x + apps.width - 2.0,
            apps.y + 15.0
        ));
        assert_eq!(state.hovered_bar_target, Some(BarHitTarget::Apps));
        assert!(!state.bar_dirty);

        // Moving to a different hit target dirties once.
        assert!(update_bar_hover(
            &mut state,
            &layout,
            clock.x + clock.width * 0.5,
            clock.y + 10.0
        ));
        assert_eq!(state.hovered_bar_target, Some(BarHitTarget::Clock));
        assert!(state.bar_dirty);

        // Moving to transparent background clears hover and dirties once.
        state.bar_dirty = false;
        assert!(update_bar_hover(&mut state, &layout, 1.0, 1.0));
        assert_eq!(state.hovered_bar_target, None);
        assert!(state.bar_dirty);

        // Continuing to move over empty space stays clean.
        state.bar_dirty = false;
        assert!(!update_bar_hover(&mut state, &layout, 2.0, 2.0));
        assert!(!state.bar_dirty);

        // clear_bar_hover only dirties when transitioning from Some -> None.
        assert!(!clear_bar_hover(&mut state));
        assert!(!state.bar_dirty);

        assert!(update_bar_hover(
            &mut state,
            &layout,
            apps.x + 5.0,
            apps.y + 5.0
        ));
        state.bar_dirty = false;
        assert!(clear_bar_hover(&mut state));
        assert_eq!(state.hovered_bar_target, None);
        assert!(state.bar_dirty);
    }

    #[test]
    fn battery_visual_levels_and_semantic_colors() {
        let colors = ColorPalette::default();
        let bat = |percent, status| BatteryState {
            percent,
            status,
            watts: None,
            time_remaining_mins: None,
        };

        assert_eq!(
            battery_visual(None, &colors),
            (ICON_BATTERY_FULL, colors.muted_color(), None)
        );
        assert_eq!(
            battery_visual(Some(&bat(100, BatteryStatus::Full)), &colors),
            (
                ICON_BATTERY_FULL,
                colors.green_color(),
                Some("100%".to_owned())
            )
        );
        assert_eq!(
            battery_visual(Some(&bat(50, BatteryStatus::Charging)), &colors),
            (
                ICON_BATTERY_HALF,
                colors.green_color(),
                Some("50%".to_owned())
            )
        );
        assert_eq!(
            battery_visual(Some(&bat(10, BatteryStatus::Charging)), &colors),
            (
                ICON_BATTERY_EMPTY,
                colors.green_color(),
                Some("10%".to_owned())
            )
        );
        assert_eq!(
            battery_visual(Some(&bat(80, BatteryStatus::NotCharging)), &colors),
            (
                ICON_BATTERY_THREE_QUARTERS,
                colors.fg_color(),
                Some("80%".to_owned())
            )
        );
        assert_eq!(
            battery_visual(Some(&bat(100, BatteryStatus::Discharging)), &colors),
            (
                ICON_BATTERY_FULL,
                colors.fg_color(),
                Some("100%".to_owned())
            )
        );
        assert_eq!(
            battery_visual(Some(&bat(50, BatteryStatus::Discharging)), &colors),
            (ICON_BATTERY_HALF, colors.fg_color(), Some("50%".to_owned()))
        );
        assert_eq!(
            battery_visual(Some(&bat(20, BatteryStatus::Discharging)), &colors),
            (
                ICON_BATTERY_QUARTER,
                colors.amber_color(),
                Some("20%".to_owned())
            )
        );
        assert_eq!(
            battery_visual(Some(&bat(10, BatteryStatus::Discharging)), &colors),
            (
                ICON_BATTERY_EMPTY,
                colors.red_color(),
                Some("10%".to_owned())
            )
        );
        assert_eq!(
            battery_visual(Some(&bat(0, BatteryStatus::Discharging)), &colors),
            (
                ICON_BATTERY_EMPTY,
                colors.red_color(),
                Some("0%".to_owned())
            )
        );
        assert_eq!(
            battery_visual(Some(&bat(120, BatteryStatus::Unknown)), &colors),
            (
                ICON_BATTERY_FULL,
                colors.fg_color(),
                Some("100%".to_owned())
            )
        );
    }

    #[test]
    fn volume_visual_handles_muted_zero_low_and_high() {
        let colors = ColorPalette::default();
        assert_eq!(
            volume_visual(0.8, true, &colors),
            (ICON_VOLUME_MUTE, colors.muted_color())
        );
        assert_eq!(
            volume_visual(0.0, false, &colors),
            (ICON_VOLUME_MUTE, colors.muted_color())
        );
        assert_eq!(
            volume_visual(0.005, false, &colors),
            (ICON_VOLUME_MUTE, colors.muted_color())
        );
        assert_eq!(
            volume_visual(f32::NAN, false, &colors),
            (ICON_VOLUME_MUTE, colors.muted_color())
        );
        assert_eq!(
            volume_visual(0.01, false, &colors),
            (ICON_VOLUME_LOW, colors.fg_color())
        );
        assert_eq!(
            volume_visual(0.49, false, &colors),
            (ICON_VOLUME_LOW, colors.fg_color())
        );
        assert_eq!(
            volume_visual(0.5, false, &colors),
            (ICON_VOLUME_HIGH, colors.fg_color())
        );
        assert_eq!(
            volume_visual(1.0, false, &colors),
            (ICON_VOLUME_HIGH, colors.fg_color())
        );
    }

    #[test]
    fn battery_percentage_widens_cluster_without_overlap() {
        let mut state = AppState::new(Theme::default(), Local::now());
        let mut pixmap = Pixmap::new(1280, 36).unwrap();
        let mut text = TextRenderer::new();
        let mut icons = IconCache::new();

        let without_bat = render_bar(
            &mut pixmap.as_mut(),
            &mut text,
            &mut icons,
            &state,
            1280,
            1.0,
        );
        let bat_rect_none = find_region(&without_bat, &BarHitTarget::Battery);

        state.battery = Some(BatteryState {
            percent: 84,
            status: BatteryStatus::Discharging,
            watts: Some(8.5),
            time_remaining_mins: Some(240),
        });
        pixmap.fill(tiny_skia::Color::TRANSPARENT);
        let with_bat = render_bar(
            &mut pixmap.as_mut(),
            &mut text,
            &mut icons,
            &state,
            1280,
            1.0,
        );
        assert_no_overlaps(&with_bat);
        let bat_rect_some = find_region(&with_bat, &BarHitTarget::Battery);
        assert!(bat_rect_some.width > bat_rect_none.width);
    }

    fn workspaces(active: u32) -> Vec<WorkspaceInfo> {
        (1..=4)
            .map(|id| WorkspaceInfo {
                id,
                name: id.to_string(),
                active: id == active,
                urgent: false,
                hidden: false,
                coordinates: vec![id],
            })
            .collect()
    }

    /// Windows `0..`, each on the given workspace.
    fn windows_on(workspaces: &[Option<u32>]) -> Vec<ToplevelInfo> {
        (0..)
            .zip(workspaces)
            .map(|(id, workspace)| ToplevelInfo {
                id,
                app_id: format!("labbar-missing-icon-{id}"),
                title: format!("Window {id}"),
                activated: false,
                minimized: false,
                workspace: *workspace,
            })
            .collect()
    }

    fn window_ids(entries: &[TaskbarEntry]) -> Vec<u32> {
        entries.iter().map(|entry| entry.window.id).collect()
    }

    #[test]
    fn all_workspaces_view_groups_windows_and_puts_unknown_ones_last() {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.workspaces = workspaces(2);
        // Workspace 9 no longer exists, so window 3 counts as unknown.
        state.toplevels = windows_on(&[Some(3), None, Some(1), Some(9), Some(3), Some(1)]);

        let entries = taskbar_entries(&state);
        let groups: Vec<(Option<u32>, Vec<u32>)> = taskbar_groups(&entries)
            .map(|group| (group[0].workspace.map(|ws| ws.id), window_ids(group)))
            .collect();
        assert_eq!(
            groups,
            vec![
                (Some(1), vec![2, 5]),
                (Some(3), vec![0, 4]),
                (None, vec![1, 3]),
            ]
        );
    }

    #[test]
    fn current_workspace_view_hides_only_windows_known_to_be_elsewhere() {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.settings.taskbar_view = TaskbarView::CurrentWorkspace;
        state.workspaces = workspaces(1);
        state.toplevels = windows_on(&[Some(2), Some(1), None, Some(1)]);
        assert_eq!(window_ids(&taskbar_entries(&state)), vec![1, 3, 2]);

        state.workspaces = workspaces(4);
        assert_eq!(window_ids(&taskbar_entries(&state)), vec![2]);

        // Without workspace support in the compositor, every window stays visible.
        state.workspaces.clear();
        assert_eq!(window_ids(&taskbar_entries(&state)), vec![0, 1, 2, 3]);
    }

    #[test]
    fn overflow_keeps_the_focused_window_then_the_current_workspace() {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.workspaces = workspaces(2);
        state.toplevels = windows_on(&[
            Some(1),
            Some(1),
            Some(1),
            Some(2),
            Some(2),
            Some(3),
            Some(3),
        ]);
        state.toplevels[6].activated = true;
        let entries = taskbar_entries(&state);

        let pick = |slots| window_ids(&select_visible_entries(&entries, slots));
        assert_eq!(pick(0), Vec::<u32>::new());
        assert_eq!(pick(1), vec![6]);
        assert_eq!(pick(3), vec![3, 4, 6]);
        assert_eq!(pick(4), vec![0, 3, 4, 6]);
        assert_eq!(pick(20), vec![0, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn groups_are_set_apart_from_each_other() {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.workspaces = workspaces(1);
        state.toplevels = windows_on(&[Some(1), Some(2), Some(1), None]);

        let mut pixmap = Pixmap::new(1280, 36).unwrap();
        let layout = render_bar(
            &mut pixmap.as_mut(),
            &mut TextRenderer::new(),
            &mut IconCache::new(),
            &state,
            1280,
            1.0,
        );
        assert_no_overlaps(&layout);

        let gap_between = |left, right| {
            let left = find_region(&layout, &BarHitTarget::Toplevel(left));
            find_region(&layout, &BarHitTarget::Toplevel(right)).x - (left.x + left.width)
        };
        let approx = |a: f32, b: f32| (a - b).abs() < 0.01;
        assert!(approx(gap_between(0, 2), TASKBAR_ITEM_GAP));
        // The second group starts with its workspace name, the unknown one does not.
        assert!(gap_between(2, 1) > TASKBAR_GROUP_GAP + TASKBAR_LABEL_PAD_X * 2.0);
        assert!(approx(gap_between(1, 3), TASKBAR_GROUP_GAP));
    }

    #[test]
    fn taskbar_caps_width_before_clock_without_overlap() {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.workspaces = workspaces(1);
        state.toplevels = (1..=20)
            .map(|id| ToplevelInfo {
                id,
                app_id: format!("org.example.app{id}"),
                title: format!("App {id}"),
                activated: id == 18,
                minimized: false,
                workspace: (id > 2).then_some(id % 5),
            })
            .collect();

        let mut pixmap = Pixmap::new(900, 36).unwrap();
        let mut text = TextRenderer::new();
        let mut icons = IconCache::new();
        let layout = render_bar(
            &mut pixmap.as_mut(),
            &mut text,
            &mut icons,
            &state,
            900,
            1.0,
        );

        assert_no_overlaps(&layout);
        let clock = find_region(&layout, &BarHitTarget::Clock);
        let taskbar_regions: Vec<(Rect, u32)> = layout
            .regions
            .iter()
            .filter_map(|(r, t)| match *t {
                BarHitTarget::Toplevel(id) => Some((*r, id)),
                _ => None,
            })
            .collect();

        assert!(!taskbar_regions.is_empty());
        assert!(
            taskbar_regions.len() < state.toplevels.len(),
            "expected taskbar to cap entries on 900px bar"
        );
        assert!(
            taskbar_regions.iter().any(|(_, id)| *id == 18),
            "expected activated window #18 to stay visible"
        );
        let gap = state.theme.bar.pill_gap as f32;
        for (rect, _) in taskbar_regions {
            assert!(
                rect.x + rect.width <= clock.x - gap,
                "taskbar item {rect:?} must stay strictly left of clock {clock:?}"
            );
        }
    }

    #[test]
    fn taskbar_hides_cleanly_when_no_room_before_clock() {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.workspaces = (1..=4)
            .map(|id| WorkspaceInfo {
                id,
                name: id.to_string(),
                active: id == 1,
                urgent: false,
                hidden: false,
                coordinates: vec![id],
            })
            .collect();
        state.toplevels = (1..=10)
            .map(|id| ToplevelInfo {
                id,
                app_id: format!("org.example.app{id}"),
                title: format!("App {id}"),
                activated: id == 1,
                minimized: false,
                workspace: None,
            })
            .collect();

        let mut pixmap = Pixmap::new(420, 36).unwrap();
        let mut text = TextRenderer::new();
        let mut icons = IconCache::new();
        let layout = render_bar(
            &mut pixmap.as_mut(),
            &mut text,
            &mut icons,
            &state,
            420,
            1.0,
        );

        let clock = find_region(&layout, &BarHitTarget::Clock);
        for (rect, target) in &layout.regions {
            if matches!(target, BarHitTarget::Toplevel(_)) {
                assert!(
                    rect.x + rect.width <= clock.x,
                    "taskbar item {rect:?} overlapped clock {clock:?}"
                );
            }
        }
    }
}
