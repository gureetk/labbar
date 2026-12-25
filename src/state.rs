use std::time::Duration;

use chrono::{DateTime, Local, Timelike};

use crate::backends::{AudioState, BatteryState, BluetoothState, BrightnessState, WifiState};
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

/// Workspace snapshot populated by `ext_workspace_v1` (Milestone 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceInfo {
    pub id: u32,
    pub name: String,
    pub active: bool,
    pub urgent: bool,
    pub hidden: bool,
    pub coordinates: Vec<u32>,
}

/// Open window snapshot populated by `zwlr_foreign_toplevel_manager_v1` (Milestone 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToplevelInfo {
    pub id: u32,
    pub app_id: String,
    pub title: String,
    pub activated: bool,
    pub minimized: bool,
}

/// Which integrated popover is currently open (at most one at a time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupKind {
    Wifi,
    Bluetooth,
    Audio,
    ControlCenter,
}

/// Interactive hit targets rendered on the top bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarHitTarget {
    Apps,
    Workspace(u32),
    Toplevel(u32),
    Clock,
    Dnd,
    Wifi,
    Bluetooth,
    Volume,
    Brightness,
    Battery,
    ControlCenter,
}

/// Destructive Control Center actions guarded by two-step 3-second inline confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmAction {
    Reboot,
    PowerOff,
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
    ActivateWorkspace(u32),
    ToggleToplevel(u32),
    CloseToplevel(u32),
    TogglePopup {
        kind: PopupKind,
        anchor_rect: Rect,
        serial: u32,
    },
    ClosePopup,

    // Wi-Fi
    WifiSetPowered(bool),
    WifiScan,
    WifiConnect {
        id: String,
        ssid: String,
        requires_password: bool,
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
    AudioSetSinkVolume {
        volume: f32,
        final_write: bool,
    },
    AudioAdjustSinkVolume(f32),
    AudioToggleSinkMute,
    AudioSetDefaultSink(u32),
    AudioSetSourceVolume {
        volume: f32,
        final_write: bool,
    },
    AudioToggleSourceMute,
    AudioSetDefaultSource(u32),

    // Brightness & Power
    SetDisplayBrightness {
        percent: f32,
        final_write: bool,
    },
    AdjustDisplayBrightness(f32),
    SetKbdBrightness {
        percent: f32,
        final_write: bool,
    },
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
    pub clock_text: String,
    pub dnd_active: bool,
    pub workspaces: Vec<WorkspaceInfo>,
    pub toplevels: Vec<ToplevelInfo>,
    pub wifi: WifiState,
    pub bluetooth: BluetoothState,
    pub audio: AudioState,
    pub battery: Option<BatteryState>,
    pub display_brightness: Option<BrightnessState>,
    pub kbd_brightness: Option<BrightnessState>,
    pub active_popup: Option<PopupKind>,
    pub armed_confirm: Option<ConfirmAction>,
    pub hovered_bar_target: Option<BarHitTarget>,
    pub bar_dirty: bool,
    pub popup_dirty: bool,
}

impl AppState {
    pub fn new(theme: Theme, now: DateTime<Local>) -> Self {
        Self {
            theme,
            clock_text: format_clock(&now),
            dnd_active: false,
            workspaces: Vec::new(),
            toplevels: Vec::new(),
            wifi: WifiState::default(),
            bluetooth: BluetoothState::default(),
            audio: AudioState::default(),
            battery: None,
            display_brightness: None,
            kbd_brightness: None,
            active_popup: None,
            armed_confirm: None,
            hovered_bar_target: None,
            bar_dirty: true,
            popup_dirty: false,
        }
    }

    /// Updates `clock_text` if the minute string changed and marks `bar_dirty` strictly on diff.
    pub fn update_clock(&mut self, now: DateTime<Local>) -> bool {
        let next = format_clock(&now);
        if next != self.clock_text {
            self.clock_text = next;
            self.bar_dirty = true;
            true
        } else {
            false
        }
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

/// Exact duration until the start of the next local clock minute (never polls every second).
///
/// Adds a small 10 ms cushion past the boundary to prevent early wakeups due to timer slack.
pub fn duration_until_next_minute<Tz: chrono::TimeZone>(dt: &DateTime<Tz>) -> Duration {
    let sec = u64::from(dt.second().min(59));
    let subsec_nanos = u64::from(dt.nanosecond().min(999_999_999));
    let elapsed_nanos = sec * 1_000_000_000 + subsec_nanos;
    let remaining_nanos = 60_000_000_000u64.saturating_sub(elapsed_nanos);
    Duration::from_nanos(remaining_nanos.max(1)) + Duration::from_millis(10)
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
    fn next_minute_delay_wakes_strictly_on_minute_boundary() {
        let tz = chrono::FixedOffset::east_opt(0).unwrap();

        let exact = tz.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap();
        assert_eq!(
            duration_until_next_minute(&exact),
            Duration::from_secs(60) + Duration::from_millis(10)
        );

        let mid = tz.with_ymd_and_hms(2026, 12, 20, 12, 0, 45).unwrap();
        assert_eq!(
            duration_until_next_minute(&mid),
            Duration::from_secs(15) + Duration::from_millis(10)
        );

        let near_end = tz
            .with_ymd_and_hms(2026, 12, 20, 12, 0, 59)
            .unwrap()
            .with_nanosecond(999_000_000)
            .unwrap();
        assert_eq!(
            duration_until_next_minute(&near_end),
            Duration::from_millis(11)
        );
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
