//! Wi-Fi through NetworkManager on the system D-Bus, for running labbar on Fedora.
//!
//! Only built with the `fedora-test` feature. Alpine uses [`wifi_iwd`](super) instead, and this
//! file can be deleted once labbar no longer runs on Fedora.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::{Notify, mpsc, oneshot};
use zbus::fdo::ManagedObjects;
use zbus::{MessageStream, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

use super::dbus::{
    NameOwnerChanged, PROPERTIES_IFACE, Properties, PropertiesChanged, Service, SystemBus,
    error_name, is_not_running, property,
};
use super::{BackendError, BackendEvent, WifiNetwork, WifiSecurity, WifiState, sort_networks};

const NM_SERVICE: &str = "org.freedesktop.NetworkManager";
const NM_ROOT_PATH: &str = "/org/freedesktop";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_IFACE: &str = "org.freedesktop.NetworkManager";
const DEVICE_IFACE: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS_IFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const ACCESS_POINT_IFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";
const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const SETTINGS_IFACE: &str = "org.freedesktop.NetworkManager.Settings";
const PROFILE_IFACE: &str = "org.freedesktop.NetworkManager.Settings.Connection";

// Values from `nm-dbus-interface.h`.
const STATE_PREPARE: u32 = 40;
const STATE_ACTIVATED: u32 = 100;
const STATE_FAILED: u32 = 120;
const REASON_IP_CONFIG_UNAVAILABLE: u32 = 5;
const REASON_NO_SECRETS: u32 = 7;
const REASON_SUPPLICANT_TIMEOUT: u32 = 11;
const REASON_DHCP_START_FAILED: u32 = 15;
const REASON_DHCP_FAILED: u32 = 17;
const REASON_SSID_NOT_FOUND: u32 = 53;
const AP_FLAG_PRIVACY: u32 = 0x1;
const AP_KEY_MGMT_PSK: u32 = 0x100;
const AP_KEY_MGMT_802_1X: u32 = 0x200;
const AP_KEY_MGMT_SAE: u32 = 0x400;
const AP_KEY_MGMT_OWE: u32 = 0x800;
const AP_KEY_MGMT_EAP_SUITE_B_192: u32 = 0x2000;

/// Error when the last scan was only moments ago.
const SCAN_TOO_SOON: &str = "org.freedesktop.NetworkManager.Device.NotAllowed";

/// Longer than NetworkManager's own limits for joining a network and getting an address.
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(90);

/// Connection profile as NetworkManager's settings: section, then key, then value.
type Profile<'a> = HashMap<&'static str, HashMap<&'static str, Variant<'a>>>;

struct Shared {
    bus: SystemBus,
    events: mpsc::UnboundedSender<BackendEvent>,
    /// The Wi-Fi device labbar controls.
    device: Mutex<Option<OwnedObjectPath>>,
    /// Signaled when the state has to be read again. Several signals can share one read.
    stale: Notify,
}

#[derive(Clone)]
pub struct NmWifi(Arc<Shared>);

impl NmWifi {
    /// Starts watching NetworkManager in the background. It may be started or restarted at any
    /// time, and the Wi-Fi device may appear later.
    pub fn spawn(bus: SystemBus, events: mpsc::UnboundedSender<BackendEvent>) -> Self {
        let wifi = Self(Arc::new(Shared {
            bus,
            events,
            device: Mutex::new(None),
            stale: Notify::new(),
        }));
        let watcher = wifi.clone();
        tokio::spawn(async move {
            if let Err(err) = watcher.watch().await {
                log::warn!("stopped watching NetworkManager: {err}");
                watcher.publish(WifiState::default());
            }
        });
        wifi
    }

    pub async fn set_powered(&self, powered: bool) -> Result<(), BackendError> {
        self.service()
            .await?
            .set_property(NM_PATH, NM_IFACE, "WirelessEnabled", Variant::from(powered))
            .await?;
        Ok(())
    }

    pub async fn scan(&self) -> Result<(), BackendError> {
        let device = self.require_device()?;
        let options = HashMap::<&str, Variant>::new();
        let result: zbus::Result<()> = self
            .service()
            .await?
            .call(&device, WIRELESS_IFACE, "RequestScan", &options)
            .await;
        match result {
            // It has just scanned, so the list is up to date.
            Err(err) if error_name(&err) == Some(SCAN_TOO_SOON) => Ok(()),
            result => Ok(result?),
        }
    }

    /// Connects to a network by its SSID, and waits until that has worked or failed.
    pub async fn connect(&self, ssid: &str) -> Result<(), BackendError> {
        let nm = self.service().await?;
        let device = self.require_device()?;
        let access_point = access_points(&nm.objects(NM_ROOT_PATH).await?, &device)
            .into_iter()
            .filter(|ap| ap.ssid == ssid)
            .max_by_key(|ap| ap.signal)
            .ok_or_else(|| BackendError::Failed("The network is out of range".into()))?;

        if let Some(profile) = saved_profiles(nm).await?.get(ssid) {
            let mut states = nm.signals(DEVICE_IFACE, "StateChanged").await?;
            let target = (profile, &device, &access_point.path);
            nm.call::<_, OwnedObjectPath>(NM_PATH, NM_IFACE, "ActivateConnection", &target)
                .await?;
            return wait_until_active(&mut states, &device).await;
        }

        let password = match access_point.security() {
            WifiSecurity::Open => None,
            WifiSecurity::Psk => Some(self.ask_password(ssid).await?),
            WifiSecurity::Enterprise => {
                return Err(BackendError::Failed("Set it up with nmtui first".into()));
            }
        };
        let profile = new_profile(ssid, access_point.key_mgmt, password.as_deref());
        let mut states = nm.signals(DEVICE_IFACE, "StateChanged").await?;
        let target = (profile, &device, &access_point.path);
        let (profile, _): (OwnedObjectPath, OwnedObjectPath) = nm
            .call(NM_PATH, NM_IFACE, "AddAndActivateConnection", &target)
            .await?;
        let result = wait_until_active(&mut states, &device).await;
        if result.is_err() {
            // A saved profile is used without asking, so a wrong password must not stay in one.
            nm.call::<_, ()>(&profile, PROFILE_IFACE, "Delete", &())
                .await?;
        }
        result
    }

    pub async fn disconnect(&self) -> Result<(), BackendError> {
        let device = self.require_device()?;
        self.service()
            .await?
            .call::<_, ()>(&device, DEVICE_IFACE, "Disconnect", &())
            .await?;
        Ok(())
    }

    async fn ask_password(&self, ssid: &str) -> Result<String, BackendError> {
        let (reply, answer) = oneshot::channel();
        let _ = self.0.events.send(BackendEvent::PasswordNeeded {
            ssid: ssid.to_owned(),
            reply,
        });
        answer.await.ok().flatten().ok_or(BackendError::Canceled)
    }

    async fn service(&self) -> Result<Service<'_>, BackendError> {
        Ok(Service {
            conn: self.0.bus.get().await?,
            name: NM_SERVICE,
        })
    }

    fn device(&self) -> MutexGuard<'_, Option<OwnedObjectPath>> {
        self.0.device.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn require_device(&self) -> Result<OwnedObjectPath, BackendError> {
        self.device()
            .clone()
            .ok_or_else(|| BackendError::Unavailable("No Wi-Fi device found".into()))
    }

    /// Keeps the state up to date until the bus connection is lost.
    async fn watch(&self) -> Result<(), BackendError> {
        let nm = self.service().await?;
        // Subscribe before the first read, so that no change is missed in between.
        let mut owners = nm.owner_changes().await?;
        let mut added = nm.signals(NM_IFACE, "DeviceAdded").await?;
        let mut removed = nm.signals(NM_IFACE, "DeviceRemoved").await?;
        let mut changed = nm.signals(PROPERTIES_IFACE, "PropertiesChanged").await?;
        self.0.stale.notify_one();

        // Reading waits for replies, and signals must not pile up meanwhile, so both run at once.
        let listen = async {
            loop {
                let stale = tokio::select! {
                    Some(Ok(message)) = owners.next() => {
                        let runs = message
                            .body()
                            .deserialize::<NameOwnerChanged>()
                            .is_ok_and(|(_, _, owner)| !owner.is_empty());
                        if !runs {
                            self.publish(WifiState::default());
                        }
                        runs
                    }
                    Some(_) = added.next() => true,
                    Some(_) = removed.next() => true,
                    Some(Ok(message)) = changed.next() => message
                        .body()
                        .deserialize::<PropertiesChanged>()
                        .is_ok_and(is_relevant_change),
                    else => return,
                };
                if stale {
                    self.0.stale.notify_one();
                }
            }
        };
        let read = async {
            loop {
                self.0.stale.notified().await;
                self.publish(self.read_state(nm).await.unwrap_or_else(|err| {
                    if is_not_running(&err) {
                        log::debug!("NetworkManager is not running");
                    } else {
                        log::warn!("failed to read the Wi-Fi state from NetworkManager: {err}");
                    }
                    WifiState::default()
                }));
            }
        };
        tokio::select! {
            () = listen => Err(BackendError::Unavailable("system bus connection lost".into())),
            () = read => Ok(()),
        }
    }

    fn publish(&self, state: WifiState) {
        let _ = self.0.events.send(BackendEvent::WifiUpdated(state));
    }

    async fn read_state(&self, nm: Service<'_>) -> zbus::Result<WifiState> {
        let objects = nm.objects(NM_ROOT_PATH).await?;
        let device = objects
            .iter()
            .filter(|(_, interfaces)| interfaces.contains_key(WIRELESS_IFACE))
            .map(|(path, _)| path)
            .min_by_key(|path| path.as_str());
        *self.device() = device.cloned();
        let Some(device) = device else {
            return Ok(WifiState::default());
        };
        let known = saved_profiles(nm).await?.into_keys().collect();
        Ok(build_state(&objects, device, &known))
    }
}

