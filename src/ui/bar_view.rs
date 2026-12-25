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
const ICON_CLIPBOARD: &str = "\u{f328}"; // fa-clipboard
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
fn volume_visual(volume: f32, muted: bool, colors: &ColorPalette) -> (&'static str, RgbaColor) {
    if muted || !volume.is_finite() || volume <= 0.005 {
        (ICON_VOLUME_MUTE, colors.muted)
    } else if volume < 0.5 {
        (ICON_VOLUME_LOW, colors.fg)
    } else {
        (ICON_VOLUME_HIGH, colors.fg)
    }
}

/// Selects the 5-level Font Awesome battery glyph, semantic color, and optional percentage label.
fn battery_visual(
    battery: Option<&BatteryState>,
    colors: &ColorPalette,
) -> (&'static str, RgbaColor, Option<String>) {
    let Some(bat) = battery else {
        return (ICON_BATTERY_FULL, colors.muted, None);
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
        BatteryStatus::Charging | BatteryStatus::Full => colors.green,
        BatteryStatus::Discharging if pct <= 10 => colors.red,
        BatteryStatus::Discharging if pct <= 20 => colors.amber,
        BatteryStatus::Discharging | BatteryStatus::NotCharging | BatteryStatus::Unknown => {
            colors.fg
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

/// One item of the status cluster on the right of the bar.
#[derive(Debug, Clone, PartialEq)]
pub struct StatusItem {
    target: BarHitTarget,
    glyph: &'static str,
    /// Whether the glyph is in the brand icon font.
    brand: bool,
    color: RgbaColor,
    label: Option<String>,
}

/// What the status cluster shows. The bar only needs redrawing when this changes.
pub fn status_items(state: &AppState) -> Vec<StatusItem> {
    let colors = &state.theme.colors;
    let on_off_color = |on: bool| {
        if on { colors.fg } else { colors.muted }
    };
    let wifi_on = state.wifi.powered && state.wifi.connected_ssid.is_some();
    let bluetooth_on =
        state.bluetooth.powered && state.bluetooth.paired.iter().any(|device| device.connected);
    let (volume_glyph, volume_color) =
        volume_visual(state.audio.sink_volume, state.audio.sink_muted, colors);
    let (battery_glyph, battery_color, battery_label) =
        battery_visual(state.battery.as_ref(), colors);

    let icon = |target, glyph, color| StatusItem {
        target,
        glyph,
        brand: false,
        color,
        label: None,
    };
    let clipboard = state.clipboard.as_ref().map(|clipboard| {
        let has_items = !clipboard.items().is_empty();
        icon(
            BarHitTarget::Clipboard,
            ICON_CLIPBOARD,
            on_off_color(has_items),
        )
    });
    let others = [
        icon(BarHitTarget::Wifi, ICON_WIFI, on_off_color(wifi_on)),
        StatusItem {
            brand: true,
            ..icon(
                BarHitTarget::Bluetooth,
                ICON_BLUETOOTH,
                on_off_color(bluetooth_on),
            )
        },
        icon(BarHitTarget::Volume, volume_glyph, volume_color),
        StatusItem {
            label: battery_label,
            ..icon(BarHitTarget::Battery, battery_glyph, battery_color)
        },
    ];
    clipboard.into_iter().chain(others).collect()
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
    if logical_width == 0 {
        return BarLayout::default();
    }
    let mut painter = BarPainter {
        pixmap,
        text,
        icons,
        state,
        scale: if scale.is_finite() {
            scale.max(0.5)
        } else {
            1.0
        },
        layout: BarLayout::default(),
    };
    let width = logical_width as f32;
    let gap = state.theme.bar.pill_gap as f32;

    let mut left = state.theme.bar.margin_x as f32;
    left += painter.apps(left) + gap;
    if !state.workspaces.is_empty() {
        left += painter.workspaces(left) + gap;
    }
    // The clock stays centered, so the taskbar gets what is left before it.
    let clock = painter.clock_rect(width);
    painter.taskbar(left, (clock.x - gap - left).max(0.0));

    painter.clock(clock);
    if state.dnd_active {
        painter.do_not_disturb(clock.x + clock.width + gap);
    }

    let sliders = painter.sliders(width);
    painter.status_cluster(sliders.x - gap);

    painter.layout
}

/// A text style in the bar.
#[derive(Clone, Copy)]
struct Style<'a> {
    family: &'a str,
    size: f32,
    bold: bool,
}

/// The windows that fit in the taskbar, and the pill they need.
#[derive(Default)]
struct TaskbarFit<'a> {
    visible: Vec<TaskbarEntry<'a>>,
    /// Text and width of the "+3" badge for the windows that do not fit.
    badge: Option<(String, f32)>,
    width: f32,
}

/// Draws the parts of the bar and collects where they can be clicked.
struct BarPainter<'a, 'p> {
    pixmap: &'a mut PixmapMut<'p>,
    text: &'a mut TextRenderer,
    icons: &'a mut IconCache,
    state: &'a AppState,
    scale: f32,
    layout: BarLayout,
}

impl<'a> BarPainter<'a, '_> {
    fn colors(&self) -> &'a ColorPalette {
        &self.state.theme.colors
    }

    fn label_style(&self, bold: bool) -> Style<'a> {
        let font = &self.state.theme.font;
        Style {
            family: &font.family,
            size: font.size,
            bold,
        }
    }

    fn small_label_style(&self, bold: bool) -> Style<'a> {
        Style {
            size: (self.state.theme.font.size - 1.5).max(9.5),
            ..self.label_style(bold)
        }
    }

    fn icon_style(&self) -> Style<'a> {
        Style {
            family: &self.state.theme.font.icon_family,
            ..self.label_style(true)
        }
    }

    fn text_width(&mut self, content: &str, style: Style<'_>) -> f32 {
        let Style { family, size, bold } = style;
        self.text
            .measure_line(content, family, size, bold, self.scale)
            .0
    }

    /// The width of an icon, which is at least as wide as it is tall.
    fn icon_width(&mut self, glyph: &str, style: Style<'_>) -> f32 {
        self.text_width(glyph, style).max(style.size)
    }

    fn draw_text(&mut self, content: &str, rect: Rect, style: Style<'_>, color: RgbaColor) {
        let Style { family, size, bold } = style;
        self.text.draw_text_centered(
            self.pixmap,
            content,
            rect,
            family,
            size,
            bold,
            color,
            self.scale,
        );
    }

    fn fill(&mut self, rect: Rect, radius: f32, color: RgbaColor) {
        fill_rounded_rect(self.pixmap, rect, radius, color, self.scale);
    }

    fn is_hovered(&self, target: BarHitTarget) -> bool {
        self.state.hovered_bar_target == Some(target)
    }

    /// A rectangle from `x` to `x + width` over the full height of the pills.
    fn pill_rect(&self, x: f32, width: f32) -> Rect {
        let bar = &self.state.theme.bar;
        Rect::new(x, bar.margin_top as f32, width, bar.height as f32)
    }

    /// A rectangle for an item inside a pill, with some space above and below.
    fn item_rect(&self, x: f32, width: f32) -> Rect {
        let pill = self.pill_rect(x, width);
        Rect::new(
            x,
            pill.y + ITEM_INSET_Y,
            width,
            (pill.height - ITEM_INSET_Y * 2.0).max(1.0),
        )
    }

    /// Draws the background of a pill that only holds other items.
    fn pill(&mut self, rect: Rect) {
        let bar = &self.state.theme.bar;
        let color = self.colors().bg.with_alpha(bar.alpha);
        self.fill(rect, bar.pill_radius, color);
    }

    /// Draws the background of a pill that can be clicked as a whole.
    fn button_pill(&mut self, rect: Rect, target: BarHitTarget) {
        if self.is_hovered(target) {
            let radius = self.state.theme.bar.pill_radius;
            self.fill(rect, radius, self.colors().hover);
        } else {
            self.pill(rect);
        }
        self.layout.regions.push((rect, target));
    }

    /// The width of a pill with a single icon.
    fn icon_pill_width(&mut self, glyph: &str) -> f32 {
        let bar = &self.state.theme.bar;
        let icon_width = self.icon_width(glyph, self.icon_style());
        (icon_width + bar.pill_padding_x as f32 * 2.0).max(bar.height as f32)
    }

    /// Draws the launcher button and returns its width.
    fn apps(&mut self, x: f32) -> f32 {
        const LABEL: &str = "Apps";
        let pad_x = self.state.theme.bar.pill_padding_x as f32;
        let color = self.colors().fg;
        let label_style = self.label_style(false);
        let icon_width = self.icon_width(ICON_APPS_GRID, self.icon_style());
        let label_width = self.text_width(LABEL, label_style);
        let width = pad_x * 2.0 + icon_width + APPS_ICON_TEXT_GAP + label_width;
        self.button_pill(self.pill_rect(x, width), BarHitTarget::Apps);

        let icon_x = x + pad_x;
        let icon_rect = self.pill_rect(icon_x, icon_width);
        self.draw_text(ICON_APPS_GRID, icon_rect, self.icon_style(), color);
        let label_rect = self.pill_rect(icon_x + icon_width + APPS_ICON_TEXT_GAP, label_width);
        self.draw_text(LABEL, label_rect, label_style, color);
        width
    }

    /// Draws the workspace buttons and returns the width of their pill.
    fn workspaces(&mut self, x: f32) -> f32 {
        let state = self.state;
        let colors = self.colors();
        let pad_x = state.theme.bar.workspace_padding_x as f32;

        let widths: Vec<f32> = state
            .workspaces
            .iter()
            .map(|ws| {
                let style = self.label_style(ws.active || ws.urgent);
                (self.text_width(&ws.name, style) + 12.0).max(WORKSPACE_MIN_WIDTH)
            })
            .collect();
        let gaps = widths.len().saturating_sub(1) as f32 * WORKSPACE_ITEM_GAP;
        let pill_width = pad_x * 2.0 + widths.iter().sum::<f32>() + gaps;
        self.pill(self.pill_rect(x, pill_width));

        let mut item_x = x + pad_x;
        for (ws, width) in state.workspaces.iter().zip(widths) {
            let rect = self.item_rect(item_x, width);
            let target = BarHitTarget::Workspace(ws.id);
            let highlight = if ws.active {
                Some(colors.accent)
            } else if ws.urgent {
                Some(colors.red)
            } else {
                None
            };
            let text_color = if let Some(color) = highlight {
                self.fill(rect, INNER_PILL_RADIUS, color);
                colors.bg
            } else {
                if self.is_hovered(target) {
                    self.fill(rect, INNER_PILL_RADIUS, colors.hover);
                }
                colors.muted
            };
            let style = self.label_style(highlight.is_some());
            self.draw_text(&ws.name, rect, style, text_color);
            self.layout.regions.push((rect, target));
            item_x += width + WORKSPACE_ITEM_GAP;
        }
        pill_width
    }

    /// Draws the open windows in a pill of at most `max_width`.
    fn taskbar(&mut self, x: f32, max_width: f32) {
        let state = self.state;
        let entries = taskbar_entries(state);
        // Workspace names only help when several workspaces are on show.
        let label_widths: Vec<(u32, f32)> = match state.settings.taskbar_view {
            TaskbarView::CurrentWorkspace => Vec::new(),
            TaskbarView::AllWorkspaces => state
                .workspaces
                .iter()
                .map(|ws| {
                    let style = self.small_label_style(ws.active);
                    let width = self.text_width(&ws.name, style) + TASKBAR_LABEL_PAD_X * 2.0;
                    (ws.id, width)
                })
                .collect(),
        };

        let fit = self.fit_taskbar(&entries, &label_widths, max_width);
        if fit.visible.is_empty() {
            return;
        }
        self.pill(self.pill_rect(x, fit.width));

        let mut item_x = x + state.theme.bar.workspace_padding_x as f32;
        for (idx, group) in taskbar_groups(&fit.visible).enumerate() {
            if idx > 0 {
                item_x -= TASKBAR_ITEM_GAP; // The previous item already added its own gap.
                self.taskbar_divider(item_x);
                item_x += TASKBAR_GROUP_GAP;
            }
            if let Some(ws) = group[0].workspace {
                let width = label_width(&label_widths, ws);
                self.taskbar_label(ws, item_x, width);
                item_x += width;
            }
            for entry in group {
                self.taskbar_window(entry.window, item_x);
                item_x += TASKBAR_ITEM_WIDTH + TASKBAR_ITEM_GAP;
            }
        }

        if let Some((badge, width)) = fit.badge {
            let rect = self.item_rect(item_x, width);
            let style = self.small_label_style(false);
            self.draw_text(&badge, rect, style, self.colors().muted);
        }
    }

    /// Picks as many windows as fit in `max_width`, with a badge that counts the others.
    fn fit_taskbar(
        &mut self,
        entries: &[TaskbarEntry<'a>],
        label_widths: &[(u32, f32)],
        max_width: f32,
    ) -> TaskbarFit<'a> {
        let pad_x = self.state.theme.bar.workspace_padding_x as f32;
        let width_of = |visible: &[TaskbarEntry]| pad_x * 2.0 + items_width(visible, label_widths);

        let width = width_of(entries);
        if width <= max_width {
            return TaskbarFit {
                visible: entries.to_vec(),
                badge: None,
                width,
            };
        }
        for slots in (1..entries.len()).rev() {
            let visible = select_visible_entries(entries, slots);
            let badge = format!("+{}", entries.len() - slots);
            let badge_width = self.text_width(&badge, self.small_label_style(false)) + 6.0;
            let width = width_of(&visible) + TASKBAR_ITEM_GAP + badge_width;
            if width <= max_width {
                return TaskbarFit {
                    visible,
                    badge: Some((badge, badge_width)),
                    width,
                };
            }
        }
        let visible = select_visible_entries(entries, 1);
        let width = width_of(&visible);
        if width <= max_width {
            return TaskbarFit {
                visible,
                badge: None,
                width,
            };
        }
        TaskbarFit::default()
    }

    fn taskbar_divider(&mut self, x: f32) {
        let pill = self.pill_rect(x, TASKBAR_GROUP_GAP);
        let rect = Rect::new(
            x + (TASKBAR_GROUP_GAP - 1.0) * 0.5,
            pill.y + (pill.height - TASKBAR_DIVIDER_HEIGHT) * 0.5,
            1.0,
            TASKBAR_DIVIDER_HEIGHT,
        );
        self.fill(rect, 0.0, self.colors().muted.with_alpha(0.4));
    }

    fn taskbar_label(&mut self, ws: &WorkspaceInfo, x: f32, width: f32) {
        if width <= 0.0 {
            return;
        }
        let color = if ws.active {
            self.colors().accent
        } else {
            self.colors().muted
        };
        let rect = self.item_rect(x, width);
        self.draw_text(&ws.name, rect, self.small_label_style(ws.active), color);
    }

    fn taskbar_window(&mut self, window: &ToplevelInfo, x: f32) {
        let colors = self.colors();
        let rect = self.item_rect(x, TASKBAR_ITEM_WIDTH);
        let target = BarHitTarget::Toplevel(window.id);

        if window.activated || self.is_hovered(target) {
            self.fill(rect, INNER_PILL_RADIUS, colors.hover);
        }
        if window.activated {
            let underline = Rect::new(
                rect.x + ACTIVE_UNDERLINE_INSET_X,
                rect.y + rect.height - ACTIVE_UNDERLINE_HEIGHT,
                (rect.width - ACTIVE_UNDERLINE_INSET_X * 2.0).max(1.0),
                ACTIVE_UNDERLINE_HEIGHT,
            );
            self.fill(underline, ACTIVE_UNDERLINE_HEIGHT * 0.5, colors.accent);
        }

        let opacity = if window.minimized { 0.5 } else { 1.0 };
        let icon = self
            .icons
            .get_or_load(&window.app_id, TASKBAR_ICON_PX, self.scale);
        if let Some(icon) = icon {
            let centered = |start: f32, size: f32, icon_size: u32| {
                let offset = (size * self.scale - icon_size as f32) * 0.5;
                (start * self.scale + offset).round() as i32
            };
            let paint = PixmapPaint {
                opacity,
                blend_mode: BlendMode::SourceOver,
                quality: FilterQuality::Nearest,
            };
            self.pixmap.draw_pixmap(
                centered(rect.x, rect.width, icon.width()),
                centered(rect.y, rect.height, icon.height()),
                icon.as_ref().as_ref(),
                &paint,
                Transform::identity(),
                None,
            );
        } else {
            let color = if window.activated {
                colors.fg
            } else {
                colors.muted
            };
            let style = self.icon_style();
            self.draw_text(ICON_WINDOW_FALLBACK, rect, style, color.with_alpha(opacity));
        }
        self.layout.regions.push((rect, target));
    }

    /// Where the clock goes: in the middle of a bar of `bar_width`.
    fn clock_rect(&mut self, bar_width: f32) -> Rect {
        let pad_x = self.state.theme.bar.pill_padding_x as f32;
        let width = self.text_width(&self.state.clock_text, self.label_style(false)) + pad_x * 2.0;
        self.pill_rect(((bar_width - width) * 0.5).max(0.0), width)
    }

    fn clock(&mut self, rect: Rect) {
        self.button_pill(rect, BarHitTarget::Clock);
        let color = self.colors().fg;
        self.draw_text(&self.state.clock_text, rect, self.label_style(false), color);
    }

    fn do_not_disturb(&mut self, x: f32) {
        let width = self.icon_pill_width(ICON_BELL_SLASH);
        let rect = self.pill_rect(x, width);
        self.button_pill(rect, BarHitTarget::Dnd);
        let color = self.colors().amber;
        self.draw_text(ICON_BELL_SLASH, rect, self.icon_style(), color);
    }

    /// Draws the Control Center button at the end of the bar and returns where it is.
    fn sliders(&mut self, bar_width: f32) -> Rect {
        let width = self.icon_pill_width(ICON_SLIDERS);
        let margin = self.state.theme.bar.margin_x as f32;
        let rect = self.pill_rect((bar_width - margin - width).max(0.0), width);
        self.button_pill(rect, BarHitTarget::ControlCenter);
        let color = self.colors().fg;
        self.draw_text(ICON_SLIDERS, rect, self.icon_style(), color);
        rect
    }

    /// Draws the status items in one pill that ends at `right`.
    fn status_cluster(&mut self, right: f32) {
        let bar = &self.state.theme.bar;
        let pad_x = bar.cluster_item_padding_x as f32;
        let label_style = self.label_style(false);

        let items = status_items(self.state).into_iter().map(|item| {
            let icon_style = Style {
                family: if item.brand {
                    &self.state.theme.font.brand_icon_family
                } else {
                    &self.state.theme.font.icon_family
                },
                ..self.icon_style()
            };
            let icon_width = self.icon_width(item.glyph, icon_style);
            let label_width = item
                .label
                .as_ref()
                .map(|label| self.text_width(label, label_style));
            (item, icon_style, icon_width, label_width)
        });
        let items: Vec<_> = items.collect();
        let item_width = |icon_width: f32, label_width: Option<f32>| {
            pad_x * 2.0 + icon_width + label_width.map_or(0.0, |w| CLUSTER_ICON_TEXT_GAP + w)
        };
        let width: f32 = items
            .iter()
            .map(|(_, _, icon, label)| item_width(*icon, *label))
            .sum();

        let mut x = (right - width).max(0.0);
        self.pill(self.pill_rect(x, width));
        for (item, icon_style, icon_width, label_width) in items {
            let rect = self.pill_rect(x, item_width(icon_width, label_width));
            if self.is_hovered(item.target) {
                self.fill(rect, bar.pill_radius, self.colors().hover);
            }
            let icon_rect = self.pill_rect(x + pad_x, icon_width);
            self.draw_text(item.glyph, icon_rect, icon_style, item.color);
            if let (Some(label), Some(label_width)) = (&item.label, label_width) {
                let label_x = icon_rect.x + icon_width + CLUSTER_ICON_TEXT_GAP;
                let label_rect = self.pill_rect(label_x, label_width);
                self.draw_text(label, label_rect, label_style, item.color);
            }
            self.layout.regions.push((rect, item.target));
            x += rect.width;
        }
    }
}

