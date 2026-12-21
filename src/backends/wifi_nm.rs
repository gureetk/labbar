#![cfg(feature = "fedora-test")]
//! Temporary NetworkManager Wi-Fi backend for Phase 1 Fedora testing.
//!
//! Entirely gated behind `#[cfg(feature = "fedora-test")]` so Milestone 4 can
//! delete this file cleanly with zero leftovers in the Alpine (`iwd`) build.

use std::collections::{HashMap, HashSet};

use futures_util::StreamExt;
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;
use zbus::Connection;
use zbus::fdo::PropertiesProxy;
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use crate::backends::{
    BackendError, BackendEvent, BoxFuture, WifiBackend, WifiNetwork, WifiSecurity, WifiState,
};

const NM_SERVICE: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const NM_IFACE: &str = "org.freedesktop.NetworkManager";
const NM_DEVICE_IFACE: &str = "org.freedesktop.NetworkManager.Device";
const NM_WIRELESS_IFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const NM_AP_PREFIX: &str = "/org/freedesktop/NetworkManager/AccessPoint/";

const NM_DEVICE_TYPE_WIFI: u32 = 2;
const NM_DEVICE_STATE_ACTIVATED: u32 = 100;

const NM_802_11_AP_FLAGS_PRIVACY: u32 = 0x1;
const NM_802_11_AP_SEC_KEY_MGMT_PSK: u32 = 0x100;
const NM_802_11_AP_SEC_KEY_MGMT_802_1X: u32 = 0x200;
const NM_802_11_AP_SEC_KEY_MGMT_SAE: u32 = 0x400;
const NM_802_11_AP_SEC_KEY_MGMT_OWE: u32 = 0x800;
const NM_802_11_AP_SEC_KEY_MGMT_OWE_TM: u32 = 0x1000;
const NM_802_11_AP_SEC_KEY_MGMT_EAP_SUITE_B_192: u32 = 0x2000;

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager",
    gen_blocking = false
)]
trait NetworkManager {
    fn get_devices(&self) -> zbus::Result<Vec<OwnedObjectPath>>;

    #[zbus(property)]
    fn wireless_enabled(&self) -> zbus::Result<bool>;

    #[zbus(property)]
    fn set_wireless_enabled(&self, value: bool) -> zbus::Result<()>;

    fn activate_connection(
        &self,
        connection: &ObjectPath<'_>,
        device: &ObjectPath<'_>,
        specific_object: &ObjectPath<'_>,
    ) -> zbus::Result<OwnedObjectPath>;

    fn add_and_activate_connection(
        &self,
        connection: HashMap<&str, HashMap<&str, Value<'_>>>,
        device: &ObjectPath<'_>,
        specific_object: &ObjectPath<'_>,
    ) -> zbus::Result<(OwnedObjectPath, OwnedObjectPath)>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.Device",
    default_service = "org.freedesktop.NetworkManager",
    gen_blocking = false
)]
trait NmDevice {
    #[zbus(property)]
    fn device_type(&self) -> zbus::Result<u32>;

    #[zbus(property)]
    fn state(&self) -> zbus::Result<u32>;

    fn disconnect(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.Device.Wireless",
    default_service = "org.freedesktop.NetworkManager",
    gen_blocking = false
)]
trait NmWirelessDevice {
    #[zbus(property)]
    fn active_access_point(&self) -> zbus::Result<OwnedObjectPath>;

    #[zbus(property)]
    fn access_points(&self) -> zbus::Result<Vec<OwnedObjectPath>>;

    fn request_scan(&self, options: HashMap<&str, Value<'_>>) -> zbus::Result<()>;

    #[zbus(signal)]
    fn access_point_added(&self, access_point: OwnedObjectPath) -> zbus::Result<()>;

    #[zbus(signal)]
    fn access_point_removed(&self, access_point: OwnedObjectPath) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.AccessPoint",
    default_service = "org.freedesktop.NetworkManager",
    gen_blocking = false
)]
trait NmAccessPoint {
    #[zbus(property)]
    fn ssid(&self) -> zbus::Result<Vec<u8>>;

    #[zbus(property)]
    fn strength(&self) -> zbus::Result<u8>;

