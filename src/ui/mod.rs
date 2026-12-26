pub mod audio_popup;
pub mod bar_view;
pub mod bt_popup;
pub mod calendar_popup;
pub mod clipboard_popup;
pub mod control_popup;
pub mod widgets;
pub mod wifi_popup;

use tiny_skia::PixmapMut;

use crate::render::text::TextRenderer;
use crate::state::{AppState, PopupKind, UiAction};

/// Result returned by a popover input handler.
#[derive(Debug, Default)]
pub struct PopupOutcome {
    pub dirty: bool,
    pub actions: Vec<UiAction>,
}

/// What every popover implements.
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

    /// Whether a slider is being dragged. The popover then keeps receiving pointer motion and the
    /// button release, in its own coordinates, even while the pointer is over the bar.
    fn is_dragging(&self) -> bool {
        false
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

/// Instantiates the integrated popover view for `kind`.
pub fn create_popup_view(kind: PopupKind) -> Box<dyn PopupView> {
    match kind {
        PopupKind::Wifi => Box::new(wifi_popup::WifiPopup::new()),
        PopupKind::Bluetooth => Box::new(bt_popup::BluetoothPopup::new()),
        PopupKind::Audio => Box::new(audio_popup::AudioPopup::new()),
        PopupKind::ControlCenter => Box::new(control_popup::ControlCenterPopup::new()),
        PopupKind::Calendar => Box::new(calendar_popup::CalendarPopup::new()),
        PopupKind::Clipboard => Box::new(clipboard_popup::ClipboardPopup::new()),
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

        struct DefaultPopup;

        impl PopupView for DefaultPopup {
            fn desired_size(&self, _state: &AppState) -> (u32, u32) {
                (100, 100)
            }

            fn render(
                &mut self,
                _pixmap: &mut PixmapMut<'_>,
                _text: &mut TextRenderer,
                _state: &AppState,
                _scale: f32,
            ) {
            }
        }

        let mut default_popup = DefaultPopup;
        assert!(default_popup.on_open(&state).is_empty());
        assert!(default_popup.on_close().is_empty());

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
