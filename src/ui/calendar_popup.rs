use chrono::{Datelike, Days, Months, NaiveDate};
use smithay_client_toolkit::seat::pointer::BTN_LEFT;
use tiny_skia::PixmapMut;

use crate::backends::Notification;
use crate::render::{fill_rounded_rect, text::TextRenderer};
use crate::state::{AppState, Rect, UiAction};
use crate::ui::{PopupOutcome, PopupView, widgets};

const COLUMNS: usize = 7;
/// Every month fits in six weeks, so the popover keeps its size while browsing months.
const WEEKS: usize = 6;
const DAY_WIDTH: f32 = 40.0;
const DAY_HEIGHT: f32 = 26.0;
/// The highlight behind today's date.
const TODAY_WIDTH: f32 = 30.0;
const TODAY_HEIGHT: f32 = 22.0;

/// Logical width (px) for the calendar popover.
const POPUP_WIDTH: u32 = (DAY_WIDTH * COLUMNS as f32 + widgets::POPUP_PADDING * 2.0) as u32;
const HEADER_HEIGHT: f32 = 42.0;
const HEADER_BUTTON_SIZE: f32 = 28.0;
const TODAY_BUTTON_WIDTH: f32 = 52.0;
const HEADER_BUTTON_GAP: f32 = 2.0;
const WEEKDAY_HEIGHT: f32 = 20.0;
const DAYS_TOP: f32 = HEADER_HEIGHT + WEEKDAY_HEIGHT;
const DIVIDER_Y: f32 = DAYS_TOP + DAY_HEIGHT * WEEKS as f32 + 8.0;
const LIST_TITLE_TOP: f32 = DIVIDER_Y + 1.0;
const LIST_TITLE_HEIGHT: f32 = 32.0;
const LIST_TOP: f32 = LIST_TITLE_TOP + LIST_TITLE_HEIGHT;
const LIST_PAD_BOTTOM: f32 = 8.0;
const EMPTY_LIST_HEIGHT: f32 = 34.0;

const ROW_HEIGHT: f32 = 42.0;
const ROW_LINE_GAP: f32 = 1.0;
const APP_NAME_GAP: f32 = 8.0;
/// Share of a row's width that a long app name may take from the summary.
const APP_NAME_MAX_SHARE: f32 = 0.4;

const WEEKDAYS: [&str; COLUMNS] = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];

// Font Awesome 6 Free (Solid) glyph codepoints.
const ICON_PREVIOUS: &str = "\u{f053}"; // fa-chevron-left
const ICON_NEXT: &str = "\u{f054}"; // fa-chevron-right

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CalendarHitTarget {
    PreviousMonth,
    NextMonth,
    Today,
}

#[derive(Debug, Clone, Copy)]
struct ListLayout {
    height: u32,
    viewport: Rect,
    content_height: f32,
}

fn list_layout(state: &AppState) -> ListLayout {
    let count = state.notifications.as_ref().map_or(0, Vec::len);
    let content_height = count as f32 * ROW_HEIGHT;
    let body_height = if count == 0 {
        EMPTY_LIST_HEIGHT
    } else {
        content_height
    };
    let height =
        ((LIST_TOP + body_height + LIST_PAD_BOTTOM).ceil() as u32).min(widgets::MAX_POPUP_HEIGHT);
    ListLayout {
        height,
        viewport: Rect::new(
            1.0,
            LIST_TOP,
            POPUP_WIDTH as f32 - 2.0,
            height as f32 - LIST_TOP - LIST_PAD_BOTTOM,
        ),
        content_height,
    }
}

fn button_rect(target: CalendarHitTarget) -> Rect {
    let next_x = POPUP_WIDTH as f32 - widgets::POPUP_PADDING - HEADER_BUTTON_SIZE;
    let previous_x = next_x - HEADER_BUTTON_GAP - HEADER_BUTTON_SIZE;
    let (x, width) = match target {
        CalendarHitTarget::NextMonth => (next_x, HEADER_BUTTON_SIZE),
        CalendarHitTarget::PreviousMonth => (previous_x, HEADER_BUTTON_SIZE),
        CalendarHitTarget::Today => (
            previous_x - HEADER_BUTTON_GAP - TODAY_BUTTON_WIDTH,
            TODAY_BUTTON_WIDTH,
        ),
    };
    let y = (HEADER_HEIGHT - HEADER_BUTTON_SIZE) * 0.5;
    Rect::new(x, y, width, HEADER_BUTTON_SIZE)
}