fn is_relevant_change((interface, changed, invalidated): PropertiesChanged) -> bool {
    let relevant: &[&str] = match interface.as_str() {
        NM_IFACE => &["WirelessEnabled"],
        DEVICE_IFACE => &["State"],
        WIRELESS_IFACE => &["ActiveAccessPoint", "AccessPoints"],
        SETTINGS_IFACE => &["Connections"],
        _ => &[],
    };
    changed
        .keys()
        .chain(&invalidated)
        .any(|name| relevant.contains(&name.as_str()))
}

async fn wait_until_active(states: &mut MessageStream, device: &str) -> Result<(), BackendError> {
    let mut started = false;
    let outcome = async {
        while let Some(message) = states.next().await {
            let Ok(message) = message else { continue };
            if message.header().path().is_none_or(|path| path != device) {
                continue;
            }
            if let Ok((state, _old, reason)) = message.body().deserialize::<(u32, u32, u32)>()
                && let Some(outcome) = activation_outcome(&mut started, state, reason)
            {
                return outcome;
            }
        }
        Err(BackendError::Unavailable("NetworkManager is gone".into()))
    };
    tokio::time::timeout(ACTIVATION_TIMEOUT, outcome)
        .await
        .unwrap_or_else(|_| Err(BackendError::Failed("It took too long".into())))
}

