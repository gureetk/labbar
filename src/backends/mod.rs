pub mod audio;
pub mod bluez;
mod dbus;
pub mod logind;
pub mod notifications;
pub mod sysfs;
#[cfg(not(feature = "fedora-test"))]
pub mod wifi_iwd;
#[cfg(feature = "fedora-test")]
pub mod wifi_nm;

use tokio::sync::{mpsc, oneshot};

use audio::WpctlAudio;
use bluez::Bluez;
use dbus::SystemBus;
use logind::Logind;
pub use notifications::Notification;
#[cfg(not(feature = "fedora-test"))]
use wifi_iwd::IwdWifi as Wifi;
#[cfg(feature = "fedora-test")]
use wifi_nm::NmWifi as Wifi;

use crate::clipboard::Format;
use crate::state::clamp_unit;

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    /// A device or program that the action needs is missing. The text is written for the user.
    #[error("{0}")]
    Unavailable(String),
    /// The action was tried and did not work. The text is written for the user.
    #[error("{0}")]
    Failed(String),
    #[error("D-Bus error: {0}")]
    Dbus(#[from] zbus::Error),
    #[error("command failed: {0}")]
    Command(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The user changed their mind, so there is nothing to report.
    #[error("operation canceled")]
    Canceled,
}

impl BackendError {
    /// The reason in a few words, without technical prefixes.
    pub fn reason(&self) -> String {
        match self {
            Self::Dbus(err) => dbus::describe(err),
            Self::Command(text) => text.clone(),
            Self::Io(err) => err.to_string(),
            Self::Unavailable(_) | Self::Failed(_) | Self::Canceled => self.to_string(),
        }
    }
}

/// Which part of labbar a [`Failure`] belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureArea {
    Wifi,
    Bluetooth,
    System,
}

/// Something the user asked for that did not work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub area: FailureArea,
    /// What did not work, such as "Could not connect to Cafe".
    pub summary: String,
    pub reason: String,
}

