pub mod audio;
pub mod bluez;
pub mod logind;
pub mod notifications;
pub mod sysfs;
pub mod wifi_iwd;
#[cfg(feature = "fedora-test")]
pub mod wifi_nm;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tokio::sync::{mpsc, oneshot};

pub use notifications::Notification;

/// Boxed `Send` future alias used by backend traits so implementations can be swapped
/// dynamically (e.g., `wifi_iwd` vs temporary `#[cfg(feature = "fedora-test")] wifi_nm`).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("backend unavailable: {0}")]
    Unavailable(String),
    #[error("D-Bus error: {0}")]
    Dbus(String),
    #[error("command failed: {0}")]
    Command(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("operation canceled")]
    Canceled,
}

/// Asynchronous events pushed from system backends into the single-threaded event loop.
#[derive(Debug)]
pub enum BackendEvent {
    WifiUpdated(WifiState),
    WifiError(String),
    BluetoothUpdated(BluetoothState),
    BluetoothError(String),
    AudioUpdated(AudioState),
    BatteryUpdated(Option<BatteryState>),
    DisplayBrightnessUpdated(Option<BrightnessState>),
    KbdBrightnessUpdated(Option<BrightnessState>),
    DndUpdated(bool),
    /// Recent notifications, newest first, or `None` when they could not be read.
    NotificationsUpdated(Option<Vec<Notification>>),
    /// Emitted by Wi-Fi backends when an unknown secured SSID needs a passphrase via `fuzzel`.
    /// The main loop MUST dismiss any active `xdg_popup` before spawning `fuzzel`.
    RequestFuzzelPassword {
        ssid: String,
        reply: oneshot::Sender<Option<String>>,
    },
}