/// Follows the device through its states after asking for a connection, and returns how it ended.
///
/// `started` remembers whether the new connection has begun. Before that, the device reports how
/// it leaves the previous one.
fn activation_outcome(
    started: &mut bool,
    state: u32,
    reason: u32,
) -> Option<Result<(), BackendError>> {
    match state {
        STATE_PREPARE..STATE_ACTIVATED => {
            *started = true;
            None
        }
        _ if !*started => None,
        STATE_ACTIVATED => Some(Ok(())),
        STATE_FAILED => Some(Err(BackendError::Failed(
            match reason {
                REASON_NO_SECRETS..=REASON_SUPPLICANT_TIMEOUT => {
                    "Wrong password, or no answer from the network"
                }
                REASON_IP_CONFIG_UNAVAILABLE | REASON_DHCP_START_FAILED..=REASON_DHCP_FAILED => {
                    "The network did not assign an address"
                }
                REASON_SSID_NOT_FOUND => "The network is out of range",
                _ => "NetworkManager could not connect",
            }
            .into(),
        ))),
        // The user disconnected or picked another network.
        _ => Some(Err(BackendError::Canceled)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AccessPoint {
    path: OwnedObjectPath,
    ssid: String,
    signal: u8,
    /// NetworkManager's name for how to log in, or `None` for an open network.
    key_mgmt: Option<&'static str>,
}

impl AccessPoint {
    fn security(&self) -> WifiSecurity {
        match self.key_mgmt {
            // "Enhanced Open" encrypts without a password.
            None | Some("owe") => WifiSecurity::Open,
            Some("wpa-eap") => WifiSecurity::Enterprise,
            Some(_) => WifiSecurity::Psk,
        }
    }
}

/// Lists the access points `device` sees. Hidden ones have no name and are left out.
fn access_points(objects: &ManagedObjects, device: &OwnedObjectPath) -> Vec<AccessPoint> {
    let Some(paths) = objects
        .get(device)
        .and_then(|interfaces| interfaces.get(WIRELESS_IFACE)?.get("AccessPoints"))
        .and_then(|paths| Vec::<ObjectPath>::try_from(paths.clone()).ok())
    else {
        return Vec::new();
    };
    paths
        .into_iter()
        .filter_map(|path| {
            let properties = objects.get(&path)?.get(ACCESS_POINT_IFACE)?;
            let flags = |name| property::<u32>(properties, name).unwrap_or(0);
            Some(AccessPoint {
                path: path.into(),
                ssid: decode_ssid(properties.get("Ssid")?)?,
                signal: property::<u8>(properties, "Strength")?.min(100),
                key_mgmt: key_mgmt(flags("Flags"), flags("WpaFlags") | flags("RsnFlags")),
            })
        })
        .collect()
}

/// Reads an SSID, which is a byte array. Returns `None` if there is nothing to show.
fn decode_ssid(ssid: &OwnedVariant) -> Option<String> {
    let bytes = Vec::<u8>::try_from(ssid.clone()).ok()?;
    let ssid = String::from_utf8_lossy(&bytes);
    (!ssid.trim().is_empty()).then(|| ssid.into_owned())
}

fn key_mgmt(flags: u32, security: u32) -> Option<&'static str> {
    let supports = |method| security & method != 0;
    if supports(AP_KEY_MGMT_802_1X | AP_KEY_MGMT_EAP_SUITE_B_192) {
        Some("wpa-eap")
    } else if supports(AP_KEY_MGMT_PSK) {
        // This also uses WPA3 where the network offers both.
        Some("wpa-psk")
    } else if supports(AP_KEY_MGMT_SAE) {
        Some("sae")
    } else if supports(AP_KEY_MGMT_OWE) {
        Some("owe")
    } else if flags & AP_FLAG_PRIVACY != 0 {
        Some("wpa-psk")
    } else {
        None
    }
}

fn build_state(
    objects: &ManagedObjects,
    device: &OwnedObjectPath,
    known_ssids: &HashSet<String>,
) -> WifiState {
    let get = |path: &str, interface: &str| -> Option<&Properties> {
        objects
            .get(&ObjectPath::try_from(path).ok()?)?
            .get(interface)
    };
    let powered = get(NM_PATH, NM_IFACE)
        .and_then(|nm| property(nm, "WirelessEnabled"))
        .unwrap_or(false);
    if !powered {
        return WifiState {
            available: true,
            ..WifiState::default()
        };
    }

    let is_active = get(device, DEVICE_IFACE).and_then(|device| property(device, "State"))
        == Some(STATE_ACTIVATED);
    let active: Option<ObjectPath> = get(device, WIRELESS_IFACE)
        .and_then(|device| property(device, "ActiveAccessPoint"))
        .filter(|_| is_active);

    // One network often has several access points. It is listed once, with its best signal.
    let mut by_ssid: HashMap<String, WifiNetwork> = HashMap::new();
    for ap in access_points(objects, device) {
        let connected = active
            .as_ref()
            .is_some_and(|active| ap.path.as_str() == active.as_str());
        let network = WifiNetwork {
            id: ap.ssid.clone(),
            security: ap.security(),
            signal: ap.signal,
            connected,
            known: known_ssids.contains(&ap.ssid),
            ssid: ap.ssid,
        };
        match by_ssid.get_mut(&network.ssid) {
            Some(listed) => {
                listed.connected |= connected;
                if network.signal > listed.signal {
                    listed.signal = network.signal;
                    listed.security = network.security;
                }
            }
            None => {
                by_ssid.insert(network.ssid.clone(), network);
            }
        }
    }
    let mut networks: Vec<WifiNetwork> = by_ssid.into_values().collect();
    sort_networks(&mut networks);

    WifiState {
        available: true,
        powered,
        scanning: false,
        connected_ssid: networks
            .iter()
            .find(|network| network.connected)
            .map(|network| network.ssid.clone()),
        networks,
    }
}

/// Maps the SSIDs NetworkManager has a profile for to that profile.
async fn saved_profiles(nm: Service<'_>) -> zbus::Result<HashMap<String, OwnedObjectPath>> {
    let paths: Vec<OwnedObjectPath> = nm
        .call(SETTINGS_PATH, SETTINGS_IFACE, "ListConnections", &())
        .await?;
    let mut profiles = HashMap::new();
    for path in paths {
        let settings: zbus::Result<HashMap<String, Properties>> =
            nm.call(&path, PROFILE_IFACE, "GetSettings", &()).await;
        match settings {
            Ok(settings) => {
                let wifi = settings.get("802-11-wireless");
                if let Some(ssid) = wifi.and_then(|wifi| decode_ssid(wifi.get("ssid")?)) {
                    profiles.entry(ssid).or_insert(path);
                }
            }
            // It may have been deleted in the meantime.
            Err(err) => log::debug!("skipping NetworkManager profile {path}: {err}"),
        }
    }
    Ok(profiles)
}

fn new_profile<'a>(
    ssid: &'a str,
    key_mgmt: Option<&'static str>,
    password: Option<&'a str>,
) -> Profile<'a> {
    let mut profile = HashMap::from([
        (
            "connection",
            HashMap::from([
                ("type", Variant::from("802-11-wireless")),
                ("id", Variant::from(ssid)),
            ]),
        ),
        (
            "802-11-wireless",
            HashMap::from([
                ("ssid", Variant::from(ssid.as_bytes().to_vec())),
                ("mode", Variant::from("infrastructure")),
            ]),
        ),
    ]);
    if let Some(key_mgmt) = key_mgmt {
        let mut security = HashMap::from([("key-mgmt", Variant::from(key_mgmt))]);
        if let Some(password) = password {
            security.insert("psk", Variant::from(password));
        }
        profile.insert("802-11-wireless-security", security);
    }
    profile
}