/// Asynchronous events pushed from system backends into the single-threaded event loop.
#[derive(Debug)]
pub enum BackendEvent {
    WifiUpdated(WifiState),
    BluetoothUpdated(BluetoothState),
    AudioUpdated(AudioState),
    BatteryUpdated(Option<BatteryState>),
    DisplayBrightnessUpdated(Option<BrightnessState>),
    KbdBrightnessUpdated(Option<BrightnessState>),
    DndUpdated(bool),
    /// Recent notifications, newest first, or `None` when they could not be read.
    NotificationsUpdated(Option<Vec<Notification>>),
    /// What was put on the clipboard as the `copy`th thing since labbar started.
    Copied {
        copy: u32,
        formats: Vec<Format>,
    },
    /// The clipboard became empty a moment ago, after the `copy`th thing was on it.
    ClipboardEmptied {
        copy: u32,
    },
    Failed(Failure),
    /// A new Wi-Fi network needs a password. The sender stops waiting by closing `reply`.
    PasswordNeeded {
        ssid: String,
        reply: oneshot::Sender<Option<String>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiSecurity {
    Open,
    /// WPA with a password.
    Psk,
    /// 802.1X, which needs more than a password and so has to be set up outside labbar.
    Enterprise,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    /// Backend-specific identifier (an `iwd` object path, or the SSID for NetworkManager).
    pub id: String,
    pub ssid: String,
    pub security: WifiSecurity,
    /// Normalized signal strength in `0..=100`.
    pub signal: u8,
    pub connected: bool,
    pub known: bool,
}

/// Puts the connected network first, then the ones with the strongest signal.
fn sort_networks(networks: &mut [WifiNetwork]) {
    networks.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.signal.cmp(&a.signal))
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WifiState {
    pub available: bool,
    pub powered: bool,
    pub scanning: bool,
    pub connected_ssid: Option<String>,
    pub networks: Vec<WifiNetwork>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BluetoothDevice {
    pub path: String,
    pub address: String,
    pub name: String,
    pub paired: bool,
    pub connected: bool,
    /// Whether labbar is pairing with the device or connecting to it right now.
    pub connecting: bool,
    pub battery_percent: Option<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BluetoothState {
    pub available: bool,
    pub powered: bool,
    pub discovering: bool,
    pub paired: Vec<BluetoothDevice>,
    pub discovered: Vec<BluetoothDevice>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioNode {
    pub id: u32,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioState {
    pub available: bool,
    /// Normalized `0.0..=1.0` default output volume.
    pub sink_volume: f32,
    pub sink_muted: bool,
    pub sinks: Vec<AudioNode>,
    /// Normalized `0.0..=1.0` default input mic volume.
    pub source_volume: f32,
    pub source_muted: bool,
    pub sources: Vec<AudioNode>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BatteryStatus {
    Charging,
    Discharging,
    Full,
    NotCharging,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BatteryState {
    pub percent: u8,
    pub status: BatteryStatus,
    pub watts: Option<f32>,
    pub time_remaining_mins: Option<u32>,
}

/// What a brightness device lights up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrightnessKind {
    Display,
    Keyboard,
}

impl BrightnessKind {
    /// The `/sys/class` directory of the device, which logind also wants to know.
    pub fn subsystem(self) -> &'static str {
        match self {
            Self::Display => "backlight",
            Self::Keyboard => "leds",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrightnessState {
    pub kind: BrightnessKind,
    /// Sysfs device directory name (e.g., `"apple-panel-bl"`, `"kbd_backlight"`).
    pub device: String,
    pub current: u32,
    pub max: u32,
}

impl BrightnessState {
    pub fn percent(&self) -> f32 {
        if self.max == 0 {
            0.0
        } else {
            (self.current as f32 / self.max as f32).clamp(0.0, 1.0)
        }
    }

    /// Converts `0.0..=1.0` to a device value. The display stays at 1% or more, because at 0 many
    /// panels turn black and leave nothing to see the slider by.
    pub fn raw_from_percent(&self, percent: f32) -> u32 {
        let lowest = match self.kind {
            BrightnessKind::Display => (self.max / 100).max(1),
            BrightnessKind::Keyboard => 0,
        };
        let raw = ((self.max as f32) * clamp_unit(percent)).round() as u32;
        raw.max(lowest).min(self.max)
    }

    /// The level closest to `percent` that the device can be set to.
    pub fn nearest_percent(&self, percent: f32) -> f32 {
        let nearest = Self {
            current: self.raw_from_percent(percent),
            ..self.clone()
        };
        nearest.percent()
    }

    /// The device value after changing the brightness by `delta` (`0.05` is five percent).
    pub fn raw_after_step(&self, delta: f32) -> u32 {
        if !delta.is_finite() || delta == 0.0 {
            return self.current.min(self.max);
        }
        self.raw_from_percent(self.percent() + delta)
    }
}

/// Handles to everything outside labbar that the event loop controls.
#[derive(Clone)]
pub struct Backends {
    pub wifi: Wifi,
    pub bluetooth: Bluez,
    pub audio: WpctlAudio,
    pub power: Logind,
}

impl Backends {
    /// Starts all backends on the current Tokio runtime without waiting for any of them.
    ///
    /// The state of each arrives as a [`BackendEvent`] once it is known, so a slow or missing
    /// service never holds up the bar.
    pub fn spawn(events: &mpsc::UnboundedSender<BackendEvent>) -> Self {
        let bus = SystemBus::default();
        sysfs::spawn_power_uevent_watcher(events.clone());
        Self {
            wifi: Wifi::spawn(bus.clone(), events.clone()),
            bluetooth: Bluez::spawn(events.clone()),
            audio: WpctlAudio::new(events.clone()),
            power: Logind::new(bus),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(kind: BrightnessKind, current: u32, max: u32) -> BrightnessState {
        BrightnessState {
            kind,
            device: "test".into(),
            current,
            max,
        }
    }

    #[test]
    fn brightness_converts_between_percent_and_device_values() {
        let display = device(BrightnessKind::Display, 256, 512);
        assert!((display.percent() - 0.5).abs() < f32::EPSILON);
        assert_eq!(display.raw_from_percent(0.5), 256);
        assert_eq!(display.raw_from_percent(1.0), 512);
        assert_eq!(display.raw_from_percent(1.5), 512);
    }

    #[test]
    fn display_never_turns_black_but_the_keyboard_can_turn_off() {
        assert_eq!(
            device(BrightnessKind::Display, 9, 512).raw_from_percent(0.0),
            5
        );
        assert_eq!(
            device(BrightnessKind::Display, 1, 15).raw_from_percent(-0.2),
            1
        );
        assert_eq!(
            device(BrightnessKind::Keyboard, 9, 255).raw_from_percent(0.0),
            0
        );
    }

    #[test]
    fn brightness_steps_stay_in_range() {
        let step = |current, max, delta| {
            device(BrightnessKind::Display, current, max).raw_after_step(delta)
        };
        assert_eq!(step(50, 100, 0.05), 55);
        assert_eq!(step(50, 100, -0.05), 45);
        assert_eq!(step(98, 100, 0.05), 100);
        assert_eq!(step(100, 100, 0.05), 100);
        assert_eq!(step(2, 100, -0.05), 1);
        assert_eq!(step(256, 512, 0.05), 282);
        assert_eq!(step(256, 512, -0.05), 230);
        assert_eq!(step(0, 0, 0.05), 0);
        assert_eq!(step(50, 100, 0.0), 50);
        assert_eq!(step(50, 100, f32::NAN), 50);
        assert_eq!(step(120, 100, 0.0), 100);

        let keyboard = device(BrightnessKind::Keyboard, 2, 100);
        assert_eq!(keyboard.raw_after_step(-0.05), 0);
    }
}