    #[zbus(property)]
    fn flags(&self) -> zbus::Result<u32>;

    #[zbus(property)]
    fn wpa_flags(&self) -> zbus::Result<u32>;

    #[zbus(property)]
    fn rsn_flags(&self) -> zbus::Result<u32>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.Settings",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager/Settings",
    gen_blocking = false
)]
trait NmSettings {
    fn list_connections(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.Settings.Connection",
    default_service = "org.freedesktop.NetworkManager",
    gen_blocking = false
)]
trait NmSettingsConnection {
    fn get_settings(&self) -> zbus::Result<HashMap<String, HashMap<String, OwnedValue>>>;
}

/// Snapshot of a NetworkManager access point object used by pure aggregation logic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawAccessPoint {
    pub path: String,
    pub ssid: Vec<u8>,
    pub strength: u8,
    pub flags: u32,
    pub wpa_flags: u32,
    pub rsn_flags: u32,
}

/// Lossily decodes an NM `Ssid` byte array into UTF-8, returning `None` for empty or
/// whitespace-only SSIDs.
pub fn decode_nm_ssid(raw: &[u8]) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let decoded = String::from_utf8_lossy(raw);
    if decoded.trim().is_empty() {
        return None;
    }
    Some(decoded.into_owned())
}

/// Maps NetworkManager `Flags`, `WpaFlags`, and `RsnFlags` bitmasks to `WifiSecurity`.
pub fn nm_flags_to_security(flags: u32, wpa_flags: u32, rsn_flags: u32) -> WifiSecurity {
    let sec = wpa_flags | rsn_flags;
    if (sec & (NM_802_11_AP_SEC_KEY_MGMT_802_1X | NM_802_11_AP_SEC_KEY_MGMT_EAP_SUITE_B_192)) != 0 {
        return WifiSecurity::Enterprise;
    }
    if (sec & (NM_802_11_AP_SEC_KEY_MGMT_PSK | NM_802_11_AP_SEC_KEY_MGMT_SAE)) != 0 {
        return WifiSecurity::Psk;
    }
    if (sec & (NM_802_11_AP_SEC_KEY_MGMT_OWE | NM_802_11_AP_SEC_KEY_MGMT_OWE_TM)) != 0 {
        return WifiSecurity::Open;
    }
    if sec != 0 || (flags & NM_802_11_AP_FLAGS_PRIVACY) != 0 {
        WifiSecurity::Psk
    } else {
        WifiSecurity::Open
    }
}

/// Merges multi-BSSID entries sharing an SSID, keeping the strongest `Strength` (`0..=100`),
/// preserving `connected` and `known`, and sorting connected first then signal descending.
pub fn deduplicate_access_points(
    access_points: &[RawAccessPoint],
    active_ap_path: Option<&str>,
    known_ssids: &HashSet<String>,
) -> Vec<WifiNetwork> {
    let mut by_ssid: HashMap<String, WifiNetwork> = HashMap::new();

    for ap in access_points {
        let Some(ssid) = decode_nm_ssid(&ap.ssid) else {
            continue;
        };
        let signal = ap.strength.min(100);
        let security = nm_flags_to_security(ap.flags, ap.wpa_flags, ap.rsn_flags);
        let connected = active_ap_path
            .is_some_and(|active| !active.is_empty() && active != "/" && active == ap.path);
        let known = known_ssids.contains(&ssid);

        by_ssid
            .entry(ssid.clone())
            .and_modify(|existing| {
                if signal > existing.signal {
                    existing.signal = signal;
                    existing.security = security;
                }
                existing.connected |= connected;
                existing.known |= known;
            })
            .or_insert(WifiNetwork {
                id: ssid.clone(),
                ssid,
                security,
                signal,
                connected,
                known,
            });
    }

    let mut networks: Vec<WifiNetwork> = by_ssid.into_values().collect();
    networks.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.signal.cmp(&a.signal))
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
    networks
}

/// Event-driven NetworkManager Wi-Fi backend behind `#[cfg(feature = "fedora-test")]`.
pub struct NmWifiBackend {
    tx: mpsc::UnboundedSender<BackendEvent>,
    conn: Option<Connection>,
    device_path: Option<OwnedObjectPath>,
    listener: Option<AbortHandle>,
}