fn day_rect(cell: usize) -> Rect {
    Rect::new(
        widgets::POPUP_PADDING + (cell % COLUMNS) as f32 * DAY_WIDTH,
        DAYS_TOP + (cell / COLUMNS) as f32 * DAY_HEIGHT,
        DAY_WIDTH,
        DAY_HEIGHT,
    )
}

fn first_of_month(date: NaiveDate) -> NaiveDate {
    date.with_day(1).unwrap_or(date)
}

/// The Sunday that starts the week containing the first day of `month`.
fn grid_start(month: NaiveDate) -> NaiveDate {
    let offset = Days::new(u64::from(month.weekday().num_days_from_sunday()));
    month.checked_sub_days(offset).unwrap_or(month)
}

/// Calendar with recent notifications below it, opened by clicking the clock.
pub struct CalendarPopup {
    /// First day of the month on show, or `None` to follow the current month.
    browsed_month: Option<NaiveDate>,
    scroll: widgets::ScrollState,
    hovered: Option<CalendarHitTarget>,
}

impl CalendarPopup {
    pub fn new() -> Self {
        Self {
            browsed_month: None,
            scroll: widgets::ScrollState::new(0.0),
            hovered: None,
        }
    }

    fn month(&self, state: &AppState) -> NaiveDate {
        self.browsed_month
            .unwrap_or_else(|| first_of_month(state.today))
    }

