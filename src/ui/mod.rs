pub mod audio_popup;
pub mod bar_view;
pub mod bt_popup;
pub mod widgets;
pub mod wifi_popup;

use tiny_skia::PixmapMut;

use crate::render::{fill_rounded_rect, text::TextRenderer};
use crate::state::{AppState, PopupKind, Rect, UiAction};

/// Result returned by a popover input handler.
#[derive(Debug, Default)]
pub struct PopupOutcome {
    pub dirty: bool,
    pub actions: Vec<UiAction>,
}

/// Frozen UI contract implemented by every integrated popover (Milestone 3).
pub trait PopupView {
    /// Logical `(width, height)` in pixels for `xdg_positioner` and shm buffer sizing.
    fn desired_size(&self, state: &AppState) -> (u32, u32);

    /// Renders the popover into a transparent physical-pixel `PixmapMut`.
    fn render(
        &mut self,
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        state: &AppState,
        scale: f32,
    );

    fn on_pointer_move(&mut self, _x: f32, _y: f32, _state: &AppState) -> PopupOutcome {
        PopupOutcome::default()
    }

    fn on_pointer_down(
        &mut self,
        _x: f32,
        _y: f32,
        _button: u32,
        _state: &AppState,
    ) -> PopupOutcome {
        PopupOutcome::default()
    }

    fn on_pointer_up(&mut self, _x: f32, _y: f32, _button: u32, _state: &AppState) -> PopupOutcome {
        PopupOutcome::default()
    }

    fn on_scroll(&mut self, _dy: f32, _state: &AppState) -> PopupOutcome {
        PopupOutcome::default()
    }

    fn on_pointer_leave(&mut self) -> PopupOutcome {
        PopupOutcome::default()
    }

    /// Invoked immediately after the popup opens so views can request fresh backend state
    /// (e.g., `AudioRefresh`, `WifiScan`, or `RefreshExternalState`).
    fn on_open(&mut self, _state: &AppState) -> Vec<UiAction> {
        Vec::new()
    }

    /// Invoked immediately before the popup surface and `SlotPool` are destroyed.
    fn on_close(&mut self) -> Vec<UiAction> {
        Vec::new()
    }
}

/// Instantiates the popover view for `kind`.
///
/// Milestone 3 PRs (`PR-3.2`–`PR-3.5`) replace each arm with the full popover implementation.
pub fn create_popup_view(kind: PopupKind) -> Box<dyn PopupView> {
    match kind {
        PopupKind::Wifi => Box::new(wifi_popup::WifiPopup::new()),
        PopupKind::Bluetooth => Box::new(bt_popup::BluetoothPopup::new()),
        PopupKind::Audio => Box::new(audio_popup::AudioPopup::new()),
        other => Box::new(PlaceholderPopup::new(other)),
    }
}

/// Milestone 0 proof-of-concept popover demonstrating native `xdg_popup` anchoring,
/// dark + coral styling, click-outside / `Esc` dismissal, and immediate shm teardown.
struct PlaceholderPopup {
    kind: PopupKind,
}

impl PlaceholderPopup {
    fn new(kind: PopupKind) -> Self {
        Self { kind }
    }

    fn title(&self) -> &'static str {
        match self.kind {
            PopupKind::Wifi => "Wi-Fi",
            PopupKind::Bluetooth => "Bluetooth",
            PopupKind::Audio => "Audio",
            PopupKind::ControlCenter => "Control Center",
        }
    }
}

impl PopupView for PlaceholderPopup {
    fn desired_size(&self, _state: &AppState) -> (u32, u32) {
        (280, 112)
    }

    fn render(
        &mut self,
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        state: &AppState,
        scale: f32,
    ) {
        let (w, h) = self.desired_size(state);
        let colors = &state.theme.colors;

        widgets::draw_popover_frame(pixmap, w, h, &state.theme, scale);

        let badge = Rect::new(14.0, 14.0, 8.0, 18.0);
        fill_rounded_rect(pixmap, badge, 4.0, colors.accent_color(), scale);

        text.draw_text(
            pixmap,
            self.title(),
            30.0,
            13.0,
            Some(w as f32 - 44.0),
            &state.theme.font.family,
            state.theme.font.size + 1.0,
            true,
            colors.fg_color(),
            scale,
        );

        text.draw_text(
            pixmap,
            "Popover ready (Milestone 3 UI pending)",
            14.0,
            48.0,
            Some(w as f32 - 28.0),
            &state.theme.font.family,
            state.theme.font.size - 1.0,
            false,
            colors.muted_color(),
            scale,
        );

        text.draw_text(
            pixmap,
            "Click outside or press Esc to close",
            14.0,
            74.0,
            Some(w as f32 - 28.0),
            &state.theme.font.family,
            state.theme.font.size - 1.5,
            false,
            colors.accent_color(),
            scale,
        );
    }
}

#[cfg(test)]
mod tests {
    use chrono::Local;

    use super::*;
    use crate::theme::Theme;

    struct MockPopup {
        open_called: bool,
        close_called: bool,
    }

    impl PopupView for MockPopup {
        fn desired_size(&self, _state: &AppState) -> (u32, u32) {
            (260, 140)
        }

        fn render(
            &mut self,
            _pixmap: &mut PixmapMut<'_>,
            _text: &mut TextRenderer,
            _state: &AppState,
            _scale: f32,
        ) {
        }

        fn on_open(&mut self, state: &AppState) -> Vec<UiAction> {
            self.open_called = true;
            assert_eq!(state.active_popup, Some(PopupKind::Bluetooth));
            vec![UiAction::AudioRefresh, UiAction::WifiScan]
        }

        fn on_close(&mut self) -> Vec<UiAction> {
            self.close_called = true;
            vec![UiAction::BtSetDiscovery(false)]
        }
    }

    #[test]
    fn popup_view_lifecycle_emits_open_and_close_actions() {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.active_popup = Some(PopupKind::Bluetooth);

        let mut placeholder = PlaceholderPopup::new(PopupKind::Wifi);
        assert!(placeholder.on_open(&state).is_empty());
        assert!(placeholder.on_close().is_empty());

        let mut mock = MockPopup {
            open_called: false,
            close_called: false,
        };
        let open_actions = mock.on_open(&state);
        assert!(mock.open_called);
        assert_eq!(
            open_actions,
            vec![UiAction::AudioRefresh, UiAction::WifiScan]
        );

        let close_actions = mock.on_close();
        assert!(mock.close_called);
        assert_eq!(close_actions, vec![UiAction::BtSetDiscovery(false)]);
    }
}