impl Drop for NmWifiBackend {
    fn drop(&mut self) {
        if let Some(handle) = self.listener.take() {
            handle.abort();
        }
    }
}

impl NmWifiBackend {
    /// Connects to system D-Bus, discovers the first Wi-Fi device (`DeviceType == 2`),
    /// emits an initial `BackendEvent::WifiUpdated`, and spawns a signal-driven listener.
    ///
    /// If NetworkManager or a Wi-Fi device is unavailable, emits
    /// `WifiState { available: false, .. }` and returns an inert handle.
    pub async fn new(tx: mpsc::UnboundedSender<BackendEvent>) -> Self {
        let conn = match Connection::system().await {
            Ok(conn) => conn,
            Err(err) => {
                log::warn!("NetworkManager unavailable (system D-Bus error): {err}");
                let _ = tx.send(BackendEvent::WifiUpdated(WifiState::default()));
                return Self::unavailable(tx);
            }
        };

        let device_path = match discover_wifi_device(&conn).await {
            Ok(Some(path)) => path,
            Ok(None) => {
                log::info!("NetworkManager has no Wi-Fi device (DeviceType == 2)");
                let _ = tx.send(BackendEvent::WifiUpdated(WifiState::default()));
                return Self::unavailable(tx);
            }
            Err(err) => {
                log::warn!("NetworkManager Wi-Fi discovery failed: {err}");
                let _ = tx.send(BackendEvent::WifiUpdated(WifiState::default()));
                return Self::unavailable(tx);
            }
        };

        match fetch_wifi_state(&conn, &device_path).await {
            Ok(state) => {
                let _ = tx.send(BackendEvent::WifiUpdated(state));
            }
            Err(err) => {
                log::warn!("initial NetworkManager Wi-Fi state fetch failed: {err}");
                let _ = tx.send(BackendEvent::WifiUpdated(WifiState::default()));
            }
        }

        let listener_conn = conn.clone();
        let listener_device = device_path.clone();
        let listener_tx = tx.clone();
        let join = tokio::spawn(async move {
            run_signal_listener(listener_conn, listener_device, listener_tx).await;
        });

        Self {
            tx,
            conn: Some(conn),
            device_path: Some(device_path),
            listener: Some(join.abort_handle()),
        }
    }

    fn unavailable(tx: mpsc::UnboundedSender<BackendEvent>) -> Self {
        Self {
            tx,
            conn: None,
            device_path: None,
            listener: None,
        }
    }

    fn require_ready(&self) -> Result<(&Connection, &OwnedObjectPath), BackendError> {
        match (&self.conn, &self.device_path) {
            (Some(conn), Some(device_path)) => Ok((conn, device_path)),
            _ => Err(BackendError::Unavailable(
                "NetworkManager Wi-Fi device unavailable".into(),
            )),
        }
    }

    fn emit_error(&self, message: String) {
        let _ = self.tx.send(BackendEvent::WifiError(message));
    }
}

