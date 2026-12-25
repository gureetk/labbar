use smithay_client_toolkit::seat::pointer::BTN_LEFT;
use tiny_skia::PixmapMut;

use crate::backends::{BatteryState, BatteryStatus};
use crate::render::text::TextRenderer;
use crate::render::{fill_rounded_rect, stroke_rounded_rect};
use crate::settings::TaskbarView;
use crate::state::{AppState, ConfirmAction, Rect, UiAction};
use crate::theme::{ColorPalette, FontConfig, RgbaColor};
use crate::ui::widgets::{self, MAX_POPUP_HEIGHT, POPUP_PADDING, SLIDER_HEIGHT, TILE_RADIUS};
use crate::ui::{PopupOutcome, PopupView};

const POPUP_WIDTH: u32 = 320;
const INNER_WIDTH: f32 = POPUP_WIDTH as f32 - POPUP_PADDING * 2.0;

// Brightness slider section geometry.
const SLIDER_ROW_HEIGHT: f32 = 26.0;
const SLIDER_ROW_GAP: f32 = 8.0;
const SLIDER_ICON_WIDTH: f32 = 20.0;
const SLIDER_HANDLE_CLEARANCE: f32 = 12.0; // >= 10px clearance for 14px handle + halo
const SLIDER_READOUT_WIDTH: f32 = 38.0;
const SLIDER_HIT_PAD_X: f32 = 7.0;

// Section spacing.
const DIVIDER_PAD_TOP: f32 = 10.0;
const DIVIDER_HEIGHT: f32 = 1.0;
const DIVIDER_PAD_BOTTOM: f32 = 10.0;
const BATTERY_CARD_HEIGHT: f32 = 62.0;
const BATTERY_CARD_PAD_X: f32 = 12.0;
const SECTION_GAP: f32 = 10.0;

// Taskbar view switch: a label and two segments.
const TASKBAR_ROW_HEIGHT: f32 = 30.0;
const TASKBAR_LABEL_WIDTH: f32 = 76.0;
const TASKBAR_SEGMENT_INSET: f32 = 3.0;
const TASKBAR_VIEWS: [(TaskbarView, &str); 2] = [
    (TaskbarView::AllWorkspaces, "All desktops"),
    (TaskbarView::CurrentWorkspace, "This desktop"),
];

// Quick action grid (2 columns × 4 rows).
const GRID_COLS: usize = 2;
const GRID_ROWS: usize = 4;
const GRID_GAP: f32 = 8.0;
const TILE_HEIGHT: f32 = 44.0;
const TILE_PAD_LEFT: f32 = 10.0;
const TILE_PAD_RIGHT: f32 = 8.0;
const TILE_ICON_WIDTH: f32 = 16.0;
const TILE_ICON_GAP: f32 = 7.0;

const DRAG_EPSILON: f32 = 0.002;