// ---------------------------------------------------------------------------
// Wi-Fi Domain Models & Trait
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiSecurity {
    Open,
    Psk,
    Enterprise,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    /// Backend-specific identifier (e.g., `iwd` object path or NM SSID/AP key).
    pub id: String,
    pub ssid: String,
    pub security: WifiSecurity,
    /// Normalized signal strength in `0..=100`.
    pub signal: u8,
    pub connected: bool,
    pub known: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WifiState {
    pub available: bool,
    pub powered: bool,
    pub scanning: bool,
    pub connected_ssid: Option<String>,
    pub signal_strength: u8,
    pub last_error: Option<String>,
    pub networks: Vec<WifiNetwork>,
}

pub trait WifiBackend: Send + Sync {
    fn set_powered(&self, powered: bool) -> BoxFuture<'_, Result<(), BackendError>>;
    fn scan(&self) -> BoxFuture<'_, Result<(), BackendError>>;
    fn connect(&self, network_id: &str) -> BoxFuture<'_, Result<(), BackendError>>;
    fn disconnect(&self) -> BoxFuture<'_, Result<(), BackendError>>;
    fn refresh(&self) -> BoxFuture<'_, Result<(), BackendError>>;
}

// ---------------------------------------------------------------------------
// Bluetooth Domain Models & Trait
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BluetoothDevice {
    pub path: String,
    pub address: String,
    pub name: String,
    pub icon: Option<String>,
    pub paired: bool,
    pub connected: bool,
    pub connecting: bool,
    pub battery_percent: Option<u8>,
    pub rssi: Option<i16>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BluetoothState {
    pub available: bool,
    pub powered: bool,
    pub discovering: bool,
    pub last_error: Option<String>,
    pub paired: Vec<BluetoothDevice>,
    pub discovered: Vec<BluetoothDevice>,
}

pub trait BluetoothBackend: Send + Sync {
    fn set_powered(&self, powered: bool) -> BoxFuture<'_, Result<(), BackendError>>;
    fn set_discovery(&self, enabled: bool) -> BoxFuture<'_, Result<(), BackendError>>;
    fn connect(&self, device_path: &str) -> BoxFuture<'_, Result<(), BackendError>>;
    fn disconnect(&self, device_path: &str) -> BoxFuture<'_, Result<(), BackendError>>;
    fn pair_and_connect(&self, device_path: &str) -> BoxFuture<'_, Result<(), BackendError>>;
}

// ---------------------------------------------------------------------------
// Audio Domain Models & Trait (`wpctl` CLI wrapper in v1)
// ---------------------------------------------------------------------------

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

pub trait AudioBackend: Send + Sync {
    fn refresh(&self) -> BoxFuture<'_, Result<AudioState, BackendError>>;
    fn set_sink_volume(&self, volume: f32) -> BoxFuture<'_, Result<(), BackendError>>;
    fn adjust_sink_volume(&self, delta: f32) -> BoxFuture<'_, Result<(), BackendError>>;
    fn toggle_sink_mute(&self) -> BoxFuture<'_, Result<(), BackendError>>;
    fn set_default_sink(&self, node_id: u32) -> BoxFuture<'_, Result<(), BackendError>>;
    fn set_source_volume(&self, volume: f32) -> BoxFuture<'_, Result<(), BackendError>>;
    fn toggle_source_mute(&self) -> BoxFuture<'_, Result<(), BackendError>>;
    fn set_default_source(&self, node_id: u32) -> BoxFuture<'_, Result<(), BackendError>>;
}

// ---------------------------------------------------------------------------
// Battery, Backlight (`sysfs`) & Power (`org.freedesktop.login1`) Models & Trait
// ---------------------------------------------------------------------------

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrightnessState {
    /// Sysfs subsystem passed to `org.freedesktop.login1.Session.SetBrightness` (`"backlight"` or `"leds"`).
    pub subsystem: String,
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

    pub fn raw_from_percent(&self, percent: f32) -> u32 {
        let clamped = percent.clamp(0.0, 1.0);
        ((self.max as f32) * clamped).round() as u32
    }
}

pub trait PowerBackend: Send + Sync {
    fn set_brightness(
        &self,
        subsystem: &str,
        device: &str,
        value: u32,
    ) -> BoxFuture<'_, Result<(), BackendError>>;
    fn suspend(&self) -> BoxFuture<'_, Result<(), BackendError>>;
    fn reboot(&self) -> BoxFuture<'_, Result<(), BackendError>>;
    fn power_off(&self) -> BoxFuture<'_, Result<(), BackendError>>;
}

// ---------------------------------------------------------------------------
// No-op Stub Backends (used in Milestone 0 and when daemons are absent)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct StubWifiBackend;

impl WifiBackend for StubWifiBackend {
    fn set_powered(&self, _powered: bool) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Wi-Fi backend not wired".into())) })
    }
    fn scan(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Wi-Fi backend not wired".into())) })
    }
    fn connect(&self, _network_id: &str) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Wi-Fi backend not wired".into())) })
    }
    fn disconnect(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Wi-Fi backend not wired".into())) })
    }
    fn refresh(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Debug, Default)]
pub struct StubBluetoothBackend;

impl BluetoothBackend for StubBluetoothBackend {
    fn set_powered(&self, _powered: bool) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async {
            Err(BackendError::Unavailable(
                "Bluetooth backend not wired".into(),
            ))
        })
    }
    fn set_discovery(&self, _enabled: bool) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async {
            Err(BackendError::Unavailable(
                "Bluetooth backend not wired".into(),
            ))
        })
    }
    fn connect(&self, _device_path: &str) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async {
            Err(BackendError::Unavailable(
                "Bluetooth backend not wired".into(),
            ))
        })
    }
    fn disconnect(&self, _device_path: &str) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async {
            Err(BackendError::Unavailable(
                "Bluetooth backend not wired".into(),
            ))
        })
    }
    fn pair_and_connect(&self, _device_path: &str) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async {
            Err(BackendError::Unavailable(
                "Bluetooth backend not wired".into(),
            ))
        })
    }
}

#[derive(Debug, Default)]
pub struct StubAudioBackend;

impl AudioBackend for StubAudioBackend {
    fn refresh(&self) -> BoxFuture<'_, Result<AudioState, BackendError>> {
        Box::pin(async { Ok(AudioState::default()) })
    }
    fn set_sink_volume(&self, _volume: f32) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Audio backend not wired".into())) })
    }
    fn adjust_sink_volume(&self, _delta: f32) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Audio backend not wired".into())) })
    }
    fn toggle_sink_mute(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Audio backend not wired".into())) })
    }
    fn set_default_sink(&self, _node_id: u32) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Audio backend not wired".into())) })
    }
    fn set_source_volume(&self, _volume: f32) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Audio backend not wired".into())) })
    }
    fn toggle_source_mute(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Audio backend not wired".into())) })
    }
    fn set_default_source(&self, _node_id: u32) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Audio backend not wired".into())) })
    }
}

