use chrono::{DateTime, Local, NaiveDate};

use crate::backends::{
    AudioState, BatteryState, BluetoothState, BrightnessState, Notification, WifiState,
};
use crate::clipboard::Clipboard;
use crate::settings::{Settings, TaskbarView};
use crate::theme::Theme;

/// Logical pixel rectangle used for layout, hit-testing, and `xdg_positioner` anchors.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.width && py >= self.y && py < self.y + self.height
    }

    /// Rounded `(x, y, width, height)` in integer surface-local logical pixels for Wayland.
    pub fn to_anchor_i32(self) -> (i32, i32, i32, i32) {
        (
            self.x.round() as i32,
            self.y.round() as i32,
            self.width.round().max(1.0) as i32,
            self.height.round().max(1.0) as i32,
        )
    }
}

/// Limits a volume, brightness or slider position to `0.0..=1.0`.
pub fn clamp_unit(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

/// A workspace as last announced through `ext_workspace_v1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceInfo {
    pub id: u32,
    pub name: String,
    pub active: bool,
    pub urgent: bool,
    pub hidden: bool,
    pub coordinates: Vec<u32>,
}

/// An open window as last announced through `zwlr_foreign_toplevel_manager_v1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToplevelInfo {
    pub id: u32,
    pub app_id: String,
    pub activated: bool,
    pub minimized: bool,
    /// Workspace the window was last known to be on. The compositor does not say, so this is
    /// `None` for windows that were already open and have not been focused since.
    pub workspace: Option<u32>,
}

/// Which integrated popover is currently open (at most one at a time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupKind {
    Wifi,
    Bluetooth,
    Audio,
    ControlCenter,
    Calendar,
    Clipboard,
}

/// Interactive hit targets rendered on the top bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarHitTarget {
    Apps,
    Workspace(u32),
    Toplevel(u32),
    Clock,
    Dnd,
    Clipboard,
    Wifi,
    Bluetooth,
    Volume,
    Battery,
    ControlCenter,
}

/// Destructive Control Center actions guarded by two-step 3-second inline confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmAction {
    Reboot,
    PowerOff,
}

/// What a slider in a popover sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slider {
    OutputVolume,
    InputVolume,
    DisplayBrightness,
    KeyboardBrightness,
}

/// Actions emitted by bar widgets or popovers and executed by the main event loop.
#[derive(Debug, Clone, PartialEq)]
pub enum UiAction {
    SpawnLauncher,
    SpawnNotifications,
    SpawnScript {
        path: String,
        args: Vec<String>,
        dismiss_popup: bool,
    },
    ToggleDnd,
    RefreshNotifications,
    ActivateWorkspace(u32),
    ToggleToplevel(u32),
    CloseToplevel(u32),
    SetTaskbarView(TaskbarView),
    TogglePopup {
        kind: PopupKind,
        anchor_rect: Rect,
        serial: u32,
    },
    /// Moves a slider to `value` (`0.0..=1.0`). While it is being dragged, the system only follows
    /// now and then, and `final_write` marks the value it was dropped at.
    SetSlider {
        slider: Slider,
        value: f32,
        final_write: bool,
    },

    // Clipboard (items by id)
    ClipboardUse(u32),
    ClipboardRemove(u32),
    ClipboardClear,

    // Wi-Fi
    WifiSetPowered(bool),
    WifiScan,
    WifiConnect {
        id: String,
        ssid: String,
    },
    WifiDisconnect,

    // Bluetooth
    BtSetPowered(bool),
    BtSetDiscovery(bool),
    BtConnect(String),
    BtDisconnect(String),
    BtPairAndConnect(String),

    // Audio (wpctl)
    AudioRefresh,
    AudioAdjustSinkVolume(f32),
    AudioToggleSinkMute,
    AudioToggleSourceMute,
    /// Makes a sink or source the default one of its kind.
    AudioSetDefault(u32),

    // Brightness & Power
    AdjustDisplayBrightness(f32),
    ArmConfirm(ConfirmAction),
    DisarmConfirm,
    PowerSuspend,
    PowerReboot,
    PowerOff,

    // External signal refresh (SIGUSR1)
    RefreshExternalState,
}

/// Central single-threaded state shared between Wayland handlers, backends, and UI views.
#[derive(Debug, Clone)]
pub struct AppState {
    pub theme: Theme,
    pub settings: Settings,
    pub clock_text: String,
    pub today: NaiveDate,
    pub dnd_active: bool,
    /// Recent notifications, newest first, as of the last time the calendar popover opened.
    /// `None` when they could not be read.
    pub notifications: Option<Vec<Notification>>,
    /// `None` when the compositor does not let labbar see the clipboard.
    pub clipboard: Option<Clipboard>,
    pub workspaces: Vec<WorkspaceInfo>,
    pub toplevels: Vec<ToplevelInfo>,
    pub wifi: WifiState,
    pub bluetooth: BluetoothState,
    pub audio: AudioState,
    pub battery: Option<BatteryState>,
    pub display_brightness: Option<BrightnessState>,
    pub kbd_brightness: Option<BrightnessState>,
    pub active_popup: Option<PopupKind>,
    /// Why the last action in the open popover did not work.
    pub popup_error: Option<String>,
    pub armed_confirm: Option<ConfirmAction>,
    pub hovered_bar_target: Option<BarHitTarget>,
    pub bar_dirty: bool,
    pub popup_dirty: bool,
}

