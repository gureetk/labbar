use std::sync::Arc;

use smithay_client_toolkit::seat::pointer::BTN_LEFT;
use tiny_skia::PixmapMut;

use crate::clipboard::{ClipboardItem, ItemKind};
use crate::render::{fill_rounded_rect, text::TextRenderer};
use crate::state::{AppState, Rect, UiAction};
use crate::ui::{PopupOutcome, PopupView, widgets};

/// Logical width (px) for the clipboard popover.
const POPUP_WIDTH: u32 = 320;
const HEADER_HEIGHT: f32 = 42.0;
const CLEAR_BUTTON_WIDTH: f32 = 50.0;
const CLEAR_BUTTON_HEIGHT: f32 = 28.0;
const LIST_TOP: f32 = HEADER_HEIGHT + 1.0 + 6.0;
const LIST_PAD_BOTTOM: f32 = 8.0;
const EMPTY_LIST_HEIGHT: f32 = 40.0;

const ROW_HEIGHT: f32 = 34.0;
const ROW_INSET_Y: f32 = 1.0;
const ROW_MARGIN_LEFT: f32 = 8.0;
/// Leaves room for the scrollbar.
const ROW_MARGIN_RIGHT: f32 = 10.0;
const ROW_WIDTH: f32 = POPUP_WIDTH as f32 - ROW_MARGIN_LEFT - ROW_MARGIN_RIGHT;
const ICON_LEFT: f32 = 11.0;
const ICON_WIDTH: f32 = 16.0;
const LABEL_LEFT: f32 = ICON_LEFT + ICON_WIDTH + 9.0;
const LABEL_PAD_RIGHT: f32 = 10.0;
const REMOVE_BUTTON_SIZE: f32 = 24.0;
const REMOVE_BUTTON_MARGIN: f32 = 4.0;

// Font Awesome 6 Free (Solid) glyph codepoints.
const ICON_TEXT: &str = "\u{f036}"; // fa-align-left
const ICON_IMAGE: &str = "\u{f03e}"; // fa-image
const ICON_FILES: &str = "\u{f15b}"; // fa-file
const ICON_REMOVE: &str = "\u{f00d}"; // fa-xmark

/// Items are named by id, because the list can change while the popover is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipboardHitTarget {
    Clear,
    Item(u32),
    Remove(u32),
}

const CLEAR_BUTTON: Rect = Rect::new(
    POPUP_WIDTH as f32 - widgets::POPUP_PADDING - CLEAR_BUTTON_WIDTH + 6.0,
    (HEADER_HEIGHT - CLEAR_BUTTON_HEIGHT) * 0.5,
    CLEAR_BUTTON_WIDTH,
    CLEAR_BUTTON_HEIGHT,
);

fn items(state: &AppState) -> &[Arc<ClipboardItem>] {
    state.clipboard.as_ref().map_or(&[], |list| list.items())
}

fn popup_height(state: &AppState) -> u32 {
    let list_height = match items(state).len() {
        0 => EMPTY_LIST_HEIGHT,
        count => count as f32 * ROW_HEIGHT,
    };
    let height = LIST_TOP + list_height + LIST_PAD_BOTTOM;
    (height.ceil() as u32).min(widgets::MAX_POPUP_HEIGHT)
}

/// The visible part of the list, inside the popover's 1px border.
fn viewport(state: &AppState) -> Rect {
    let height = popup_height(state) as f32 - LIST_TOP - LIST_PAD_BOTTOM;
    Rect::new(1.0, LIST_TOP, POPUP_WIDTH as f32 - 2.0, height)
}

/// Where row `index` is, relative to the viewport.
fn row_rect(index: usize, scroll_offset: f32) -> Rect {
    Rect::new(
        ROW_MARGIN_LEFT - 1.0,
        index as f32 * ROW_HEIGHT - scroll_offset + ROW_INSET_Y,
        ROW_WIDTH,
        ROW_HEIGHT - ROW_INSET_Y * 2.0,
    )
}

fn remove_button(row: Rect) -> Rect {
    Rect::new(
        row.x + row.width - REMOVE_BUTTON_MARGIN - REMOVE_BUTTON_SIZE,
        row.y + (row.height - REMOVE_BUTTON_SIZE) * 0.5,
        REMOVE_BUTTON_SIZE,
        REMOVE_BUTTON_SIZE,
    )
}

/// List of recently copied items, opened from the status cluster.
pub struct ClipboardPopup {
    scroll: widgets::ScrollState,
    hovered: Option<ClipboardHitTarget>,
}

impl ClipboardPopup {
    pub fn new() -> Self {
        Self {
            scroll: widgets::ScrollState::new(0.0),
            hovered: None,
        }
    }

    fn update_scroll(&mut self, state: &AppState) {
        let content_height = items(state).len() as f32 * ROW_HEIGHT;
        self.scroll
            .set_heights(content_height, viewport(state).height);
    }