    fn show_month(&mut self, month: NaiveDate, state: &AppState) {
        self.browsed_month = Some(month).filter(|m| *m != first_of_month(state.today));
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<CalendarHitTarget> {
        [
            CalendarHitTarget::PreviousMonth,
            CalendarHitTarget::NextMonth,
            CalendarHitTarget::Today,
        ]
        .into_iter()
        .filter(|target| *target != CalendarHitTarget::Today || self.browsed_month.is_some())
        .find(|target| button_rect(*target).contains(x, y))
    }

    fn render_header(
        &self,
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        state: &AppState,
        scale: f32,
    ) {
        let colors = &state.theme.colors;
        let font = &state.theme.font;

        let title = self.month(state).format("%B %Y").to_string();
        let title_size = font.size + 1.0;
        let (_, title_h) = text.measure_line(&title, &font.family, title_size, true, scale);
        text.draw_text(
            pixmap,
            &title,
            widgets::POPUP_PADDING,
            (HEADER_HEIGHT - title_h) * 0.5,
            Some(button_rect(CalendarHitTarget::Today).x - widgets::POPUP_PADDING),
            &font.family,
            title_size,
            true,
            colors.fg_color(),
            scale,
        );

        let mut buttons = vec![
            (
                CalendarHitTarget::PreviousMonth,
                ICON_PREVIOUS,
                &font.icon_family,
            ),
            (CalendarHitTarget::NextMonth, ICON_NEXT, &font.icon_family),
        ];
        if self.browsed_month.is_some() {
            buttons.push((CalendarHitTarget::Today, "Today", &font.family));
        }
        for (target, label, family) in buttons {
            let rect = button_rect(target);
            if self.hovered == Some(target) {
                fill_rounded_rect(
                    pixmap,
                    rect,
                    widgets::ROW_RADIUS,
                    colors.hover_color(),
                    scale,
                );
            }
            let (bold, color) = if target == CalendarHitTarget::Today {
                (false, colors.accent_color())
            } else {
                (true, colors.fg_color())
            };
            text.draw_text_centered(
                pixmap,
                label,
                rect,
                family,
                font.size - 1.0,
                bold,
                color,
                scale,
            );
        }
    }

    fn render_days(
        &self,
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        state: &AppState,
        scale: f32,
    ) {
        let colors = &state.theme.colors;
        let font = &state.theme.font;

        for (column, name) in WEEKDAYS.into_iter().enumerate() {
            let rect = Rect::new(day_rect(column).x, HEADER_HEIGHT, DAY_WIDTH, WEEKDAY_HEIGHT);
            text.draw_text_centered(
                pixmap,
                name,
                rect,
                &font.family,
                font.size - 2.0,
                false,
                colors.muted_color(),
                scale,
            );
        }

        let month = self.month(state);
        let days = grid_start(month).iter_days().take(COLUMNS * WEEKS);
        for (cell, date) in days.enumerate() {
            let rect = day_rect(cell);
            let is_today = date == state.today;
            let color = if is_today {
                let highlight = Rect::new(
                    rect.x + (rect.width - TODAY_WIDTH) * 0.5,
                    rect.y + (rect.height - TODAY_HEIGHT) * 0.5,
                    TODAY_WIDTH,
                    TODAY_HEIGHT,
                );
                fill_rounded_rect(
                    pixmap,
                    highlight,
                    widgets::ROW_RADIUS,
                    colors.accent_color(),
                    scale,
                );
                colors.bg_color()
            } else if first_of_month(date) == month {
                colors.fg_color()
            } else {
                colors.muted_color().with_alpha(0.45)
            };
            text.draw_text_centered(
                pixmap,
                &date.day().to_string(),
                rect,
                &font.family,
                font.size,
                is_today,
                color,
                scale,
            );
        }
    }

    fn render_notifications(
        &self,
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        state: &AppState,
        layout: &ListLayout,
        scale: f32,
    ) {
        let colors = &state.theme.colors;
        let font = &state.theme.font;

        widgets::draw_divider(
            pixmap,
            widgets::POPUP_PADDING,
            DIVIDER_Y,
            POPUP_WIDTH as f32 - widgets::POPUP_PADDING * 2.0,
            &state.theme,
            scale,
        );
        let title = "Notifications";
        let (_, title_h) = text.measure_line(title, &font.family, font.size, true, scale);
        text.draw_text(
            pixmap,
            title,
            widgets::POPUP_PADDING,
            LIST_TITLE_TOP + (LIST_TITLE_HEIGHT - title_h) * 0.5,
            None,
            &font.family,
            font.size,
            true,
            colors.fg_color(),
            scale,
        );

        let empty_message = match state.notifications.as_deref() {
            None => "Notifications unavailable",
            Some([]) => "No recent notifications",
            Some(items) => {
                let offset = self.scroll.offset_y;
                widgets::render_scrolled_viewport(
                    pixmap,
                    layout.viewport,
                    &self.scroll,
                    &state.theme,
                    scale,
                    |sub| {
                        for (idx, item) in items.iter().enumerate() {
                            let top = idx as f32 * ROW_HEIGHT - offset;
                            if top + ROW_HEIGHT > 0.0 && top < layout.viewport.height {
                                render_notification(sub, text, item, top, state, scale);
                            }
                        }
                    },
                );
                return;
            }
        };
        text.draw_text_centered(
            pixmap,
            empty_message,
            layout.viewport,
            &font.family,
            font.size - 0.5,
            false,
            colors.muted_color(),
            scale,
        );
    }
}

/// Draws one row at `top` inside the list viewport: summary and app name, then the body.
fn render_notification(
    sub: &mut PixmapMut<'_>,
    text: &mut TextRenderer,
    item: &Notification,
    top: f32,
    state: &AppState,
    scale: f32,
) {
    let colors = &state.theme.colors;
    let font = &state.theme.font;
    let small = font.size - 1.5;
    // The viewport starts 1px inside the popover's border.
    let left = widgets::POPUP_PADDING - 1.0;
    let width = POPUP_WIDTH as f32 - widgets::POPUP_PADDING * 2.0;

    let (_, summary_h) = text.measure_line(&item.summary, &font.family, font.size, true, scale);
    let (_, small_h) = text.measure_line(&item.app_name, &font.family, small, false, scale);
    let lines_h = if item.body.is_empty() {
        summary_h
    } else {
        summary_h + ROW_LINE_GAP + small_h
    };
    let y = top + (ROW_HEIGHT - lines_h) * 0.5;

    let mut summary_w = width;
    if !item.app_name.is_empty() {
        let max_w = width * APP_NAME_MAX_SHARE;
        let name = text.fit_line(&item.app_name, max_w, &font.family, small, false, scale);
        let (name_w, _) = text.measure_line(&name, &font.family, small, false, scale);
        text.draw_text(
            sub,
            &name,
            left + width - name_w,
            y + (summary_h - small_h) * 0.5,
            None,
            &font.family,
            small,
            false,
            colors.muted_color(),
            scale,
        );
        summary_w -= name_w + APP_NAME_GAP;
    }

    let summary = text.fit_line(
        &item.summary,
        summary_w,
        &font.family,
        font.size,
        true,
        scale,
    );
    let summary_color = if item.critical {
        colors.red_color()
    } else {
        colors.fg_color()
    };
    text.draw_text(
        sub,
        &summary,
        left,
        y,
        None,
        &font.family,
        font.size,
        true,
        summary_color,
        scale,
    );

    let body = text.fit_line(&item.body, width, &font.family, small, false, scale);
    text.draw_text(
        sub,
        &body,
        left,
        y + summary_h + ROW_LINE_GAP,
        None,
        &font.family,
        small,
        false,
        colors.muted_color(),
        scale,
    );
}

impl Default for CalendarPopup {
    fn default() -> Self {
        Self::new()
    }
}

impl PopupView for CalendarPopup {
    fn desired_size(&self, state: &AppState) -> (u32, u32) {
        (POPUP_WIDTH, list_layout(state).height)
    }