fn label_width(label_widths: &[(u32, f32)], ws: &WorkspaceInfo) -> f32 {
    label_widths
        .iter()
        .find(|(id, _)| *id == ws.id)
        .map_or(0.0, |(_, width)| *width)
}

/// The width of taskbar entries with their workspace names and the gaps between them.
fn items_width(entries: &[TaskbarEntry<'_>], label_widths: &[(u32, f32)]) -> f32 {
    let groups: f32 = taskbar_groups(entries)
        .map(|group| {
            group[0]
                .workspace
                .map_or(0.0, |ws| label_width(label_widths, ws))
                + group.len() as f32 * TASKBAR_ITEM_WIDTH
                + (group.len() - 1) as f32 * TASKBAR_ITEM_GAP
        })
        .sum();
    let gaps = taskbar_groups(entries).count().saturating_sub(1);
    groups + gaps as f32 * TASKBAR_GROUP_GAP
}

#[cfg(test)]
mod tests {
    use chrono::Local;
    use tiny_skia::Pixmap;

    use super::*;
    use crate::clipboard::{Clipboard, Format};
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
    fn clipboard_button_needs_compositor_support_and_dims_while_empty() {
        let mut state = AppState::new(Theme::default(), Local::now());
        let button = |state: &AppState| {
            let first = status_items(state).swap_remove(0);
            (first.target == BarHitTarget::Clipboard).then_some(first.color)
        };
        assert_eq!(button(&state), None);

        state.clipboard = Some(Clipboard::default());
        assert_eq!(button(&state), Some(state.theme.colors.muted));

        let text = Format {
            mime: "text/plain".into(),
            data: b"hello".into(),
        };
        state.clipboard.as_mut().unwrap().add(vec![text]);
        assert_eq!(button(&state), Some(state.theme.colors.fg));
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
                activated: false,
                minimized: false,
                workspace: None,
            },
            ToplevelInfo {
                id: 20,
                app_id: "labbar-missing-icon-b".into(),
                activated: true,
                minimized: false,
                workspace: None,
            },
            ToplevelInfo {
                id: 30,
                app_id: "labbar-missing-icon-c".into(),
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
            (ICON_BATTERY_FULL, colors.muted, None)
        );
        assert_eq!(
            battery_visual(Some(&bat(100, BatteryStatus::Full)), &colors),
            (ICON_BATTERY_FULL, colors.green, Some("100%".to_owned()))
        );
        assert_eq!(
            battery_visual(Some(&bat(50, BatteryStatus::Charging)), &colors),
            (ICON_BATTERY_HALF, colors.green, Some("50%".to_owned()))
        );
        assert_eq!(
            battery_visual(Some(&bat(10, BatteryStatus::Charging)), &colors),
            (ICON_BATTERY_EMPTY, colors.green, Some("10%".to_owned()))
        );
        assert_eq!(
            battery_visual(Some(&bat(80, BatteryStatus::NotCharging)), &colors),
            (
                ICON_BATTERY_THREE_QUARTERS,
                colors.fg,
                Some("80%".to_owned())
            )
        );
        assert_eq!(
            battery_visual(Some(&bat(100, BatteryStatus::Discharging)), &colors),
            (ICON_BATTERY_FULL, colors.fg, Some("100%".to_owned()))
        );
        assert_eq!(
            battery_visual(Some(&bat(50, BatteryStatus::Discharging)), &colors),
            (ICON_BATTERY_HALF, colors.fg, Some("50%".to_owned()))
        );
        assert_eq!(
            battery_visual(Some(&bat(20, BatteryStatus::Discharging)), &colors),
            (ICON_BATTERY_QUARTER, colors.amber, Some("20%".to_owned()))
        );
        assert_eq!(
            battery_visual(Some(&bat(10, BatteryStatus::Discharging)), &colors),
            (ICON_BATTERY_EMPTY, colors.red, Some("10%".to_owned()))
        );
        assert_eq!(
            battery_visual(Some(&bat(0, BatteryStatus::Discharging)), &colors),
            (ICON_BATTERY_EMPTY, colors.red, Some("0%".to_owned()))
        );
        assert_eq!(
            battery_visual(Some(&bat(120, BatteryStatus::Unknown)), &colors),
            (ICON_BATTERY_FULL, colors.fg, Some("100%".to_owned()))
        );
    }

    #[test]
    fn volume_visual_handles_muted_zero_low_and_high() {
        let colors = ColorPalette::default();
        assert_eq!(
            volume_visual(0.8, true, &colors),
            (ICON_VOLUME_MUTE, colors.muted)
        );
        assert_eq!(
            volume_visual(0.0, false, &colors),
            (ICON_VOLUME_MUTE, colors.muted)
        );
        assert_eq!(
            volume_visual(0.005, false, &colors),
            (ICON_VOLUME_MUTE, colors.muted)
        );
        assert_eq!(
            volume_visual(f32::NAN, false, &colors),
            (ICON_VOLUME_MUTE, colors.muted)
        );
        assert_eq!(
            volume_visual(0.01, false, &colors),
            (ICON_VOLUME_LOW, colors.fg)
        );
        assert_eq!(
            volume_visual(0.49, false, &colors),
            (ICON_VOLUME_LOW, colors.fg)
        );
        assert_eq!(
            volume_visual(0.5, false, &colors),
            (ICON_VOLUME_HIGH, colors.fg)
        );
        assert_eq!(
            volume_visual(1.0, false, &colors),
            (ICON_VOLUME_HIGH, colors.fg)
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