impl WifiBackend for NmWifiBackend {
    fn set_powered(&self, powered: bool) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async move {
            let (conn, _) = self.require_ready()?;
            let nm = NetworkManagerProxy::builder(conn)
                .cache_properties(CacheProperties::No)
                .build()
                .await
                .map_err(dbus_err)?;
            nm.set_wireless_enabled(powered).await.map_err(|err| {
                let msg = err.to_string();
                self.emit_error(msg.clone());
                BackendError::Dbus(msg)
            })
        })
    }

    fn scan(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async move {
            let (conn, device_path) = self.require_ready()?;
            let wireless = NmWirelessDeviceProxy::builder(conn)
                .path(device_path.as_ref())
                .map_err(dbus_err)?
                .cache_properties(CacheProperties::No)
                .build()
                .await
                .map_err(dbus_err)?;
            wireless.request_scan(HashMap::new()).await.map_err(|err| {
                let msg = err.to_string();
                self.emit_error(msg.clone());
                BackendError::Dbus(msg)
            })
        })
    }

    fn connect(&self, network_id: &str) -> BoxFuture<'_, Result<(), BackendError>> {
        let network_id = network_id.to_owned();
        Box::pin(async move {
            let (conn, device_path) = self.require_ready()?;
            let nm = NetworkManagerProxy::builder(conn)
                .cache_properties(CacheProperties::No)
                .build()
                .await
                .map_err(dbus_err)?;

            let target = resolve_connect_target(conn, device_path, &network_id).await?;
            let saved_profiles = list_saved_wifi_profiles(conn).await.unwrap_or_default();

            let specific_obj = ObjectPath::try_from(target.ap_path.as_str()).map_err(dbus_err)?;

            if let Some(conn_path) = saved_profiles.get(&target.ssid) {
                nm.activate_connection(conn_path, device_path, &specific_obj)
                    .await
                    .map_err(|err| {
                        let msg = err.to_string();
                        self.emit_error(msg.clone());
                        BackendError::Dbus(msg)
                    })?;
                return Ok(());
            }

            if target.security == WifiSecurity::Open {
                let settings = build_open_connection_settings(&target.ssid);
                nm.add_and_activate_connection(settings, device_path, &specific_obj)
                    .await
                    .map_err(|err| {
                        let msg = err.to_string();
                        self.emit_error(msg.clone());
                        BackendError::Dbus(msg)
                    })?;
                return Ok(());
            }

            let (reply_tx, reply_rx) = oneshot::channel();
            if self
                .tx
                .send(BackendEvent::RequestFuzzelPassword {
                    ssid: target.ssid.clone(),
                    reply: reply_tx,
                })
                .is_err()
            {
                return Err(BackendError::Canceled);
            }

            let passphrase = match reply_rx.await {
                Ok(Some(pw)) if !pw.is_empty() => pw,
                _ => return Err(BackendError::Canceled),
            };

            let settings = build_psk_connection_settings(&target.ssid, &passphrase);
            nm.add_and_activate_connection(settings, device_path, &specific_obj)
                .await
                .map_err(|err| {
                    let msg = err.to_string();
                    self.emit_error(msg.clone());
                    BackendError::Dbus(msg)
                })?;
            Ok(())
        })
    }

    fn disconnect(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async move {
            let (conn, device_path) = self.require_ready()?;
            let device = NmDeviceProxy::builder(conn)
                .path(device_path.as_ref())
                .map_err(dbus_err)?
                .cache_properties(CacheProperties::No)
                .build()
                .await
                .map_err(dbus_err)?;
            device.disconnect().await.map_err(|err| {
                let msg = err.to_string();
                self.emit_error(msg.clone());
                BackendError::Dbus(msg)
            })
        })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async move {
            let Some((conn, device_path)) = self.conn.as_ref().zip(self.device_path.as_ref())
            else {
                let _ = self
                    .tx
                    .send(BackendEvent::WifiUpdated(WifiState::default()));
                return Ok(());
            };
            let state = fetch_wifi_state(conn, device_path).await?;
            let _ = self.tx.send(BackendEvent::WifiUpdated(state));
            Ok(())
        })
    }
}

struct ConnectTarget {
    ssid: String,
    ap_path: String,
    security: WifiSecurity,
}

async fn discover_wifi_device(conn: &Connection) -> Result<Option<OwnedObjectPath>, BackendError> {
    let nm = NetworkManagerProxy::builder(conn)
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(dbus_err)?;
    let devices = nm.get_devices().await.map_err(dbus_err)?;

    for path in devices {
        let dev = match NmDeviceProxy::builder(conn)
            .path(path.as_ref())
            .map_err(dbus_err)?
            .cache_properties(CacheProperties::No)
            .build()
            .await
        {
            Ok(dev) => dev,
            Err(err) => {
                log::debug!("skipping NM device {path}: {err}");
                continue;
            }
        };
        if matches!(dev.device_type().await, Ok(NM_DEVICE_TYPE_WIFI)) {
            return Ok(Some(path));
        }
    }

    Ok(None)
}