    fn hit_test(&self, x: f32, y: f32, state: &AppState) -> Option<ClipboardHitTarget> {
        let items = items(state);
        if !items.is_empty() && CLEAR_BUTTON.contains(x, y) {
            return Some(ClipboardHitTarget::Clear);
        }
        let viewport = viewport(state);
        if !viewport.contains(x, y) {
            return None;
        }
        let (x, y) = (x - viewport.x, y - viewport.y);
        let index = ((y + self.scroll.offset_y) / ROW_HEIGHT) as usize;
        let id = items.get(index)?.id;
        let row = row_rect(index, self.scroll.offset_y);
        if remove_button(row).contains(x, y) {
            Some(ClipboardHitTarget::Remove(id))
        } else if x >= row.x && x < row.x + row.width {
            Some(ClipboardHitTarget::Item(id))
        } else {
            None
        }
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

        let title = "Clipboard";
        let title_size = font.size + 1.0;
        let (_, title_h) = text.measure_line(title, &font.family, title_size, true, scale);
        text.draw_text(
            pixmap,
            title,
            widgets::POPUP_PADDING,
            (HEADER_HEIGHT - title_h) * 0.5,
            None,
            &font.family,
            title_size,
            true,
            colors.fg,
            scale,
        );
        if !items(state).is_empty() {
            if self.hovered == Some(ClipboardHitTarget::Clear) {
                let radius = widgets::ROW_RADIUS;
                fill_rounded_rect(pixmap, CLEAR_BUTTON, radius, colors.hover, scale);
            }
            text.draw_text_centered(
                pixmap,
                "Clear",
                CLEAR_BUTTON,
                &font.family,
                font.size - 1.0,
                false,
                colors.accent,
                scale,
            );
        }
        widgets::draw_divider(
            pixmap,
            widgets::POPUP_PADDING,
            HEADER_HEIGHT,
            POPUP_WIDTH as f32 - widgets::POPUP_PADDING * 2.0,
            &state.theme,
            scale,
        );
    }

    fn render_row(
        &self,
        sub: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        item: &ClipboardItem,
        row: Rect,
        state: &AppState,
        scale: f32,
    ) {
        let colors = &state.theme.colors;
        let font = &state.theme.font;
        let remove_hovered = self.hovered == Some(ClipboardHitTarget::Remove(item.id));
        let hovered = remove_hovered || self.hovered == Some(ClipboardHitTarget::Item(item.id));
        let current = state.clipboard.as_ref().and_then(|list| list.current());
        let is_current = current.is_some_and(|current| current.id == item.id);
        widgets::draw_list_row(sub, row, hovered, is_current, &state.theme, scale);

        let icon = match item.kind {
            ItemKind::Text => ICON_TEXT,
            ItemKind::Image => ICON_IMAGE,
            ItemKind::Files => ICON_FILES,
        };
        text.draw_text_centered(
            sub,
            icon,
            Rect::new(row.x + ICON_LEFT, row.y, ICON_WIDTH, row.height),
            &font.icon_family,
            font.size - 1.0,
            true,
            if is_current {
                colors.accent
            } else {
                colors.muted
            },
            scale,
        );

        let mut label_right = row.x + row.width - LABEL_PAD_RIGHT;
        if hovered {
            let button = remove_button(row);
            label_right = button.x - REMOVE_BUTTON_MARGIN;
            let color = if remove_hovered {
                colors.red
            } else {
                colors.muted
            };
            text.draw_text_centered(
                sub,
                ICON_REMOVE,
                button,
                &font.icon_family,
                font.size - 1.0,
                true,
                color,
                scale,
            );
        }

        let label_x = row.x + LABEL_LEFT;
        let label = text.fit_line(
            &item.label,
            label_right - label_x,
            &font.family,
            font.size,
            false,
            scale,
        );
        let (_, label_h) = text.measure_line(&label, &font.family, font.size, false, scale);
        text.draw_text(
            sub,
            &label,
            label_x,
            row.y + (row.height - label_h) * 0.5,
            None,
            &font.family,
            font.size,
            false,
            colors.fg,
            scale,
        );
    }
}

impl Default for ClipboardPopup {
    fn default() -> Self {
        Self::new()
    }
}

impl PopupView for ClipboardPopup {
    fn desired_size(&self, state: &AppState) -> (u32, u32) {
        (POPUP_WIDTH, popup_height(state))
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
        self.update_scroll(state);
        let viewport = viewport(state);
        let theme = &state.theme;
        widgets::draw_popover_frame(pixmap, POPUP_WIDTH, popup_height(state), theme, scale);
        self.render_header(pixmap, text, state, scale);

        let items = items(state);
        if items.is_empty() {
            text.draw_text_centered(
                pixmap,
                "What you copy shows up here",
                viewport,
                &theme.font.family,
                theme.font.size - 0.5,
                false,
                theme.colors.muted,
                scale,
            );
            return;
        }
        widgets::render_scrolled_viewport(pixmap, viewport, &self.scroll, theme, scale, |sub| {
            for (index, item) in items.iter().enumerate() {
                let row = row_rect(index, self.scroll.offset_y);
                if row.y + row.height > 0.0 && row.y < viewport.height {
                    self.render_row(sub, text, item, row, state, scale);
                }
            }
        });
    }