// Font Awesome 6 Free (Solid) glyph codepoints.
const ICON_SUN: &str = "\u{f185}"; // fa-sun
const ICON_KEYBOARD: &str = "\u{f11c}"; // fa-keyboard
const ICON_BELL_SLASH: &str = "\u{f1f6}"; // fa-bell-slash
const ICON_CAMERA: &str = "\u{f030}"; // fa-camera
const ICON_DISPLAY: &str = "\u{f108}"; // fa-desktop
const ICON_LOCK: &str = "\u{f023}"; // fa-lock
const ICON_MOON: &str = "\u{f186}"; // fa-moon
const ICON_REBOOT: &str = "\u{f2f1}"; // fa-rotate-right
const ICON_POWER: &str = "\u{f011}"; // fa-power-off

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveSlider {
    DisplayBrightness,
    KbdBrightness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuickAction {
    Dnd,
    Screenshot,
    DisplayScale,
    Keybinds,
    Lock,
    Suspend,
    Reboot,
    PowerOff,
}

impl QuickAction {
    const ALL: [Self; GRID_COLS * GRID_ROWS] = [
        Self::Dnd,
        Self::Screenshot,
        Self::DisplayScale,
        Self::Keybinds,
        Self::Lock,
        Self::Suspend,
        Self::Reboot,
        Self::PowerOff,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitTarget {
    DisplaySlider,
    KbdSlider,
    TaskbarView(TaskbarView),
    Tile(QuickAction),
}

#[derive(Debug, Clone, Copy)]
struct SliderRowLayout {
    icon_rect: Rect,
    slider_rect: Rect,
    hit_rect: Rect,
    readout_rect: Rect,
}

#[derive(Debug, Clone, Copy)]
struct TaskbarRowLayout {
    label_rect: Rect,
    track_rect: Rect,
    segments: [(Rect, TaskbarView); TASKBAR_VIEWS.len()],
}

#[derive(Debug, Clone)]
struct ControlLayout {
    width: u32,
    height: u32,
    display_slider: Option<SliderRowLayout>,
    kbd_slider: Option<SliderRowLayout>,
    divider_y: Option<f32>,
    battery_card: Option<Rect>,
    taskbar_row: Option<TaskbarRowLayout>,
    tiles: [(Rect, QuickAction); GRID_COLS * GRID_ROWS],
}

impl ControlLayout {
    fn hit_test(&self, x: f32, y: f32) -> Option<HitTarget> {
        if let Some(row) = self.display_slider {
            if row.hit_rect.contains(x, y) {
                return Some(HitTarget::DisplaySlider);
            }
        }
        if let Some(row) = self.kbd_slider {
            if row.hit_rect.contains(x, y) {
                return Some(HitTarget::KbdSlider);
            }
        }
        if let Some(row) = self.taskbar_row {
            for (rect, view) in row.segments {
                if rect.contains(x, y) {
                    return Some(HitTarget::TaskbarView(view));
                }
            }
        }
        for (rect, action) in self.tiles {
            if rect.contains(x, y) {
                return Some(HitTarget::Tile(action));
            }
        }
        None
    }

    fn slider_rect(&self, slider: ActiveSlider) -> Option<Rect> {
        match slider {
            ActiveSlider::DisplayBrightness => self.display_slider.map(|r| r.slider_rect),
            ActiveSlider::KbdBrightness => self.kbd_slider.map(|r| r.slider_rect),
        }
    }
}

/// Formats battery time remaining/to-full as a compact human-readable ETA label.
///
/// Returns `None` when `mins` is `None` or for non-active statuses (`Full`, `NotCharging`, `Unknown`).
pub fn format_battery_eta(status: BatteryStatus, mins: Option<u32>) -> Option<String> {
    let m = mins?;
    match status {
        BatteryStatus::Discharging => Some(if m == 0 {
            "< 1m left".to_owned()
        } else if m >= 60 {
            format!("{}h {}m left", m / 60, m % 60)
        } else {
            format!("{m}m left")
        }),
        BatteryStatus::Charging => Some(if m == 0 {
            "< 1m to full".to_owned()
        } else if m >= 60 {
            format!("{}h {}m to full", m / 60, m % 60)
        } else {
            format!("{m}m to full")
        }),
        BatteryStatus::Full | BatteryStatus::NotCharging | BatteryStatus::Unknown => None,
    }
}

/// Native CPU-rendered Control Center popover with brightness sliders, battery card,
/// and 2×4 quick-action grid featuring two-step inline confirmation for Reboot/Power Off.
pub struct ControlCenterPopup {
    dragging: Option<ActiveSlider>,
    drag_value: f32,
    hovered: Option<HitTarget>,
}

impl ControlCenterPopup {
    pub fn new() -> Self {
        Self {
            dragging: None,
            drag_value: 0.0,
            hovered: None,
        }
    }

    fn compute_layout(state: &AppState) -> ControlLayout {
        let mut y = POPUP_PADDING;
        let x = POPUP_PADDING;

        let display_slider = state.display_brightness.as_ref().map(|_| {
            let row = build_slider_row(x, y);
            y += SLIDER_ROW_HEIGHT;
            row
        });

        let kbd_slider = state.kbd_brightness.as_ref().map(|_| {
            if display_slider.is_some() {
                y += SLIDER_ROW_GAP;
            }
            let row = build_slider_row(x, y);
            y += SLIDER_ROW_HEIGHT;
            row
        });

        let divider_y = if display_slider.is_some() || kbd_slider.is_some() {
            y += DIVIDER_PAD_TOP;
            let dy = y;
            y += DIVIDER_HEIGHT + DIVIDER_PAD_BOTTOM;
            Some(dy)
        } else {
            None
        };

        let battery_card = state.battery.as_ref().map(|_| {
            let rect = Rect::new(x, y, INNER_WIDTH, BATTERY_CARD_HEIGHT);
            y += BATTERY_CARD_HEIGHT + SECTION_GAP;
            rect
        });

        // Without workspaces, both views would show the same windows.
        let taskbar_row = (!state.workspaces.is_empty()).then(|| {
            let row = build_taskbar_row(x, y);
            y += TASKBAR_ROW_HEIGHT + SECTION_GAP;
            row
        });

        let tile_w =
            (INNER_WIDTH - GRID_GAP * (GRID_COLS.saturating_sub(1) as f32)) / (GRID_COLS as f32);
        let tiles = std::array::from_fn(|idx| {
            let row = idx / GRID_COLS;
            let col = idx % GRID_COLS;
            let tx = x + (col as f32) * (tile_w + GRID_GAP);
            let ty = y + (row as f32) * (TILE_HEIGHT + GRID_GAP);
            (
                Rect::new(tx, ty, tile_w, TILE_HEIGHT),
                QuickAction::ALL[idx],
            )
        });

        let grid_height =
            (GRID_ROWS as f32) * TILE_HEIGHT + (GRID_ROWS.saturating_sub(1) as f32) * GRID_GAP;
        y += grid_height + POPUP_PADDING;

        let height = (y.ceil() as u32).clamp(1, MAX_POPUP_HEIGHT);

        ControlLayout {
            width: POPUP_WIDTH,
            height,
            display_slider,
            kbd_slider,
            divider_y,
            battery_card,
            taskbar_row,
            tiles,
        }
    }

    fn effective_slider_value(&self, slider: ActiveSlider, state: &AppState) -> f32 {
        if self.dragging == Some(slider) {
            return self.drag_value;
        }
        match slider {
            ActiveSlider::DisplayBrightness => state
                .display_brightness
                .as_ref()
                .map_or(0.0, |b| b.percent()),
            ActiveSlider::KbdBrightness => {
                state.kbd_brightness.as_ref().map_or(0.0, |b| b.percent())
            }
        }
    }
}

impl Default for ControlCenterPopup {
    fn default() -> Self {
        Self::new()
    }
}

impl PopupView for ControlCenterPopup {
    fn desired_size(&self, state: &AppState) -> (u32, u32) {
        let layout = Self::compute_layout(state);
        (layout.width, layout.height)
    }

    fn render(
        &mut self,
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        state: &AppState,
        scale: f32,
    ) {
        let scale = if scale.is_finite() {
            scale.max(0.5)
        } else {
            1.0
        };
        let layout = Self::compute_layout(state);
        let theme = &state.theme;
        let colors = &theme.colors;
        let font = &theme.font;

        widgets::draw_popover_frame(pixmap, layout.width, layout.height, theme, scale);

        if let Some(row) = layout.display_slider {
            let value = self.effective_slider_value(ActiveSlider::DisplayBrightness, state);
            let active = self.dragging == Some(ActiveSlider::DisplayBrightness)
                || self.hovered == Some(HitTarget::DisplaySlider);
            draw_slider_row(pixmap, text, row, ICON_SUN, value, active, theme, scale);
        }

        if let Some(row) = layout.kbd_slider {
            let value = self.effective_slider_value(ActiveSlider::KbdBrightness, state);
            let active = self.dragging == Some(ActiveSlider::KbdBrightness)
                || self.hovered == Some(HitTarget::KbdSlider);
            draw_slider_row(
                pixmap,
                text,
                row,
                ICON_KEYBOARD,
                value,
                active,
                theme,
                scale,
            );
        }

        if let Some(dy) = layout.divider_y {
            widgets::draw_divider(pixmap, POPUP_PADDING, dy, INNER_WIDTH, theme, scale);
        }

        if let (Some(card_rect), Some(battery)) = (layout.battery_card, state.battery.as_ref()) {
            draw_battery_card(pixmap, text, card_rect, battery, colors, font, scale);
        }

        if let Some(row) = layout.taskbar_row {
            let hovered = match self.hovered {
                Some(HitTarget::TaskbarView(view)) => Some(view),
                _ => None,
            };
            draw_taskbar_row(
                pixmap,
                text,
                row,
                state.settings.taskbar_view,
                hovered,
                theme,
                scale,
            );
        }

        for (tile_rect, action) in layout.tiles {
            let hovered = self.hovered == Some(HitTarget::Tile(action));
            draw_quick_tile(
                pixmap,
                text,
                tile_rect,
                action,
                hovered,
                state.dnd_active,
                state.armed_confirm,
                theme,
                scale,
            );
        }
    }

    fn on_pointer_move(&mut self, x: f32, y: f32, state: &AppState) -> PopupOutcome {
        let layout = Self::compute_layout(state);
        if let Some(active) = self.dragging {
            let Some(rect) = layout.slider_rect(active) else {
                self.dragging = None;
                self.hovered = layout.hit_test(x, y);
                return PopupOutcome {
                    dirty: true,
                    actions: Vec::new(),
                };
            };

            let next = widgets::slider_value_at_x(rect, x);
            if slider_changed_meaningfully(self.drag_value, next) {
                self.drag_value = next;
                let action = brightness_action(active, next, false);
                return PopupOutcome {
                    dirty: true,
                    actions: vec![action],
                };
            }
            return PopupOutcome::default();
        }

        let next_hover = layout.hit_test(x, y);
        if next_hover != self.hovered {
            self.hovered = next_hover;
            PopupOutcome {
                dirty: true,
                actions: Vec::new(),
            }
        } else {
            PopupOutcome::default()
        }
    }

    fn on_pointer_down(&mut self, x: f32, y: f32, button: u32, state: &AppState) -> PopupOutcome {
        if button != BTN_LEFT {
            return PopupOutcome::default();
        }

        let layout = Self::compute_layout(state);
        let Some(target) = layout.hit_test(x, y) else {
            return PopupOutcome::default();
        };

        let mut actions = Vec::new();
        let mut dirty = false;

        match target {
            HitTarget::DisplaySlider => {
                if let Some(row) = layout.display_slider {
                    if state.armed_confirm.is_some() {
                        actions.push(UiAction::DisarmConfirm);
                    }
                    let percent = widgets::slider_value_at_x(row.slider_rect, x);
                    self.dragging = Some(ActiveSlider::DisplayBrightness);
                    self.drag_value = percent;
                    self.hovered = Some(HitTarget::DisplaySlider);
                    dirty = true;
                    actions.push(UiAction::SetDisplayBrightness {
                        percent,
                        final_write: false,
                    });
                }
            }
            HitTarget::KbdSlider => {
                if let Some(row) = layout.kbd_slider {
                    if state.armed_confirm.is_some() {
                        actions.push(UiAction::DisarmConfirm);
                    }
                    let percent = widgets::slider_value_at_x(row.slider_rect, x);
                    self.dragging = Some(ActiveSlider::KbdBrightness);
                    self.drag_value = percent;
                    self.hovered = Some(HitTarget::KbdSlider);
                    dirty = true;
                    actions.push(UiAction::SetKbdBrightness {
                        percent,
                        final_write: false,
                    });
                }
            }
            HitTarget::TaskbarView(view) => {
                if state.armed_confirm.is_some() {
                    actions.push(UiAction::DisarmConfirm);
                }
                actions.push(UiAction::SetTaskbarView(view));
            }
            HitTarget::Tile(QuickAction::Reboot) => {
                if state.armed_confirm == Some(ConfirmAction::Reboot) {
                    actions.push(UiAction::PowerReboot);
                } else {
                    actions.push(UiAction::ArmConfirm(ConfirmAction::Reboot));
                }
            }
            HitTarget::Tile(QuickAction::PowerOff) => {
                if state.armed_confirm == Some(ConfirmAction::PowerOff) {
                    actions.push(UiAction::PowerOff);
                } else {
                    actions.push(UiAction::ArmConfirm(ConfirmAction::PowerOff));
                }
            }
            HitTarget::Tile(action) => {
                if state.armed_confirm.is_some() {
                    actions.push(UiAction::DisarmConfirm);
                }
                actions.push(non_confirm_tile_action(action, state));
            }
        }

        PopupOutcome { dirty, actions }
    }

    fn on_pointer_up(&mut self, x: f32, y: f32, button: u32, state: &AppState) -> PopupOutcome {
        if button != BTN_LEFT {
            return PopupOutcome::default();
        }
        let Some(active) = self.dragging.take() else {
            return PopupOutcome::default();
        };

        let layout = Self::compute_layout(state);
        self.hovered = layout.hit_test(x, y);

        let mut actions = Vec::new();
        if let Some(rect) = layout.slider_rect(active) {
            let percent = if x.is_finite() {
                widgets::slider_value_at_x(rect, x)
            } else {
                self.drag_value
            };
            self.drag_value = percent;
            actions.push(brightness_action(active, percent, true));
        }

        PopupOutcome {
            dirty: true,
            actions,
        }
    }

    fn is_dragging(&self) -> bool {
        self.dragging.is_some()
    }

    fn on_pointer_leave(&mut self) -> PopupOutcome {
        if self.hovered.take().is_some() {
            PopupOutcome {
                dirty: true,
                actions: Vec::new(),
            }
        } else {
            PopupOutcome::default()
        }
    }

    fn on_open(&mut self, _state: &AppState) -> Vec<UiAction> {
        self.dragging = None;
        self.hovered = None;
        vec![UiAction::RefreshExternalState]
    }

    fn on_close(&mut self) -> Vec<UiAction> {
        self.dragging = None;
        self.hovered = None;
        vec![UiAction::DisarmConfirm]
    }
}

fn build_slider_row(x: f32, y: f32) -> SliderRowLayout {
    let icon_rect = Rect::new(x, y, SLIDER_ICON_WIDTH, SLIDER_ROW_HEIGHT);
    let slider_x = x + SLIDER_ICON_WIDTH + SLIDER_HANDLE_CLEARANCE;
    let slider_w =
        INNER_WIDTH - SLIDER_ICON_WIDTH - SLIDER_HANDLE_CLEARANCE * 2.0 - SLIDER_READOUT_WIDTH;
    let slider_y = y + (SLIDER_ROW_HEIGHT - SLIDER_HEIGHT) * 0.5;
    let slider_rect = Rect::new(slider_x, slider_y, slider_w, SLIDER_HEIGHT);
    let hit_rect = Rect::new(
        slider_x - SLIDER_HIT_PAD_X,
        y,
        slider_w + SLIDER_HIT_PAD_X * 2.0,
        SLIDER_ROW_HEIGHT,
    );
    let readout_x = slider_x + slider_w + SLIDER_HANDLE_CLEARANCE;
    let readout_rect = Rect::new(readout_x, y, SLIDER_READOUT_WIDTH, SLIDER_ROW_HEIGHT);

    SliderRowLayout {
        icon_rect,
        slider_rect,
        hit_rect,
        readout_rect,
    }
}

fn build_taskbar_row(x: f32, y: f32) -> TaskbarRowLayout {
    let track_rect = Rect::new(
        x + TASKBAR_LABEL_WIDTH,
        y,
        INNER_WIDTH - TASKBAR_LABEL_WIDTH,
        TASKBAR_ROW_HEIGHT,
    );
    let segment_w = track_rect.width / (TASKBAR_VIEWS.len() as f32);
    TaskbarRowLayout {
        label_rect: Rect::new(x, y, TASKBAR_LABEL_WIDTH, TASKBAR_ROW_HEIGHT),
        track_rect,
        segments: std::array::from_fn(|idx| {
            let segment_x = track_rect.x + (idx as f32) * segment_w;
            (
                Rect::new(segment_x, y, segment_w, TASKBAR_ROW_HEIGHT),
                TASKBAR_VIEWS[idx].0,
            )
        }),
    }
}

fn slider_changed_meaningfully(prev: f32, next: f32) -> bool {
    (next - prev).abs() >= DRAG_EPSILON || ((next == 0.0 || next == 1.0) && next != prev)
}

fn brightness_action(slider: ActiveSlider, percent: f32, final_write: bool) -> UiAction {
    match slider {
        ActiveSlider::DisplayBrightness => UiAction::SetDisplayBrightness {
            percent,
            final_write,
        },
        ActiveSlider::KbdBrightness => UiAction::SetKbdBrightness {
            percent,
            final_write,
        },
    }
}

fn non_confirm_tile_action(action: QuickAction, state: &AppState) -> UiAction {
    match action {
        QuickAction::Dnd => UiAction::ToggleDnd,
        QuickAction::Screenshot => UiAction::SpawnScript {
            path: state.theme.scripts.screenshot.clone(),
            args: Vec::new(),
            dismiss_popup: true,
        },
        QuickAction::DisplayScale => UiAction::SpawnScript {
            path: state.theme.scripts.scale.clone(),
            args: Vec::new(),
            dismiss_popup: true,
        },
        QuickAction::Keybinds => UiAction::SpawnScript {
            path: state.theme.scripts.keybinds.clone(),
            args: Vec::new(),
            dismiss_popup: true,
        },
        QuickAction::Lock => UiAction::SpawnScript {
            path: state.theme.scripts.lock.clone(),
            args: Vec::new(),
            dismiss_popup: true,
        },
        QuickAction::Suspend => UiAction::PowerSuspend,
        QuickAction::Reboot | QuickAction::PowerOff => {
            unreachable!("confirm actions are handled separately")
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_slider_row(
    pixmap: &mut PixmapMut<'_>,
    text: &mut TextRenderer,
    row: SliderRowLayout,
    icon: &str,
    value: f32,
    active: bool,
    theme: &crate::theme::Theme,
    scale: f32,
) {
    let colors = &theme.colors;
    let font = &theme.font;
    let icon_color = if active {
        colors.accent_color()
    } else {
        colors.fg_color()
    };

    text.draw_text_centered(
        pixmap,
        icon,
        row.icon_rect,
        &font.icon_family,
        font.size + 1.0,
        true,
        icon_color,
        scale,
    );

    widgets::draw_slider(pixmap, row.slider_rect, value, active, theme, scale);

    let clamped = if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let readout = format!("{}%", (clamped * 100.0).round() as u32);
    let readout_size = (font.size - 1.0).max(10.0);
    let (tw, th) = text.measure_line(&readout, &font.family, readout_size, false, scale);
    let tx = row.readout_rect.x + (row.readout_rect.width - tw).max(0.0);
    let ty = row.readout_rect.y + (row.readout_rect.height - th) * 0.5;
    text.draw_text(
        pixmap,
        &readout,
        tx,
        ty,
        Some(row.readout_rect.width),
        &font.family,
        readout_size,
        false,
        colors.muted_color(),
        scale,
    );
}

fn draw_taskbar_row(
    pixmap: &mut PixmapMut<'_>,
    text: &mut TextRenderer,
    row: TaskbarRowLayout,
    selected: TaskbarView,
    hovered: Option<TaskbarView>,
    theme: &crate::theme::Theme,
    scale: f32,
) {
    let colors = &theme.colors;
    let font = &theme.font;
    let font_size = (font.size - 1.5).max(10.0);

    let (_, label_h) = text.measure_line("Show apps", &font.family, font_size, false, scale);
    text.draw_text(
        pixmap,
        "Show apps",
        row.label_rect.x + 2.0,
        row.label_rect.y + (row.label_rect.height - label_h) * 0.5,
        Some(row.label_rect.width),
        &font.family,
        font_size,
        false,
        colors.fg_color(),
        scale,
    );

    fill_rounded_rect(
        pixmap,
        row.track_rect,
        TILE_RADIUS,
        colors.hover_color(),
        scale,
    );
    for ((rect, view), (_, label)) in row.segments.into_iter().zip(TASKBAR_VIEWS) {
        let is_selected = view == selected;
        if is_selected {
            let pill = Rect::new(
                rect.x + TASKBAR_SEGMENT_INSET,
                rect.y + TASKBAR_SEGMENT_INSET,
                rect.width - TASKBAR_SEGMENT_INSET * 2.0,
                rect.height - TASKBAR_SEGMENT_INSET * 2.0,
            );
            let radius = TILE_RADIUS - TASKBAR_SEGMENT_INSET;
            fill_rounded_rect(pixmap, pill, radius, colors.accent_color(), scale);
        }
        let color = if is_selected {
            colors.bg_color()
        } else if hovered == Some(view) {
            colors.fg_color()
        } else {
            colors.muted_color()
        };
        text.draw_text_centered(
            pixmap,
            label,
            rect,
            &font.family,
            font_size,
            is_selected,
            color,
            scale,
        );
    }
}

fn draw_battery_card(
    pixmap: &mut PixmapMut<'_>,
    text: &mut TextRenderer,
    rect: Rect,
    battery: &BatteryState,
    colors: &ColorPalette,
    font: &FontConfig,
    scale: f32,
) {
    let card_bg = blend_rgb(colors.bg_color(), colors.hover_color(), 0.65);
    fill_rounded_rect(pixmap, rect, TILE_RADIUS, card_bg, scale);
    stroke_rounded_rect(pixmap, rect, TILE_RADIUS, 1.0, colors.border_color(), scale);

    let pct = battery.percent.min(100);
    let pct_text = format!("{pct}%");
    let pct_size = font.size + 7.0;
    let (pct_w, pct_h) = text.measure_line(&pct_text, &font.family, pct_size, true, scale);

    let (status_label, status_color) = battery_status_badge(battery.status, pct, colors);
    let badge_size = (font.size - 2.0).max(9.5);
    let (badge_tw, badge_th) =
        text.measure_line(status_label, &font.family, badge_size, true, scale);
    let badge_pad_x = 7.0;
    let badge_h = (badge_th + 4.0).max(18.0);
    let badge_w = badge_tw + badge_pad_x * 2.0;

    let eta = format_battery_eta(battery.status, battery.time_remaining_mins);
    let top_center_y = if eta.is_some() {
        rect.y + 22.0
    } else {
        rect.y + rect.height * 0.5
    };

    let inner_left = rect.x + BATTERY_CARD_PAD_X;
    let inner_right = rect.x + rect.width - BATTERY_CARD_PAD_X;

    text.draw_text(
        pixmap,
        &pct_text,
        inner_left,
        top_center_y - pct_h * 0.5,
        None,
        &font.family,
        pct_size,
        true,
        colors.fg_color(),
        scale,
    );

    let badge_x = inner_left + pct_w + 8.0;
    let badge_y = top_center_y - badge_h * 0.5;
    let badge_rect = Rect::new(badge_x, badge_y, badge_w, badge_h);
    fill_rounded_rect(
        pixmap,
        badge_rect,
        badge_h * 0.5,
        status_color.with_alpha(0.16),
        scale,
    );
    text.draw_text_centered(
        pixmap,
        status_label,
        badge_rect,
        &font.family,
        badge_size,
        true,
        status_color,
        scale,
    );

    if let Some(w) = battery.watts.filter(|w| w.is_finite()) {
        let watts_text = format!("{w:.1} W");
        let watts_size = (font.size - 1.5).max(10.0);
        let (ww, wh) = text.measure_line(&watts_text, &font.family, watts_size, false, scale);
        let wx = (inner_right - ww).max(badge_x + badge_w + 6.0);
        let max_w = (inner_right - wx).max(0.0);
        if max_w > 0.0 {
            text.draw_text(
                pixmap,
                &watts_text,
                wx,
                top_center_y - wh * 0.5,
                Some(max_w),
                &font.family,
                watts_size,
                false,
                colors.muted_color(),
                scale,
            );
        }
    }

    if let Some(eta_text) = eta {
        let eta_size = (font.size - 1.5).max(10.0);
        let (_, eta_h) = text.measure_line(&eta_text, &font.family, eta_size, false, scale);
        let eta_y = rect.y + rect.height - 9.0 - eta_h;
        text.draw_text(
            pixmap,
            &eta_text,
            inner_left,
            eta_y,
            Some(inner_right - inner_left),
            &font.family,
            eta_size,
            false,
            colors.muted_color(),
            scale,
        );
    }
}

fn battery_status_badge(
    status: BatteryStatus,
    pct: u8,
    colors: &ColorPalette,
) -> (&'static str, RgbaColor) {
    match status {
        BatteryStatus::Charging => ("Charging", colors.green_color()),
        BatteryStatus::Full => ("Full", colors.green_color()),
        BatteryStatus::Discharging => {
            let color = if pct <= 10 {
                colors.red_color()
            } else if pct <= 20 {
                colors.amber_color()
            } else {
                colors.fg_color()
            };
            ("Discharging", color)
        }
        BatteryStatus::NotCharging => ("Not charging", colors.muted_color()),
        BatteryStatus::Unknown => ("Unknown", colors.muted_color()),
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_quick_tile(
    pixmap: &mut PixmapMut<'_>,
    text: &mut TextRenderer,
    rect: Rect,
    action: QuickAction,
    hovered: bool,
    dnd_active: bool,
    armed_confirm: Option<ConfirmAction>,
    theme: &crate::theme::Theme,
    scale: f32,
) {
    let colors = &theme.colors;
    let font = &theme.font;

    let (icon, label, bg_override, icon_color, label_color, bold) = match action {
        QuickAction::Dnd => {
            if dnd_active {
                (
                    ICON_BELL_SLASH,
                    "Do Not Disturb",
                    Some(colors.amber_color()),
                    colors.bg_color(),
                    colors.bg_color(),
                    true,
                )
            } else {
                (
                    ICON_BELL_SLASH,
                    "Do Not Disturb",
                    None,
                    colors.fg_color(),
                    colors.fg_color(),
                    false,
                )
            }
        }
        QuickAction::Screenshot => (
            ICON_CAMERA,
            "Screenshot",
            None,
            colors.fg_color(),
            colors.fg_color(),
            false,
        ),
        QuickAction::DisplayScale => (
            ICON_DISPLAY,
            "Display Scale",
            None,
            colors.fg_color(),
            colors.fg_color(),
            false,
        ),
        QuickAction::Keybinds => (
            ICON_KEYBOARD,
            "Keybinds",
            None,
            colors.fg_color(),
            colors.fg_color(),
            false,
        ),
        QuickAction::Lock => (
            ICON_LOCK,
            "Lock",
            None,
            colors.fg_color(),
            colors.fg_color(),
            false,
        ),
        QuickAction::Suspend => (
            ICON_MOON,
            "Suspend",
            None,
            colors.fg_color(),
            colors.fg_color(),
            false,
        ),
        QuickAction::Reboot => {
            if armed_confirm == Some(ConfirmAction::Reboot) {
                (
                    ICON_REBOOT,
                    "Confirm?",
                    Some(colors.red_color()),
                    colors.bg_color(),
                    colors.bg_color(),
                    true,
                )
            } else {
                (
                    ICON_REBOOT,
                    "Reboot",
                    None,
                    colors.red_color(),
                    colors.red_color(),
                    false,
                )
            }
        }
        QuickAction::PowerOff => {
            if armed_confirm == Some(ConfirmAction::PowerOff) {
                (
                    ICON_POWER,
                    "Confirm?",
                    Some(colors.red_color()),
                    colors.bg_color(),
                    colors.bg_color(),
                    true,
                )
            } else {
                (
                    ICON_POWER,
                    "Power Off",
                    None,
                    colors.red_color(),
                    colors.red_color(),
                    false,
                )
            }
        }
    };

    widgets::draw_action_tile(pixmap, rect, bg_override, hovered, theme, scale);

    let icon_rect = Rect::new(rect.x + TILE_PAD_LEFT, rect.y, TILE_ICON_WIDTH, rect.height);
    text.draw_text_centered(
        pixmap,
        icon,
        icon_rect,
        &font.icon_family,
        font.size,
        true,
        icon_color,
        scale,
    );

    let label_size = (font.size - 1.5).max(10.0);
    let label_x = icon_rect.x + icon_rect.width + TILE_ICON_GAP;
    let label_max_w = (rect.x + rect.width - TILE_PAD_RIGHT - label_x).max(0.0);
    let (_, lh) = text.measure_line(label, &font.family, label_size, bold, scale);
    let label_y = rect.y + (rect.height - lh) * 0.5;
    text.draw_text(
        pixmap,
        label,
        label_x,
        label_y,
        Some(label_max_w),
        &font.family,
        label_size,
        bold,
        label_color,
        scale,
    );
}

#[inline]
fn blend_rgb(base: RgbaColor, overlay: RgbaColor, t: f32) -> RgbaColor {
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
    use chrono::Local;
    use smithay_client_toolkit::seat::pointer::BTN_RIGHT;
    use tiny_skia::{Color, Pixmap};

    use super::*;
    use crate::backends::BrightnessState;
    use crate::state::WorkspaceInfo;
    use crate::theme::Theme;

    fn sample_state() -> AppState {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.display_brightness = Some(BrightnessState {
            subsystem: "backlight".into(),
            device: "apple-panel-bl".into(),
            current: 50,
            max: 100,
        });
        state.kbd_brightness = Some(BrightnessState {
            subsystem: "leds".into(),
            device: "kbd_backlight".into(),
            current: 25,
            max: 100,
        });
        state.battery = Some(BatteryState {
            percent: 84,
            status: BatteryStatus::Discharging,
            watts: Some(6.4),
            time_remaining_mins: Some(522),
        });
        state.workspaces = vec![WorkspaceInfo {
            id: 1,
            name: "1".into(),
            active: true,
            urgent: false,
            hidden: false,
            coordinates: Vec::new(),
        }];
        state
    }

    fn center_of(rect: Rect) -> (f32, f32) {
        (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
    }

    fn tile_center(state: &AppState, target: QuickAction) -> (f32, f32) {
        let layout = ControlCenterPopup::compute_layout(state);
        let (rect, _) = layout
            .tiles
            .into_iter()
            .find(|(_, a)| *a == target)
            .expect("tile missing");
        center_of(rect)
    }

    fn rects_overlap(a: Rect, b: Rect) -> bool {
        a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
    }

    #[test]
    fn on_open_emits_refresh_and_on_close_clears_drag_and_disarms() {
        let state = sample_state();
        let mut popup = ControlCenterPopup::new();
        assert_eq!(popup.on_open(&state), vec![UiAction::RefreshExternalState]);

        // Start a drag, then close.
        let layout = ControlCenterPopup::compute_layout(&state);
        let slider = layout.display_slider.unwrap().slider_rect;
        let (sx, sy) = center_of(slider);
        let down = popup.on_pointer_down(sx, sy, BTN_LEFT, &state);
        assert!(down.dirty);
        assert!(popup.dragging.is_some());

        assert_eq!(popup.on_close(), vec![UiAction::DisarmConfirm]);
        assert!(popup.dragging.is_none());
        assert!(popup.hovered.is_none());
    }

    #[test]
    fn two_step_confirm_state_machine_and_auto_disarm() {
        let mut state = sample_state();
        let mut popup = ControlCenterPopup::new();

        let (rx, ry) = tile_center(&state, QuickAction::Reboot);
        let (px, py) = tile_center(&state, QuickAction::PowerOff);
        let (sx, sy) = tile_center(&state, QuickAction::Suspend);
        let (dx, dy) = tile_center(&state, QuickAction::Dnd);

        // 1. 1st click on Reboot emits ArmConfirm(Reboot), never PowerReboot.
        let res = popup.on_pointer_down(rx, ry, BTN_LEFT, &state);
        assert_eq!(
            res.actions,
            vec![UiAction::ArmConfirm(ConfirmAction::Reboot)]
        );

        // 2. 2nd click on Reboot while armed emits PowerReboot.
        state.armed_confirm = Some(ConfirmAction::Reboot);
        let res = popup.on_pointer_down(rx, ry, BTN_LEFT, &state);
        assert_eq!(res.actions, vec![UiAction::PowerReboot]);

        // 3. Clicking Power Off while Reboot is armed arms PowerOff instead of rebooting.
        state.armed_confirm = Some(ConfirmAction::Reboot);
        let res = popup.on_pointer_down(px, py, BTN_LEFT, &state);
        assert_eq!(
            res.actions,
            vec![UiAction::ArmConfirm(ConfirmAction::PowerOff)]
        );

        // 4. 2nd click on Power Off while PowerOff is armed emits PowerOff.
        state.armed_confirm = Some(ConfirmAction::PowerOff);
        let res = popup.on_pointer_down(px, py, BTN_LEFT, &state);
        assert_eq!(res.actions, vec![UiAction::PowerOff]);

        // 5. Clicking Suspend executes PowerSuspend immediately on 1st click (disarming if armed).
        state.armed_confirm = None;
        let res = popup.on_pointer_down(sx, sy, BTN_LEFT, &state);
        assert_eq!(res.actions, vec![UiAction::PowerSuspend]);

        state.armed_confirm = Some(ConfirmAction::Reboot);
        let res = popup.on_pointer_down(sx, sy, BTN_LEFT, &state);
        assert_eq!(
            res.actions,
            vec![UiAction::DisarmConfirm, UiAction::PowerSuspend]
        );

        // 6. Clicking non-confirm tiles while armed emits DisarmConfirm alongside their action.
        let res = popup.on_pointer_down(dx, dy, BTN_LEFT, &state);
        assert_eq!(
            res.actions,
            vec![UiAction::DisarmConfirm, UiAction::ToggleDnd]
        );

        for (tile, expected_path) in [
            (
                QuickAction::Screenshot,
                state.theme.scripts.screenshot.clone(),
            ),
            (QuickAction::DisplayScale, state.theme.scripts.scale.clone()),
            (QuickAction::Keybinds, state.theme.scripts.keybinds.clone()),
            (QuickAction::Lock, state.theme.scripts.lock.clone()),
        ] {
            let (tx, ty) = tile_center(&state, tile);
            let res = popup.on_pointer_down(tx, ty, BTN_LEFT, &state);
            assert_eq!(
                res.actions,
                vec![
                    UiAction::DisarmConfirm,
                    UiAction::SpawnScript {
                        path: expected_path,
                        args: Vec::new(),
                        dismiss_popup: true,
                    },
                ]
            );
        }

        // 7. Clicking a brightness slider while armed also emits DisarmConfirm.
        let layout = ControlCenterPopup::compute_layout(&state);
        let slider = layout.display_slider.unwrap().slider_rect;
        let res = popup.on_pointer_down(
            slider.x + slider.width * 0.5,
            slider.y + 10.0,
            BTN_LEFT,
            &state,
        );
        assert_eq!(res.actions[0], UiAction::DisarmConfirm);
        assert!(matches!(
            res.actions[1],
            UiAction::SetDisplayBrightness {
                final_write: false,
                ..
            }
        ));
    }

    #[test]
    fn format_battery_eta_covers_all_statuses_and_boundaries() {
        assert_eq!(
            format_battery_eta(BatteryStatus::Discharging, Some(522)),
            Some("8h 42m left".to_owned())
        );
        assert_eq!(
            format_battery_eta(BatteryStatus::Discharging, Some(45)),
            Some("45m left".to_owned())
        );
        assert_eq!(
            format_battery_eta(BatteryStatus::Discharging, Some(0)),
            Some("< 1m left".to_owned())
        );
        assert_eq!(
            format_battery_eta(BatteryStatus::Charging, Some(75)),
            Some("1h 15m to full".to_owned())
        );
        assert_eq!(
            format_battery_eta(BatteryStatus::Charging, Some(25)),
            Some("25m to full".to_owned())
        );
        assert_eq!(
            format_battery_eta(BatteryStatus::Charging, Some(0)),
            Some("< 1m to full".to_owned())
        );

        assert_eq!(format_battery_eta(BatteryStatus::Full, Some(30)), None);
        assert_eq!(
            format_battery_eta(BatteryStatus::NotCharging, Some(30)),
            None
        );
        assert_eq!(format_battery_eta(BatteryStatus::Unknown, Some(30)), None);
        assert_eq!(format_battery_eta(BatteryStatus::Discharging, None), None);
        assert_eq!(format_battery_eta(BatteryStatus::Charging, None), None);
    }

    #[test]
    fn layout_collapses_optional_sections_without_overlap() {
        let popup = ControlCenterPopup::new();
        let full_state = sample_state();
        let (full_w, full_h) = popup.desired_size(&full_state);
        assert_eq!(full_w, 320);
        assert!(full_h <= MAX_POPUP_HEIGHT);

        let mut no_kbd = full_state.clone();
        no_kbd.kbd_brightness = None;
        let (_, no_kbd_h) = popup.desired_size(&no_kbd);
        assert!(no_kbd_h < full_h, "missing kbd slider should shrink height");

        let mut no_battery = full_state.clone();
        no_battery.battery = None;
        let (_, no_bat_h) = popup.desired_size(&no_battery);
        assert!(
            no_bat_h < full_h,
            "missing battery card should shrink height"
        );

        let mut minimal = full_state.clone();
        minimal.display_brightness = None;
        minimal.kbd_brightness = None;
        minimal.battery = None;
        let (min_w, min_h) = popup.desired_size(&minimal);
        assert_eq!(min_w, 320);
        assert!(min_h < no_kbd_h && min_h < no_bat_h);

        // Verify zero overlaps and >= 10px horizontal clearance around sliders.
        let layout = ControlCenterPopup::compute_layout(&full_state);
        let bounds = Rect::new(0.0, 0.0, layout.width as f32, layout.height as f32);
        let mut major_rects = Vec::new();

        for row in [layout.display_slider.unwrap(), layout.kbd_slider.unwrap()] {
            let left_gap = row.slider_rect.x - (row.icon_rect.x + row.icon_rect.width);
            let right_gap = row.readout_rect.x - (row.slider_rect.x + row.slider_rect.width);
            assert!(left_gap >= 10.0, "slider left clearance {left_gap} < 10px");
            assert!(
                right_gap >= 10.0,
                "slider right clearance {right_gap} < 10px"
            );
            assert!(!rects_overlap(row.icon_rect, row.slider_rect));
            assert!(!rects_overlap(row.slider_rect, row.readout_rect));
            assert!(!rects_overlap(row.icon_rect, row.readout_rect));
            assert!(!rects_overlap(row.icon_rect, row.hit_rect));
            assert!(!rects_overlap(row.hit_rect, row.readout_rect));
            major_rects.push(row.icon_rect);
            major_rects.push(row.slider_rect);
            major_rects.push(row.readout_rect);
        }

        major_rects.push(layout.battery_card.unwrap());
        let taskbar_row = layout.taskbar_row.unwrap();
        major_rects.push(taskbar_row.label_rect);
        major_rects.extend(taskbar_row.segments.map(|(rect, _)| rect));
        for (rect, _) in layout.tiles {
            major_rects.push(rect);
        }

        for (i, a) in major_rects.iter().enumerate() {
            assert!(
                a.x >= bounds.x
                    && a.y >= bounds.y
                    && a.x + a.width <= bounds.x + bounds.width
                    && a.y + a.height <= bounds.y + bounds.height,
                "rect {a:?} escapes popup bounds {bounds:?}"
            );
            for b in &major_rects[i + 1..] {
                assert!(
                    !rects_overlap(*a, *b),
                    "overlapping layout rects: {a:?} and {b:?}"
                );
            }
        }
    }

    #[test]
    fn taskbar_switch_picks_a_view_and_needs_workspaces() {
        let mut state = sample_state();
        let mut popup = ControlCenterPopup::new();
        let row = ControlCenterPopup::compute_layout(&state)
            .taskbar_row
            .unwrap();
        for (rect, view) in row.segments {
            let (x, y) = center_of(rect);
            let press = popup.on_pointer_down(x, y, BTN_LEFT, &state);
            assert_eq!(press.actions, vec![UiAction::SetTaskbarView(view)]);
        }
        assert_ne!(row.segments[0].1, row.segments[1].1);

        let (_, full_h) = popup.desired_size(&state);
        state.workspaces.clear();
        assert!(
            ControlCenterPopup::compute_layout(&state)
                .taskbar_row
                .is_none()
        );
        assert!(popup.desired_size(&state).1 < full_h);
    }

    #[test]
    fn brightness_slider_drag_emits_interim_then_final_writes() {
        let state = sample_state();
        let layout = ControlCenterPopup::compute_layout(&state);
        let mut popup = ControlCenterPopup::new();

        for (row, is_display) in [
            (layout.display_slider.unwrap(), true),
            (layout.kbd_slider.unwrap(), false),
        ] {
            let sr = row.slider_rect;
            let mid_y = sr.y + sr.height * 0.5;
            let x_25 = sr.x + sr.width * 0.25;
            let x_75 = sr.x + sr.width * 0.75;

            // Non-left clicks are ignored.
            let ignored = popup.on_pointer_down(x_25, mid_y, BTN_RIGHT, &state);
            assert!(!ignored.dirty);
            assert!(ignored.actions.is_empty());

            // Press emits final_write: false.
            let press = popup.on_pointer_down(x_25, mid_y, BTN_LEFT, &state);
            assert!(press.dirty);
            assert_eq!(press.actions.len(), 1);
            match press.actions[0] {
                UiAction::SetDisplayBrightness {
                    percent,
                    final_write,
                } if is_display => {
                    assert!(!final_write);
                    assert!((percent - 0.25).abs() < 1e-4);
                }
                UiAction::SetKbdBrightness {
                    percent,
                    final_write,
                } if !is_display => {
                    assert!(!final_write);
                    assert!((percent - 0.25).abs() < 1e-4);
                }
                ref other => panic!("unexpected press action: {other:?}"),
            }

            // Identical move produces no action and stays clean.
            let noop = popup.on_pointer_move(x_25, mid_y, &state);
            assert!(!noop.dirty);
            assert!(noop.actions.is_empty());

            // Drag move emits final_write: false.
            let drag = popup.on_pointer_move(x_75, mid_y, &state);
            assert!(drag.dirty);
            assert_eq!(drag.actions.len(), 1);
            match drag.actions[0] {
                UiAction::SetDisplayBrightness {
                    percent,
                    final_write,
                } if is_display => {
                    assert!(!final_write);
                    assert!((percent - 0.75).abs() < 1e-4);
                }
                UiAction::SetKbdBrightness {
                    percent,
                    final_write,
                } if !is_display => {
                    assert!(!final_write);
                    assert!((percent - 0.75).abs() < 1e-4);
                }
                ref other => panic!("unexpected drag action: {other:?}"),
            }

            // Right-button release does not end the drag.
            let wrong_up = popup.on_pointer_up(x_75, mid_y, BTN_RIGHT, &state);
            assert!(!wrong_up.dirty);
            assert!(wrong_up.actions.is_empty());

            // Left-button release emits final_write: true.
            let release = popup.on_pointer_up(sr.x + sr.width, mid_y, BTN_LEFT, &state);
            assert!(release.dirty);
            assert_eq!(release.actions.len(), 1);
            match release.actions[0] {
                UiAction::SetDisplayBrightness {
                    percent,
                    final_write,
                } if is_display => {
                    assert!(final_write);
                    assert!((percent - 1.0).abs() < 1e-4);
                }
                UiAction::SetKbdBrightness {
                    percent,
                    final_write,
                } if !is_display => {
                    assert!(final_write);
                    assert!((percent - 1.0).abs() < 1e-4);
                }
                ref other => panic!("unexpected release action: {other:?}"),
            }
            assert!(popup.dragging.is_none());
        }
    }

    #[test]
    fn hover_and_leave_report_dirty_only_on_change() {
        let state = sample_state();
        let mut popup = ControlCenterPopup::new();
        let (dx, dy) = tile_center(&state, QuickAction::Dnd);
        let (sx, sy) = tile_center(&state, QuickAction::Screenshot);

        // Moving over empty space does nothing.
        assert!(!popup.on_pointer_move(2.0, 2.0, &state).dirty);
        assert!(!popup.on_pointer_leave().dirty);

        // Entering DND dirties; repeating on DND does not.
        assert!(popup.on_pointer_move(dx, dy, &state).dirty);
        assert!(!popup.on_pointer_move(dx + 1.0, dy, &state).dirty);

        // Moving to Screenshot dirties.
        assert!(popup.on_pointer_move(sx, sy, &state).dirty);

        // Leaving dirties once; second leave does not.
        assert!(popup.on_pointer_leave().dirty);
        assert!(!popup.on_pointer_leave().dirty);
    }

    #[test]
    fn render_smoke_covers_all_visual_states() {
        let mut text = TextRenderer::new();
        let mut popup = ControlCenterPopup::new();

        for (armed, dnd, status, pct, watts, mins) in [
            (
                None,
                false,
                BatteryStatus::Discharging,
                84,
                Some(6.4),
                Some(522),
            ),
            (
                Some(ConfirmAction::Reboot),
                true,
                BatteryStatus::Discharging,
                15,
                Some(11.2),
                Some(40),
            ),
            (
                Some(ConfirmAction::PowerOff),
                true,
                BatteryStatus::Discharging,
                8,
                Some(9.0),
                Some(0),
            ),
            (
                None,
                false,
                BatteryStatus::Charging,
                50,
                Some(22.5),
                Some(75),
            ),
            (None, false, BatteryStatus::Full, 100, None, None),
            (None, false, BatteryStatus::NotCharging, 80, None, None),
        ] {
            let mut state = sample_state();
            state.armed_confirm = armed;
            state.dnd_active = dnd;
            state.battery = Some(BatteryState {
                percent: pct,
                status,
                watts,
                time_remaining_mins: mins,
            });
            let (w, h) = popup.desired_size(&state);
            let mut pixmap = Pixmap::new(w, h).unwrap();
            pixmap.fill(Color::TRANSPARENT);
            popup.render(&mut pixmap.as_mut(), &mut text, &state, 1.0);
            assert!(pixmap.pixel(w / 2, h / 2).unwrap().alpha() > 0);
        }

        let mut minimal = sample_state();
        minimal.display_brightness = None;
        minimal.kbd_brightness = None;
        minimal.battery = None;
        let (w, h) = popup.desired_size(&minimal);
        let mut pixmap = Pixmap::new(w * 2, h * 2).unwrap();
        pixmap.fill(Color::TRANSPARENT);
        popup.render(&mut pixmap.as_mut(), &mut text, &minimal, 2.0);
        assert!(pixmap.pixel(w, h).unwrap().alpha() > 0);
    }
}