async fn run_signal_listener(
    conn: Connection,
    device_path: OwnedObjectPath,
    tx: mpsc::UnboundedSender<BackendEvent>,
) {
    let nm_props = match PropertiesProxy::builder(&conn)
        .destination(NM_SERVICE)
        .and_then(|b| b.path(NM_PATH))
    {
        Ok(builder) => builder.build().await.ok(),
        Err(_) => None,
    };

    let dev_props = match PropertiesProxy::builder(&conn)
        .destination(NM_SERVICE)
        .and_then(|b| b.path(device_path.as_ref()))
    {
        Ok(builder) => builder.build().await.ok(),
        Err(_) => None,
    };

    let wireless = match NmWirelessDeviceProxy::builder(&conn)
        .path(device_path.as_ref())
        .map(|b| b.cache_properties(CacheProperties::No))
    {
        Ok(builder) => builder.build().await.ok(),
        Err(_) => None,
    };

    let (Some(nm_props), Some(dev_props), Some(wireless)) = (nm_props, dev_props, wireless) else {
        log::warn!("failed to construct NetworkManager D-Bus signal proxies");
        return;
    };

    let Ok(mut nm_prop_stream) = nm_props.receive_properties_changed().await else {
        log::warn!("failed to subscribe to NM manager PropertiesChanged");
        return;
    };
    let Ok(mut dev_prop_stream) = dev_props.receive_properties_changed().await else {
        log::warn!("failed to subscribe to NM wireless device PropertiesChanged");
        return;
    };
    let Ok(mut ap_added_stream) = wireless.receive_access_point_added().await else {
        log::warn!("failed to subscribe to NM AccessPointAdded");
        return;
    };
    let Ok(mut ap_removed_stream) = wireless.receive_access_point_removed().await else {
        log::warn!("failed to subscribe to NM AccessPointRemoved");
        return;
    };

    loop {
        if tx.is_closed() {
            break;
        }

        let should_refresh = tokio::select! {
            msg = nm_prop_stream.next() => {
                let Some(signal) = msg else { break; };
                signal.args().is_ok_and(|args| {
                    args.interface_name() == NM_IFACE
                        && props_contain(
                            &args.changed_properties,
                            &args.invalidated_properties,
                            "WirelessEnabled",
                        )
                })
            }
            msg = dev_prop_stream.next() => {
                let Some(signal) = msg else { break; };
                signal.args().is_ok_and(|args| {
                    let iface = args.interface_name();
                    (iface == NM_WIRELESS_IFACE
                        && props_contain(
                            &args.changed_properties,
                            &args.invalidated_properties,
                            "ActiveAccessPoint",
                        ))
                        || (iface == NM_DEVICE_IFACE
                            && props_contain(
                                &args.changed_properties,
                                &args.invalidated_properties,
                                "State",
                            ))
                })
            }
            msg = ap_added_stream.next() => {
                if msg.is_none() {
                    break;
                }
                true
            }
            msg = ap_removed_stream.next() => {
                if msg.is_none() {
                    break;
                }
                true
            }
        };

        if !should_refresh {
            continue;
        }

        match fetch_wifi_state(&conn, &device_path).await {
            Ok(state) => {
                if tx.send(BackendEvent::WifiUpdated(state)).is_err() {
                    break;
                }
            }
            Err(err) => {
                log::debug!("NetworkManager refresh after signal failed: {err}");
            }
        }
    }
}

fn props_contain(changed: &HashMap<&str, Value<'_>>, invalidated: &[&str], name: &str) -> bool {
    changed.contains_key(name) || invalidated.contains(&name)
}