#[cfg(test)]
mod tests {
    use zbus::names::InterfaceName;

    use super::*;

    const DEVICE: &str = "/org/freedesktop/NetworkManager/Devices/2";

    fn path(path: &str) -> OwnedObjectPath {
        OwnedObjectPath::try_from(path).unwrap()
    }

    fn add<const N: usize>(
        objects: &mut ManagedObjects,
        object: &str,
        interface: &'static str,
        properties: [(&str, Variant<'_>); N],
    ) {
        let interfaces = objects.entry(path(object)).or_default();
        let entry = interfaces
            .entry(InterfaceName::from_static_str(interface).unwrap().into())
            .or_default();
        for (name, value) in properties {
            entry.insert(name.to_owned(), value.try_into_owned().unwrap());
        }
    }

    /// A powered device that sees `aps`: SSID, signal, and supported login methods.
    fn device_with(aps: &[(&[u8], u8, u32)]) -> ManagedObjects {
        let mut objects = ManagedObjects::new();
        let on = [("WirelessEnabled", Variant::from(true))];
        add(&mut objects, NM_PATH, NM_IFACE, on);
        for (index, (ssid, strength, methods)) in aps.iter().enumerate() {
            let properties = [
                ("Ssid", Variant::from(ssid.to_vec())),
                ("Strength", Variant::from(*strength)),
                ("Flags", Variant::from(0u32)),
                ("WpaFlags", Variant::from(0u32)),
                ("RsnFlags", Variant::from(*methods)),
            ];
            add(
                &mut objects,
                &format!("/ap/{index}"),
                ACCESS_POINT_IFACE,
                properties,
            );
        }
        let paths: Vec<ObjectPath> = (0..aps.len())
            .map(|index| ObjectPath::try_from(format!("/ap/{index}")).unwrap())
            .collect();
        let seen = [("AccessPoints", Variant::from(paths))];
        add(&mut objects, DEVICE, WIRELESS_IFACE, seen);
        objects
    }

    fn connect_to(objects: &mut ManagedObjects, ap: &str, state: u32) {
        add(
            objects,
            DEVICE,
            DEVICE_IFACE,
            [("State", Variant::from(state))],
        );
        let active = [(
            "ActiveAccessPoint",
            Variant::from(ObjectPath::try_from(ap).unwrap()),
        )];
        add(objects, DEVICE, WIRELESS_IFACE, active);
    }

    #[test]
    fn networks_are_listed_once_connected_first_then_by_signal() {
        let mut objects = device_with(&[
            (b"Cafe", 40, 0),
            (b"Home", 30, AP_KEY_MGMT_PSK),
            (b"Cafe", 85, 0),
            (b"Home", 90, AP_KEY_MGMT_SAE),
            (b"Office", 60, AP_KEY_MGMT_802_1X),
            (b"", 99, 0),
            (b" \t", 99, 0),
            (b"Caf\xff", 10, 0),
        ]);
        connect_to(&mut objects, "/ap/1", STATE_ACTIVATED);
        let known = HashSet::from(["Office".to_owned()]);

        let state = build_state(&objects, &path(DEVICE), &known);
        assert!(state.available && state.powered);
        assert_eq!(state.connected_ssid.as_deref(), Some("Home"));
        let listed: Vec<_> = state
            .networks
            .iter()
            .map(|net| (net.ssid.as_str(), net.signal, net.connected, net.known))
            .collect();
        assert_eq!(
            listed,
            [
                ("Home", 90, true, false),
                ("Cafe", 85, false, false),
                ("Office", 60, false, true),
                ("Caf\u{FFFD}", 10, false, false),
            ]
        );

        // The device already names the access point while it is still connecting.
        connect_to(&mut objects, "/ap/1", STATE_PREPARE);
        assert_eq!(
            build_state(&objects, &path(DEVICE), &known).connected_ssid,
            None
        );

        let off = [("WirelessEnabled", Variant::from(false))];
        add(&mut objects, NM_PATH, NM_IFACE, off);
        let state = build_state(&objects, &path(DEVICE), &known);
        assert!(state.available && !state.powered && state.networks.is_empty());
    }

    #[test]
    fn login_method_follows_what_the_access_point_supports() {
        assert_eq!(key_mgmt(0, 0), None);
        assert_eq!(key_mgmt(AP_FLAG_PRIVACY, 0), Some("wpa-psk"));
        assert_eq!(key_mgmt(1, AP_KEY_MGMT_PSK), Some("wpa-psk"));
        assert_eq!(key_mgmt(1, AP_KEY_MGMT_SAE), Some("sae"));
        assert_eq!(
            key_mgmt(1, AP_KEY_MGMT_SAE | AP_KEY_MGMT_PSK),
            Some("wpa-psk")
        );
        assert_eq!(key_mgmt(1, AP_KEY_MGMT_OWE), Some("owe"));
        assert_eq!(key_mgmt(1, AP_KEY_MGMT_802_1X), Some("wpa-eap"));
        assert_eq!(key_mgmt(1, AP_KEY_MGMT_EAP_SUITE_B_192), Some("wpa-eap"));
    }

    #[test]
    fn new_profile_holds_the_login_method_and_password() {
        let open = new_profile("Cafe", None, None);
        assert!(!open.contains_key("802-11-wireless-security"));
        assert_eq!(open["connection"]["id"], Variant::from("Cafe"));
        assert_eq!(
            open["802-11-wireless"]["ssid"],
            Variant::from(b"Cafe".to_vec())
        );

        let secured = &new_profile("Home", Some("sae"), Some("hunter22"));
        let security = &secured["802-11-wireless-security"];
        assert_eq!(security["key-mgmt"], Variant::from("sae"));
        assert_eq!(security["psk"], Variant::from("hunter22"));
    }

    /// Runs `(state, reason)` pairs through [`activation_outcome`] until one ends the attempt.
    fn outcome(states: &[(u32, u32)]) -> Option<Result<(), String>> {
        let mut started = false;
        states.iter().find_map(|&(state, reason)| {
            let outcome = activation_outcome(&mut started, state, reason)?;
            Some(outcome.map_err(|err| err.to_string()))
        })
    }

    #[test]
    fn activation_outcome_ignores_how_the_previous_connection_ends() {
        // Leaving another network (110, 30), then joining the new one.
        let joined = [
            (110, 60),
            (30, 60),
            (40, 0),
            (50, 0),
            (60, 0),
            (70, 0),
            (100, 0),
        ];
        assert_eq!(outcome(&joined), Some(Ok(())));
        assert_eq!(outcome(&joined[..6]), None);

        let wrong_password = [(40, 0), (50, 0), (60, 0), (120, REASON_NO_SECRETS)];
        assert!(matches!(outcome(&wrong_password), Some(Err(text)) if text.contains("password")));
        let no_address = [(40, 0), (70, 0), (120, REASON_IP_CONFIG_UNAVAILABLE)];
        assert!(matches!(outcome(&no_address), Some(Err(text)) if text.contains("address")));

        let replaced = [(40, 0), (50, 0), (110, 60)];
        let canceled = BackendError::Canceled.to_string();
        assert_eq!(outcome(&replaced), Some(Err(canceled)));
    }
}