    fn on_open(&mut self, _state: &AppState) -> Vec<UiAction> {
        vec![UiAction::RefreshNotifications]
    }

    fn render(
        &mut self,
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        state: &AppState,
        scale: f32,
    ) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let layout = list_layout(state);
        self.scroll
            .set_heights(layout.content_height, layout.viewport.height);

        widgets::draw_popover_frame(pixmap, POPUP_WIDTH, layout.height, &state.theme, scale);
        self.render_header(pixmap, text, state, scale);
        self.render_days(pixmap, text, state, scale);
        self.render_notifications(pixmap, text, state, &layout, scale);
    }

    fn on_pointer_move(&mut self, x: f32, y: f32, _state: &AppState) -> PopupOutcome {
        let next = self.hit_test(x, y);
        let dirty = next != self.hovered;
        self.hovered = next;
        PopupOutcome {
            dirty,
            actions: Vec::new(),
        }
    }

    fn on_pointer_down(&mut self, x: f32, y: f32, button: u32, state: &AppState) -> PopupOutcome {
        if button != BTN_LEFT {
            return PopupOutcome::default();
        }
        let month = self.month(state);
        let target = match self.hit_test(x, y) {
            Some(CalendarHitTarget::PreviousMonth) => month.checked_sub_months(Months::new(1)),
            Some(CalendarHitTarget::NextMonth) => month.checked_add_months(Months::new(1)),
            Some(CalendarHitTarget::Today) => Some(first_of_month(state.today)),
            None => None,
        };
        let Some(target) = target else {
            return PopupOutcome::default();
        };
        self.show_month(target, state);
        // The Today button disappears from under the pointer.
        self.hovered = self.hit_test(x, y);
        PopupOutcome {
            dirty: true,
            actions: Vec::new(),
        }
    }

    fn on_scroll(&mut self, dy: f32, state: &AppState) -> PopupOutcome {
        let layout = list_layout(state);
        self.scroll
            .set_heights(layout.content_height, layout.viewport.height);
        PopupOutcome {
            dirty: self.scroll.scroll_by(dy),
            actions: Vec::new(),
        }
    }