async fn fetch_wifi_state(
    conn: &Connection,
    device_path: &OwnedObjectPath,
) -> Result<WifiState, BackendError> {
    let nm = NetworkManagerProxy::builder(conn)
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(dbus_err)?;
    let powered = nm.wireless_enabled().await.map_err(dbus_err)?;

    if !powered {
        return Ok(WifiState {
            available: true,
            powered: false,
            ..WifiState::default()
        });
    }

    let device = NmDeviceProxy::builder(conn)
        .path(device_path.as_ref())
        .map_err(dbus_err)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(dbus_err)?;
    let wireless = NmWirelessDeviceProxy::builder(conn)
        .path(device_path.as_ref())
        .map_err(dbus_err)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(dbus_err)?;

    let device_state = device.state().await.unwrap_or_default();
    let active_ap_path = wireless
        .active_access_point()
        .await
        .ok()
        .map(|p| p.as_str().to_owned())
        .filter(|p| !p.is_empty() && p != "/");

    let mut ap_paths = wireless.access_points().await.unwrap_or_default();
    if let Some(ref active) = active_ap_path {
        if !ap_paths.iter().any(|p| p.as_str() == active.as_str()) {
            if let Ok(owned) = OwnedObjectPath::try_from(active.as_str()) {
                ap_paths.push(owned);
            }
        }
    }

    let mut raw_aps = Vec::with_capacity(ap_paths.len());
    for ap_path in &ap_paths {
        if let Some(raw) = read_access_point(conn, ap_path).await {
            raw_aps.push(raw);
        }
    }

    let known_ssids: HashSet<String> = list_saved_wifi_profiles(conn)
        .await
        .unwrap_or_default()
        .into_keys()
        .collect();

    let connected_ap = if device_state == NM_DEVICE_STATE_ACTIVATED {
        active_ap_path.as_deref()
    } else {
        None
    };

    let networks = deduplicate_access_points(&raw_aps, connected_ap, &known_ssids);
    let (connected_ssid, signal_strength) = networks
        .iter()
        .find(|n| n.connected)
        .map(|n| (Some(n.ssid.clone()), n.signal))
        .unwrap_or((None, 0));

    Ok(WifiState {
        available: true,
        powered: true,
        scanning: false,
        connected_ssid,
        signal_strength,
        last_error: None,
        networks,
    })
}

async fn read_access_point(conn: &Connection, path: &OwnedObjectPath) -> Option<RawAccessPoint> {
    let ap = NmAccessPointProxy::builder(conn)
        .path(path.as_ref())
        .ok()?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .ok()?;
    let ssid = ap.ssid().await.ok()?;
    let strength = ap.strength().await.ok()?;
    let flags = ap.flags().await.ok()?;
    let wpa_flags = ap.wpa_flags().await.ok()?;
    let rsn_flags = ap.rsn_flags().await.ok()?;
    Some(RawAccessPoint {
        path: path.as_str().to_owned(),
        ssid,
        strength,
        flags,
        wpa_flags,
        rsn_flags,
    })
}

async fn resolve_connect_target(
    conn: &Connection,
    device_path: &OwnedObjectPath,
    network_id: &str,
) -> Result<ConnectTarget, BackendError> {
    if network_id.starts_with(NM_AP_PREFIX) {
        let ap_path = OwnedObjectPath::try_from(network_id).map_err(dbus_err)?;
        let raw = read_access_point(conn, &ap_path)
            .await
            .ok_or_else(|| BackendError::Unavailable(format!("access point gone: {network_id}")))?;
        let ssid = decode_nm_ssid(&raw.ssid)
            .ok_or_else(|| BackendError::Unavailable("access point has hidden SSID".into()))?;
        return Ok(ConnectTarget {
            ssid,
            ap_path: raw.path,
            security: nm_flags_to_security(raw.flags, raw.wpa_flags, raw.rsn_flags),
        });
    }

    let wireless = NmWirelessDeviceProxy::builder(conn)
        .path(device_path.as_ref())
        .map_err(dbus_err)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(dbus_err)?;

    let mut best: Option<(u8, ConnectTarget)> = None;
    for ap_path in wireless.access_points().await.unwrap_or_default() {
        let Some(raw) = read_access_point(conn, &ap_path).await else {
            continue;
        };
        if decode_nm_ssid(&raw.ssid).as_deref() != Some(network_id) {
            continue;
        }
        let strength = raw.strength.min(100);
        if best
            .as_ref()
            .is_none_or(|(best_sig, _)| strength > *best_sig)
        {
            best = Some((
                strength,
                ConnectTarget {
                    ssid: network_id.to_owned(),
                    ap_path: raw.path,
                    security: nm_flags_to_security(raw.flags, raw.wpa_flags, raw.rsn_flags),
                },
            ));
        }
    }

    Ok(best.map(|(_, target)| target).unwrap_or(ConnectTarget {
        ssid: network_id.to_owned(),
        ap_path: "/".to_owned(),
        security: WifiSecurity::Psk,
    }))
}