#[derive(Debug, Default)]
pub struct StubPowerBackend;

impl PowerBackend for StubPowerBackend {
    fn set_brightness(
        &self,
        _subsystem: &str,
        _device: &str,
        _value: u32,
    ) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Power backend not wired".into())) })
    }
    fn suspend(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Power backend not wired".into())) })
    }
    fn reboot(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Power backend not wired".into())) })
    }
    fn power_off(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async { Err(BackendError::Unavailable("Power backend not wired".into())) })
    }
}

/// Runtime bundle of all system backends wired into the single-threaded event loop.
#[derive(Clone)]
pub struct Backends {
    pub wifi: Arc<dyn WifiBackend>,
    pub bluetooth: Arc<dyn BluetoothBackend>,
    pub audio: Arc<dyn AudioBackend>,
    pub power: Arc<dyn PowerBackend>,
}

impl Backends {
    /// Initializes all system backends on the current Tokio runtime and spawns
    /// event-driven D-Bus and netlink listeners with zero polling loops.
    ///
    /// Falls back cleanly to stub or inert backends whenever a daemon or system D-Bus
    /// is unreachable at startup so `labbar` always launches.
    pub async fn init(tx: mpsc::UnboundedSender<BackendEvent>) -> Self {
        #[cfg(feature = "fedora-test")]
        let (wifi, power): (Arc<dyn WifiBackend>, Arc<dyn PowerBackend>) = {
            let wifi: Arc<dyn WifiBackend> =
                Arc::new(wifi_nm::NmWifiBackend::new(tx.clone()).await);
            let power: Arc<dyn PowerBackend> = match logind::LogindPowerBackend::connect().await {
                Ok(backend) => Arc::new(backend),
                Err(err) => {
                    log::warn!("logind unavailable; falling back to stub power backend: {err}");
                    Arc::new(StubPowerBackend)
                }
            };
            (wifi, power)
        };

        #[cfg(not(feature = "fedora-test"))]
        let (wifi, power): (Arc<dyn WifiBackend>, Arc<dyn PowerBackend>) =
            match zbus::Connection::system().await {
                Ok(conn) => {
                    let power: Arc<dyn PowerBackend> =
                        Arc::new(logind::LogindPowerBackend::new(conn.clone()));
                    let wifi: Arc<dyn WifiBackend> =
                        Arc::new(wifi_iwd::IwdWifiBackend::from_connection(conn, tx.clone()).await);
                    (wifi, power)
                }
                Err(err) => {
                    log::warn!(
                        "system D-Bus unavailable for iwd/logind; falling back to stub backends: {err}"
                    );
                    let _ = tx.send(BackendEvent::WifiUpdated(WifiState::default()));
                    (Arc::new(StubWifiBackend), Arc::new(StubPowerBackend))
                }
            };

        let bluetooth: Arc<dyn BluetoothBackend> = Arc::new(bluez::BluezBackend::spawn(tx.clone()));
        let audio: Arc<dyn AudioBackend> =
            Arc::new(audio::WpctlAudioBackend::new(Some(tx.clone())));

        sysfs::spawn_power_uevent_watcher(tx);

        Self {
            wifi,
            bluetooth,
            audio,
            power,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brightness_percent_and_raw_roundtrip() {
        let b = BrightnessState {
            subsystem: "backlight".into(),
            device: "apple-panel-bl".into(),
            current: 256,
            max: 512,
        };
        assert!((b.percent() - 0.5).abs() < f32::EPSILON);
        assert_eq!(b.raw_from_percent(0.0), 0);
        assert_eq!(b.raw_from_percent(1.0), 512);
        assert_eq!(b.raw_from_percent(1.5), 512);
        assert_eq!(b.raw_from_percent(-0.2), 0);
    }
}