    fn on_pointer_leave(&mut self) -> PopupOutcome {
        PopupOutcome {
            dirty: self.hovered.take().is_some(),
            actions: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::Local;
    use tiny_skia::Pixmap;

    use super::*;
    use crate::theme::Theme;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn state_on(today: NaiveDate) -> AppState {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.today = today;
        state
    }

    fn notifications(count: usize) -> Option<Vec<Notification>> {
        let item = |i| Notification {
            app_name: "LibreWolf".to_owned(),
            summary: format!("Summary {i}"),
            body: "Body".to_owned(),
            critical: i == 0,
        };
        Some((0..count).map(item).collect())
    }

    fn click(popup: &mut CalendarPopup, target: CalendarHitTarget, state: &AppState) -> bool {
        let rect = button_rect(target);
        let (x, y) = (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
        popup.on_pointer_down(x, y, BTN_LEFT, state).dirty
    }

    #[test]
    fn grid_starts_on_the_sunday_on_or_before_the_first() {
        // 1 December 2026 is a Tuesday, 1 February 2026 a Sunday, 1 August 2026 a Saturday.
        assert_eq!(grid_start(date(2026, 12, 1)), date(2026, 11, 29));
        assert_eq!(grid_start(date(2026, 2, 1)), date(2026, 2, 1));
        assert_eq!(grid_start(date(2026, 8, 1)), date(2026, 7, 26));
    }

    #[test]
    fn six_weeks_hold_every_month() {
        let mut month = date(2024, 1, 1);
        for _ in 0..60 {
            let next = month.checked_add_months(Months::new(1)).unwrap();
            let last_shown = grid_start(month) + Days::new((COLUMNS * WEEKS - 1) as u64);
            assert!(last_shown >= next.pred_opt().unwrap(), "{month}");
            month = next;
        }
    }

    #[test]
    fn buttons_browse_months_and_return_to_today() {
        // The 31st must not break stepping to shorter months.
        let state = state_on(date(2026, 12, 31));
        let mut popup = CalendarPopup::new();
        assert_eq!(popup.month(&state), date(2026, 12, 1));
        assert!(!click(&mut popup, CalendarHitTarget::Today, &state));

        assert!(click(&mut popup, CalendarHitTarget::NextMonth, &state));
        assert_eq!(popup.month(&state), date(2027, 1, 1));
        assert!(click(&mut popup, CalendarHitTarget::NextMonth, &state));
        assert_eq!(popup.month(&state), date(2027, 2, 1));

        assert!(click(&mut popup, CalendarHitTarget::Today, &state));
        assert_eq!(popup.month(&state), date(2026, 12, 1));
        assert_eq!(popup.browsed_month, None);

        // Stepping back to the current month also hides the Today button.
        click(&mut popup, CalendarHitTarget::PreviousMonth, &state);
        assert_eq!(popup.month(&state), date(2026, 11, 1));
        click(&mut popup, CalendarHitTarget::NextMonth, &state);
        assert_eq!(popup.browsed_month, None);
    }

    #[test]
    fn popup_grows_with_notifications_up_to_the_height_limit() {
        let mut state = state_on(date(2026, 12, 25));
        let popup = CalendarPopup::new();
        let (_, empty) = popup.desired_size(&state);

        state.notifications = None;
        assert_eq!(popup.desired_size(&state).1, empty);
        state.notifications = notifications(2);
        let (_, two) = popup.desired_size(&state);
        assert!(empty < two && two < widgets::MAX_POPUP_HEIGHT);
        state.notifications = notifications(20);
        assert_eq!(popup.desired_size(&state).1, widgets::MAX_POPUP_HEIGHT);
    }

    #[test]
    fn scrolling_moves_only_an_overflowing_list() {
        let mut state = state_on(date(2026, 12, 25));
        let mut popup = CalendarPopup::new();
        state.notifications = notifications(2);
        assert!(!popup.on_scroll(30.0, &state).dirty);
        state.notifications = notifications(20);
        assert!(popup.on_scroll(30.0, &state).dirty);
        assert!(popup.on_scroll(10_000.0, &state).dirty);
        let layout = list_layout(&state);
        assert_eq!(
            popup.scroll.offset_y,
            20.0 * ROW_HEIGHT - layout.viewport.height
        );
    }

    #[test]
    fn today_is_highlighted_only_in_the_month_that_shows_it() {
        let mut state = state_on(date(2026, 12, 25));
        state.notifications = notifications(5);
        let mut popup = CalendarPopup::new();
        let mut text = TextRenderer::new();
        let accent = state
            .theme
            .colors
            .accent_color()
            .to_tiny_skia()
            .premultiply()
            .to_color_u8();
        // 25 December 2026 is the Friday of the fourth week shown.
        let cell = day_rect(3 * COLUMNS + 5);
        let (x, y) = (
            (cell.x + (DAY_WIDTH - TODAY_WIDTH) * 0.5 + 2.0) as u32,
            (cell.y + DAY_HEIGHT * 0.5) as u32,
        );

        for highlighted in [true, false] {
            if !highlighted {
                click(&mut popup, CalendarHitTarget::NextMonth, &state);
            }
            let (w, h) = popup.desired_size(&state);
            let mut pixmap = Pixmap::new(w, h).unwrap();
            popup.render(&mut pixmap.as_mut(), &mut text, &state, 1.0);
            assert_eq!(pixmap.pixel(x, y).unwrap() == accent, highlighted);
        }
    }
}