async fn list_saved_wifi_profiles(
    conn: &Connection,
) -> Result<HashMap<String, OwnedObjectPath>, BackendError> {
    let settings_proxy = NmSettingsProxy::builder(conn)
        .path(NM_SETTINGS_PATH)
        .map_err(dbus_err)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(dbus_err)?;

    let paths = settings_proxy.list_connections().await.map_err(dbus_err)?;
    let mut profiles = HashMap::new();

    for path in paths {
        let conn_proxy = match NmSettingsConnectionProxy::builder(conn)
            .path(path.as_ref())
            .map_err(dbus_err)?
            .cache_properties(CacheProperties::No)
            .build()
            .await
        {
            Ok(proxy) => proxy,
            Err(err) => {
                log::debug!("skipping NM connection {path}: {err}");
                continue;
            }
        };
        let settings = match conn_proxy.get_settings().await {
            Ok(settings) => settings,
            Err(err) => {
                log::debug!("failed to read NM settings for {path}: {err}");
                continue;
            }
        };
        if let Some(ssid) = extract_saved_ssid(&settings) {
            profiles.entry(ssid).or_insert(path);
        }
    }

    Ok(profiles)
}

fn extract_saved_ssid(settings: &HashMap<String, HashMap<String, OwnedValue>>) -> Option<String> {
    let conn_type = settings
        .get("connection")?
        .get("type")
        .and_then(|v| <&str>::try_from(v).ok())?;
    if conn_type != "802-11-wireless" {
        return None;
    }
    let ssid_val = settings.get("802-11-wireless")?.get("ssid")?;
    let bytes = <Vec<u8>>::try_from(ssid_val.clone()).ok()?;
    decode_nm_ssid(&bytes)
}

fn build_open_connection_settings<'a>(
    ssid: &'a str,
) -> HashMap<&'a str, HashMap<&'a str, Value<'a>>> {
    let mut connection = HashMap::new();
    connection.insert("type", Value::from("802-11-wireless"));
    connection.insert("id", Value::from(ssid));

    let mut wireless = HashMap::new();
    wireless.insert("ssid", Value::from(ssid.as_bytes().to_vec()));
    wireless.insert("mode", Value::from("infrastructure"));

    let mut settings = HashMap::new();
    settings.insert("connection", connection);
    settings.insert("802-11-wireless", wireless);
    settings
}

fn build_psk_connection_settings<'a>(
    ssid: &'a str,
    passphrase: &'a str,
) -> HashMap<&'a str, HashMap<&'a str, Value<'a>>> {
    let mut settings = build_open_connection_settings(ssid);

    let mut security = HashMap::new();
    security.insert("key-mgmt", Value::from("wpa-psk"));
    security.insert("psk", Value::from(passphrase));

    settings.insert("802-11-wireless-security", security);
    settings
}