impl AppState {
    pub fn new(theme: Theme, now: DateTime<Local>) -> Self {
        Self {
            theme,
            settings: Settings::default(),
            clock_text: format_clock(&now),
            today: now.date_naive(),
            dnd_active: false,
            notifications: Some(Vec::new()),
            clipboard: None,
            workspaces: Vec::new(),
            toplevels: Vec::new(),
            wifi: WifiState::default(),
            bluetooth: BluetoothState::default(),
            audio: AudioState::default(),
            battery: None,
            display_brightness: None,
            kbd_brightness: None,
            active_popup: None,
            popup_error: None,
            armed_confirm: None,
            hovered_bar_target: None,
            bar_dirty: true,
            popup_dirty: false,
        }
    }

    /// Updates `clock_text` if the minute string changed and marks `bar_dirty` strictly on diff.
    /// An open calendar also moves on to the new day.
    pub fn update_clock(&mut self, now: DateTime<Local>) -> bool {
        let today = now.date_naive();
        if today != self.today {
            self.today = today;
            self.mark_popup_dirty_if_open(PopupKind::Calendar);
        }
        let next = format_clock(&now);
        if next != self.clock_text {
            self.clock_text = next;
            self.bar_dirty = true;
            true
        } else {
            false
        }
    }

    /// The active workspace, or `None` if there is none or more than one (one per display).
    pub fn current_workspace(&self) -> Option<u32> {
        let mut active = self.workspaces.iter().filter(|ws| ws.active);
        let current = active.next()?;
        active.next().is_none().then_some(current.id)
    }

    /// The focused window and the workspace it is focused on, if both are known.
    pub fn focused_toplevel(&self) -> Option<(u32, u32)> {
        let focused = self.toplevels.iter().find(|tl| tl.activated)?;
        Some((focused.id, self.current_workspace()?))
    }

    /// Marks the active popover dirty only when a popover is actually open.
    pub fn mark_popup_dirty_if_open(&mut self, kind: PopupKind) {
        if self.active_popup == Some(kind) {
            self.popup_dirty = true;
        }
    }
}

/// Formats local time as `ddd MMM d  h:mm a` (e.g., `"Sun Dec 20  4:40 PM"`).
pub fn format_clock<Tz: chrono::TimeZone>(dt: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let day_name = dt.format("%a");
    let month_name = dt.format("%b");
    let day = dt.format("%-d");
    let hour = dt.format("%-I");
    let minute = dt.format("%M");
    let meridiem = dt.format("%p");
    format!("{day_name} {month_name} {day}  {hour}:{minute} {meridiem}")
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn clock_format_matches_spec_double_space_and_no_leading_zeros() {
        let dt = chrono::FixedOffset::west_opt(8 * 3600)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 6, 4, 5, 12)
            .unwrap();
        assert_eq!(format_clock(&dt), "Sun Dec 6  4:05 AM");

        let pm = chrono::FixedOffset::west_opt(8 * 3600)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 20, 16, 40, 0)
            .unwrap();
        assert_eq!(format_clock(&pm), "Sun Dec 20  4:40 PM");
    }

    #[test]
    fn new_day_redraws_an_open_calendar() {
        let before = Local.with_ymd_and_hms(2026, 12, 31, 23, 59, 0).unwrap();
        let after = Local.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap();
        let mut state = AppState::new(Theme::default(), before);
        state.active_popup = Some(PopupKind::Calendar);

        state.update_clock(before);
        assert!(!state.popup_dirty);
        state.update_clock(after);
        assert!(state.popup_dirty);
        assert_eq!(state.today, NaiveDate::from_ymd_opt(2027, 1, 1).unwrap());
    }

    #[test]
    fn focused_toplevel_needs_one_current_workspace() {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.workspaces = [1, 2]
            .map(|id| WorkspaceInfo {
                id,
                name: id.to_string(),
                active: id == 2,
                urgent: false,
                hidden: false,
                coordinates: Vec::new(),
            })
            .into();
        state.toplevels = vec![ToplevelInfo {
            id: 7,
            app_id: "foot".into(),
            activated: true,
            minimized: false,
            workspace: None,
        }];
        assert_eq!(state.focused_toplevel(), Some((7, 2)));

        // With one active workspace per display, the window could be on either.
        state.workspaces[0].active = true;
        assert_eq!(state.focused_toplevel(), None);

        state.workspaces[0].active = false;
        state.toplevels[0].activated = false;
        assert_eq!(state.focused_toplevel(), None);
    }

    #[test]
    fn rect_contains_and_anchor_rounding() {
        let r = Rect::new(10.2, 6.0, 48.6, 30.0);
        assert!(r.contains(10.2, 6.0));
        assert!(r.contains(58.7, 35.9));
        assert!(!r.contains(58.8, 10.0));
        assert_eq!(r.to_anchor_i32(), (10, 6, 49, 30));
    }
}