    fn on_pointer_move(&mut self, x: f32, y: f32, state: &AppState) -> PopupOutcome {
        self.update_scroll(state);
        let next = self.hit_test(x, y, state);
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
        self.update_scroll(state);
        let action = self.hit_test(x, y, state).map(|target| match target {
            ClipboardHitTarget::Clear => UiAction::ClipboardClear,
            ClipboardHitTarget::Item(id) => UiAction::ClipboardUse(id),
            ClipboardHitTarget::Remove(id) => UiAction::ClipboardRemove(id),
        });
        PopupOutcome {
            dirty: false,
            actions: action.into_iter().collect(),
        }
    }

    fn on_scroll(&mut self, dy: f32, state: &AppState) -> PopupOutcome {
        self.update_scroll(state);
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
    use crate::clipboard::{Clipboard, Format};
    use crate::theme::Theme;

    /// A state in which "Text 0", "Text 1" and so on were copied, the last one most recently.
    fn state_with(count: usize) -> AppState {
        let mut clipboard = Clipboard::default();
        for number in 0..count {
            let id = clipboard.add(vec![Format {
                mime: "text/plain".to_owned(),
                data: format!("Text {number}").into_bytes(),
            }]);
            clipboard.set_current(id);
        }
        let mut state = AppState::new(Theme::default(), Local::now());
        state.clipboard = Some(clipboard);
        state
    }

    fn click(popup: &mut ClipboardPopup, rect: Rect, state: &AppState) -> Vec<UiAction> {
        let (x, y) = (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
        popup.on_pointer_down(x, y, BTN_LEFT, state).actions
    }

    /// Row `index` in the coordinates of the popover.
    fn row_in_popup(popup: &ClipboardPopup, index: usize, state: &AppState) -> Rect {
        let (row, viewport) = (row_rect(index, popup.scroll.offset_y), viewport(state));
        Rect::new(
            row.x + viewport.x,
            row.y + viewport.y,
            row.width,
            row.height,
        )
    }

    #[test]
    fn clicks_use_remove_and_clear_items() {
        let state = state_with(3);
        let mut popup = ClipboardPopup::new();
        let second = items(&state)[1].id;

        let row = row_in_popup(&popup, 1, &state);
        assert_eq!(
            click(&mut popup, row, &state),
            [UiAction::ClipboardUse(second)]
        );
        assert_eq!(
            click(&mut popup, remove_button(row), &state),
            [UiAction::ClipboardRemove(second)]
        );
        assert_eq!(
            click(&mut popup, CLEAR_BUTTON, &state),
            [UiAction::ClipboardClear]
        );

        let empty = state_with(0);
        assert!(click(&mut popup, CLEAR_BUTTON, &empty).is_empty());
        assert!(click(&mut popup, row, &empty).is_empty());
    }

    #[test]
    fn long_lists_scroll_to_the_last_item() {
        let state = state_with(20);
        let mut popup = ClipboardPopup::new();
        assert_eq!(popup.desired_size(&state).1, widgets::MAX_POPUP_HEIGHT);

        assert!(popup.on_scroll(10_000.0, &state).dirty);
        let row = row_in_popup(&popup, 19, &state);
        let bottom = viewport(&state).y + viewport(&state).height;
        assert!((row.y + ROW_HEIGHT - ROW_INSET_Y - bottom).abs() < 0.01);
        let oldest = items(&state)[19].id;
        assert_eq!(
            click(&mut popup, row, &state),
            [UiAction::ClipboardUse(oldest)]
        );
    }

    #[test]
    fn renders_at_every_scale() {
        for (count, scale) in [(0, 1.0), (3, 1.5), (20, 2.0)] {
            let state = state_with(count);
            let mut popup = ClipboardPopup::new();
            let row = row_in_popup(&popup, 0, &state);
            popup.on_pointer_move(row.x + 5.0, row.y + 5.0, &state);
            let (width, height) = popup.desired_size(&state);
            let physical = |size: u32| (size as f32 * scale).round() as u32;
            let mut pixmap = Pixmap::new(physical(width), physical(height)).unwrap();
            let mut text = TextRenderer::new();
            popup.render(&mut pixmap.as_mut(), &mut text, &state, scale);
            let center = pixmap.pixel(pixmap.width() / 2, 3).unwrap();
            assert_eq!(center.alpha(), 255);
        }
    }
}