fn dbus_err(err: impl std::fmt::Display) -> BackendError {
    BackendError::Dbus(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ap(path: &str, ssid: &[u8], strength: u8, wpa: u32, rsn: u32) -> RawAccessPoint {
        RawAccessPoint {
            path: path.into(),
            ssid: ssid.to_vec(),
            strength,
            flags: if wpa != 0 || rsn != 0 {
                NM_802_11_AP_FLAGS_PRIVACY
            } else {
                0
            },
            wpa_flags: wpa,
            rsn_flags: rsn,
        }
    }

    #[test]
    fn decode_nm_ssid_handles_valid_invalid_and_empty() {
        assert_eq!(decode_nm_ssid(b"HomeWiFi"), Some("HomeWiFi".into()));
        assert_eq!(decode_nm_ssid(b" Cafe "), Some(" Cafe ".into()));
        assert_eq!(decode_nm_ssid(b"Caf\xffNet"), Some("Caf\u{FFFD}Net".into()));
        assert_eq!(decode_nm_ssid(b""), None);
        assert_eq!(decode_nm_ssid(b"   \t\n"), None);
    }

    #[test]
    fn nm_flags_to_security_maps_open_psk_rsn_and_enterprise() {
        assert_eq!(nm_flags_to_security(0, 0, 0), WifiSecurity::Open);
        assert_eq!(nm_flags_to_security(0x2, 0, 0), WifiSecurity::Open);
        assert_eq!(
            nm_flags_to_security(0x1, 0, NM_802_11_AP_SEC_KEY_MGMT_OWE),
            WifiSecurity::Open
        );
        assert_eq!(nm_flags_to_security(0x1, 0, 0), WifiSecurity::Psk);
        assert_eq!(
            nm_flags_to_security(0x1, NM_802_11_AP_SEC_KEY_MGMT_PSK, 0),
            WifiSecurity::Psk
        );
        assert_eq!(
            nm_flags_to_security(0x1, 0, 0x8 | 0x80 | NM_802_11_AP_SEC_KEY_MGMT_PSK),
            WifiSecurity::Psk
        );
        assert_eq!(
            nm_flags_to_security(0x1, 0, NM_802_11_AP_SEC_KEY_MGMT_SAE),
            WifiSecurity::Psk
        );
        assert_eq!(
            nm_flags_to_security(0x1, 0, NM_802_11_AP_SEC_KEY_MGMT_802_1X),
            WifiSecurity::Enterprise
        );
        assert_eq!(
            nm_flags_to_security(0x1, NM_802_11_AP_SEC_KEY_MGMT_802_1X, 0),
            WifiSecurity::Enterprise
        );
        assert_eq!(
            nm_flags_to_security(0x1, 0, NM_802_11_AP_SEC_KEY_MGMT_EAP_SUITE_B_192),
            WifiSecurity::Enterprise
        );
    }

    #[test]
    fn deduplicate_access_points_merges_strongest_preserves_connected_and_sorts() {
        let aps = vec![
            ap(
                "/org/freedesktop/NetworkManager/AccessPoint/1",
                b"Office",
                45,
                0,
                NM_802_11_AP_SEC_KEY_MGMT_PSK,
            ),
            ap(
                "/org/freedesktop/NetworkManager/AccessPoint/2",
                b"Office",
                72,
                0,
                NM_802_11_AP_SEC_KEY_MGMT_SAE,
            ),
            ap(
                "/org/freedesktop/NetworkManager/AccessPoint/3",
                b"Cafe",
                90,
                0,
                0,
            ),
            ap(
                "/org/freedesktop/NetworkManager/AccessPoint/4",
                b"Strongest",
                140,
                0,
                NM_802_11_AP_SEC_KEY_MGMT_802_1X,
            ),
            ap(
                "/org/freedesktop/NetworkManager/AccessPoint/5",
                b"",
                99,
                0,
                0,
            ),
            ap(
                "/org/freedesktop/NetworkManager/AccessPoint/6",
                b"   ",
                88,
                0,
                0,
            ),
            ap(
                "/org/freedesktop/NetworkManager/AccessPoint/7",
                b"Alpha",
                90,
                0,
                NM_802_11_AP_SEC_KEY_MGMT_PSK,
            ),
        ];
        let known = HashSet::from(["Office".to_owned(), "Strongest".to_owned()]);

        let nets = deduplicate_access_points(
            &aps,
            Some("/org/freedesktop/NetworkManager/AccessPoint/1"),
            &known,
        );

        assert_eq!(nets.len(), 4);
        assert_eq!(nets[0].ssid, "Office");
        assert!(nets[0].connected);
        assert!(nets[0].known);
        assert_eq!(nets[0].signal, 72);
        assert_eq!(nets[0].security, WifiSecurity::Psk);

        assert_eq!(nets[1].ssid, "Strongest");
        assert!(!nets[1].connected);
        assert!(nets[1].known);
        assert_eq!(nets[1].signal, 100);
        assert_eq!(nets[1].security, WifiSecurity::Enterprise);

        assert_eq!(nets[2].ssid, "Alpha");
        assert_eq!(nets[2].signal, 90);
        assert!(!nets[2].known);

        assert_eq!(nets[3].ssid, "Cafe");
        assert_eq!(nets[3].signal, 90);
        assert_eq!(nets[3].security, WifiSecurity::Open);
    }

    #[test]
    fn deduplicate_access_points_ignores_root_active_path() {
        let aps = vec![ap("/", b"Phantom", 60, 0, 0)];
        let nets = deduplicate_access_points(&aps, Some("/"), &HashSet::new());
        assert_eq!(nets.len(), 1);
        assert!(!nets[0].connected);
    }
}
