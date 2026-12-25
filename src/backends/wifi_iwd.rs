//! Wi-Fi through `iwd` (`net.connman.iwd`) on the system D-Bus.
//!
//! `iwd` announces every change with a signal, so nothing is polled. After a signal that matters,
//! the whole state is read again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::StreamExt;
use tokio::sync::{Notify, mpsc, oneshot};
use zbus::fdo::ManagedObjects;
use zbus::{Connection, DBusError, ObjectPath, OwnedObjectPath, Variant, interface};

use super::dbus::{
    InterfacesAdded, InterfacesRemoved, NameOwnerChanged, OBJECT_MANAGER_IFACE, PROPERTIES_IFACE,
    PropertiesChanged, Service, SystemBus, error_name, is_not_running, property,
};
use super::{
    BackendError, BackendEvent, Failure, FailureArea, WifiNetwork, WifiSecurity, WifiState,
    sort_networks,
};

const IWD_SERVICE: &str = "net.connman.iwd";
const IWD_ROOT_PATH: &str = "/";
const AGENT_MANAGER_PATH: &str = "/net/connman/iwd";
const AGENT_MANAGER_IFACE: &str = "net.connman.iwd.AgentManager";
const DEVICE_IFACE: &str = "net.connman.iwd.Device";
const STATION_IFACE: &str = "net.connman.iwd.Station";
const NETWORK_IFACE: &str = "net.connman.iwd.Network";
const AGENT_PATH: &str = "/org/labbar/iwd/agent";

const MIN_SIGNAL_DBM_X100: i32 = -9000;
const MAX_SIGNAL_DBM_X100: i32 = -3000;

/// Answer to `iwd` when there is no password to give it.
#[derive(Debug, DBusError)]
#[zbus(prefix = "net.connman.iwd.Agent.Error")]
enum IwdAgentError {
    Canceled(String),
}

/// `net.connman.iwd.Agent`, which `iwd` asks for the password of a new network.
struct IwdAgent {
    conn: Connection,
    events: mpsc::UnboundedSender<BackendEvent>,
    canceled: Notify,
}

#[interface(name = "net.connman.iwd.Agent")]
impl IwdAgent {
    fn release(&self) {
        log::debug!("iwd released the password agent");
    }

    fn cancel(&self, reason: &str) {
        log::info!("iwd canceled its password request: {reason}");
        self.canceled.notify_waiters();
        if reason == "timed-out" {
            let _ = self.events.send(BackendEvent::Failed(Failure {
                area: FailureArea::Wifi,
                summary: "Wi-Fi password not sent".into(),
                reason: "iwd stopped waiting for it".into(),
            }));
        }
    }

    async fn request_passphrase(&self, network: OwnedObjectPath) -> Result<String, IwdAgentError> {
        let canceled = self.canceled.notified();
        let (reply, answer) = oneshot::channel();
        let _ = self.events.send(BackendEvent::PasswordNeeded {
            ssid: network_name(&self.conn, &network).await,
            reply,
        });
        // Dropping `answer` closes the prompt.
        let password = tokio::select! {
            answer = answer => answer.ok().flatten(),
            () = canceled => None,
        };
        password.ok_or_else(|| IwdAgentError::Canceled("no password given".into()))
    }
}

async fn network_name(conn: &Connection, network: &str) -> String {
    let result: zbus::Result<zbus::OwnedVariant> = iwd(conn)
        .call(network, PROPERTIES_IFACE, "Get", &(NETWORK_IFACE, "Name"))
        .await;
    match result.and_then(String::try_from) {
        Ok(name) => name,
        Err(err) => {
            log::warn!("failed to read the name of {network}: {err}");
            "Wi-Fi".into()
        }
    }
}

struct Shared {
    bus: SystemBus,
    events: mpsc::UnboundedSender<BackendEvent>,
    /// The station-mode device labbar controls. `iwd` puts `Device` and `Station` on one object.
    device: Mutex<Option<OwnedObjectPath>>,
    /// Signaled when the state has to be read again. Several signals can share one read.
    stale: Notify,
}

#[derive(Clone)]
pub struct IwdWifi(Arc<Shared>);

impl IwdWifi {
    /// Starts watching `iwd` in the background. It may be started or restarted at any time.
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
                log::warn!("stopped watching iwd: {err}");
                watcher.publish(WifiState::default());
            }
        });
        wifi
    }

    pub async fn set_powered(&self, powered: bool) -> Result<(), BackendError> {
        let device = self.require_device()?;
        iwd(self.0.bus.get().await?)
            .set_property(&device, DEVICE_IFACE, "Powered", Variant::from(powered))
            .await?;
        Ok(())
    }

    pub async fn scan(&self) -> Result<(), BackendError> {
        match self.call_station("Scan").await {
            Err(BackendError::Dbus(err))
                if error_name(&err) == Some("net.connman.iwd.InProgress") =>
            {
                Ok(())
            }
            result => result,
        }
    }

    pub async fn connect(&self, network_id: &str) -> Result<(), BackendError> {
        let conn = self.0.bus.get().await?;
        register_agent(conn).await;
        iwd(conn)
            .call(network_id, NETWORK_IFACE, "Connect", &())
            .await
            .map_err(connect_error)
    }

    pub async fn disconnect(&self) -> Result<(), BackendError> {
        self.call_station("Disconnect").await
    }

    async fn call_station(&self, method: &str) -> Result<(), BackendError> {
        let device = self.require_device()?;
        iwd(self.0.bus.get().await?)
            .call::<_, ()>(&device, STATION_IFACE, method, &())
            .await?;
        Ok(())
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
        let conn = self.0.bus.get().await?;
        let agent = IwdAgent {
            conn: conn.clone(),
            events: self.0.events.clone(),
            canceled: Notify::new(),
        };
        conn.object_server().at(AGENT_PATH, agent).await?;

        // Subscribe before the first read, so that no change is missed in between.
        let iwd = iwd(conn);
        let mut owners = iwd.owner_changes().await?;
        let mut added = iwd.signals(OBJECT_MANAGER_IFACE, "InterfacesAdded").await?;
        let mut removed = iwd
            .signals(OBJECT_MANAGER_IFACE, "InterfacesRemoved")
            .await?;
        let mut changed = iwd.signals(PROPERTIES_IFACE, "PropertiesChanged").await?;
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
                    Some(Ok(message)) = added.next() => message
                        .body()
                        .deserialize::<InterfacesAdded>()
                        .is_ok_and(|(_, added)| added.keys().any(|name| is_relevant(name))),
                    Some(Ok(message)) = removed.next() => message
                        .body()
                        .deserialize::<InterfacesRemoved>()
                        .is_ok_and(|(_, removed)| removed.iter().any(|name| is_relevant(name))),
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
                self.publish(self.read_state(iwd).await.unwrap_or_else(|err| {
                    if is_not_running(&err) {
                        log::debug!("iwd is not running");
                    } else {
                        log::warn!("failed to read the Wi-Fi state from iwd: {err}");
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

    async fn read_state(&self, iwd: Service<'_>) -> zbus::Result<WifiState> {
        let objects = iwd.objects(IWD_ROOT_PATH).await?;
        let device = find_station_device(&objects, self.device().as_ref());
        self.device().clone_from(&device);
        let Some(device) = device else {
            return Ok(WifiState::default());
        };

        // A device that is powered off has no `Station`, and so no networks to ask for.
        let ordered = if objects[&device].contains_key(STATION_IFACE) {
            iwd.call(&device, STATION_IFACE, "GetOrderedNetworks", &())
                .await
                .unwrap_or_else(|err| {
                    log::debug!("iwd did not list its networks: {err}");
                    Vec::new()
                })
        } else {
            Vec::new()
        };
        Ok(build_state(&objects, &device, &ordered))
    }
}

fn iwd(conn: &Connection) -> Service<'_> {
    Service {
        conn,
        name: IWD_SERVICE,
    }
}

/// Offers labbar as the one to ask for passwords. `iwd` forgets it when either side restarts.
async fn register_agent(conn: &Connection) {
    let agent = ObjectPath::from_static_str_unchecked(AGENT_PATH);
    let result: zbus::Result<()> = iwd(conn)
        .call(
            AGENT_MANAGER_PATH,
            AGENT_MANAGER_IFACE,
            "RegisterAgent",
            &(agent,),
        )
        .await;
    if let Err(err) = result
        && error_name(&err) != Some("net.connman.iwd.AlreadyExists")
    {
        log::warn!("iwd cannot ask labbar for passwords: {err}");
    }
}

fn connect_error(err: zbus::Error) -> BackendError {
    match error_name(&err) {
        // The user closed the password prompt, or started another connection.
        Some("net.connman.iwd.Aborted") => BackendError::Canceled,
        Some("net.connman.iwd.Failed") => {
            BackendError::Failed("Wrong password, or no answer from the network".into())
        }
        Some("net.connman.iwd.NotConfigured") => {
            BackendError::Failed("Needs a profile in /var/lib/iwd first".into())
        }
        _ => err.into(),
    }
}

fn is_relevant(interface: &str) -> bool {
    matches!(interface, DEVICE_IFACE | STATION_IFACE | NETWORK_IFACE)
}

fn is_relevant_change((interface, changed, invalidated): PropertiesChanged) -> bool {
    let relevant: &[&str] = match interface.as_str() {
        DEVICE_IFACE => &["Mode", "Powered"],
        STATION_IFACE => &["Scanning", "State", "ConnectedNetwork"],
        NETWORK_IFACE => &["KnownNetwork"],
        _ => &[],
    };
    changed
        .keys()
        .chain(&invalidated)
        .any(|name| relevant.contains(&name.as_str()))
}

/// Selects the station-mode device labbar controls.
///
/// `iwd` drops the `Station` interface while a device is powered off, so a device counts by its
/// `Mode` alone; otherwise switching Wi-Fi off would leave nothing to switch back on. Keeps
/// `current` while it is still a station-mode device, then prefers a device that is powered on.
fn find_station_device(
    objects: &ManagedObjects,
    current: Option<&OwnedObjectPath>,
) -> Option<OwnedObjectPath> {
    objects
        .iter()
        .filter(|(_, interfaces)| {
            interfaces
                .get(DEVICE_IFACE)
                .is_some_and(|device| property(device, "Mode") == Some("station"))
        })
        .min_by_key(|(path, interfaces)| {
            (
                current != Some(path),
                !interfaces.contains_key(STATION_IFACE),
                path.as_str(),
            )
        })
        .map(|(path, _)| path.clone())
}

/// Puts the state together from all `iwd` objects and the networks in range of `device`.
fn build_state(
    objects: &ManagedObjects,
    device: &OwnedObjectPath,
    ordered: &[(OwnedObjectPath, i16)],
) -> WifiState {
    let interfaces = &objects[device];
    let powered = property(&interfaces[DEVICE_IFACE], "Powered").unwrap_or(false);
    let station = interfaces.get(STATION_IFACE).filter(|_| powered);
    let connected: Option<ObjectPath> =
        station.and_then(|station| property(station, "ConnectedNetwork"));

    let network = |path: &ObjectPath, raw_signal| {
        let properties = objects.get(path)?.get(NETWORK_IFACE)?;
        Some(WifiNetwork {
            id: path.to_string(),
            ssid: property(properties, "Name").unwrap_or_default(),
            security: parse_iwd_security(property(properties, "Type").unwrap_or_default()),
            signal: iwd_signal_to_percent(raw_signal),
            connected: connected.as_ref() == Some(path),
            known: properties.contains_key("KnownNetwork"),
        })
    };
    let networks = ordered
        .iter()
        .filter_map(|(path, raw_signal)| network(path, *raw_signal))
        .collect();
    // A hidden network can be connected without being listed.
    let connected_network = connected
        .as_ref()
        .and_then(|path| network(path, i16::MIN))
        .filter(|network| !network.ssid.is_empty());

    WifiState {
        available: true,
        powered,
        scanning: station
            .and_then(|station| property(station, "Scanning"))
            .unwrap_or(false),
        connected_ssid: connected_network.map(|network| network.ssid),
        networks: normalize_networks(networks),
    }
}

/// Converts an `iwd` signal strength (hundredths of dBm, e.g. `-5500` for `-55 dBm`)
/// linearly into a percentage in `0..=100` across `[-90 dBm, -30 dBm]`.
pub fn iwd_signal_to_percent(raw_dbm_x100: i16) -> u8 {
    let clamped = i32::from(raw_dbm_x100).clamp(MIN_SIGNAL_DBM_X100, MAX_SIGNAL_DBM_X100);
    // Range width is 6000; adding half of 60 rounds to the nearest integer percent.
    (((clamped - MIN_SIGNAL_DBM_X100) + 30) / 60) as u8
}

/// Maps an `iwd` `Network.Type` string to [`WifiSecurity`].
/// Unknown or legacy encrypted types fall back to [`WifiSecurity::Psk`] so the UI keeps a lock icon.
pub fn parse_iwd_security(network_type: &str) -> WifiSecurity {
    match network_type {
        "open" => WifiSecurity::Open,
        "psk" => WifiSecurity::Psk,
        "8021x" => WifiSecurity::Enterprise,
        _ => WifiSecurity::Psk,
    }
}

/// Filters empty/whitespace-only SSIDs, deduplicates entries sharing an SSID (preferring connected,
/// then stronger signal, then known networks), and orders connected first, then strongest signal.
pub fn normalize_networks(raw: Vec<WifiNetwork>) -> Vec<WifiNetwork> {
    let mut by_ssid: HashMap<String, WifiNetwork> = HashMap::new();

    for net in raw {
        if net.ssid.trim().is_empty() {
            continue;
        }
        match by_ssid.get(&net.ssid) {
            Some(existing) if !should_replace_network(existing, &net) => {}
            _ => {
                by_ssid.insert(net.ssid.clone(), net);
            }
        }
    }

    let mut result: Vec<WifiNetwork> = by_ssid.into_values().collect();
    sort_networks(&mut result);
    result
}

fn should_replace_network(existing: &WifiNetwork, candidate: &WifiNetwork) -> bool {
    (candidate.connected, candidate.signal, candidate.known)
        > (existing.connected, existing.signal, existing.known)
}

#[cfg(test)]
mod tests {
    use zbus::names::InterfaceName;

    use super::*;

    fn make_net(
        id: &str,
        ssid: &str,
        security: WifiSecurity,
        signal: u8,
        connected: bool,
        known: bool,
    ) -> WifiNetwork {
        WifiNetwork {
            id: id.into(),
            ssid: ssid.into(),
            security,
            signal,
            connected,
            known,
        }
    }

    #[test]
    fn iwd_signal_to_percent_maps_and_clamps() {
        assert_eq!(iwd_signal_to_percent(-3000), 100);
        assert_eq!(iwd_signal_to_percent(-6000), 50);
        assert_eq!(iwd_signal_to_percent(-9000), 0);
        assert_eq!(iwd_signal_to_percent(-1000), 100);
        assert_eq!(iwd_signal_to_percent(-11000), 0);
        assert_eq!(iwd_signal_to_percent(-5500), 58);
        assert_eq!(iwd_signal_to_percent(i16::MIN), 0);
        assert_eq!(iwd_signal_to_percent(i16::MAX), 100);
    }

    #[test]
    fn parse_iwd_security_maps_known_and_unknown_types() {
        assert_eq!(parse_iwd_security("open"), WifiSecurity::Open);
        assert_eq!(parse_iwd_security("psk"), WifiSecurity::Psk);
        assert_eq!(parse_iwd_security("8021x"), WifiSecurity::Enterprise);
        assert_eq!(parse_iwd_security("wep"), WifiSecurity::Psk);
        assert_eq!(parse_iwd_security(""), WifiSecurity::Psk);
        assert_eq!(parse_iwd_security("unknown"), WifiSecurity::Psk);
    }

    #[test]
    fn normalize_networks_filters_deduplicates_and_orders() {
        let input = vec![
            make_net("/n/hidden", "", WifiSecurity::Open, 99, false, false),
            make_net("/n/blank", "   ", WifiSecurity::Psk, 90, false, false),
            make_net("/n/cafe-weak", "Cafe", WifiSecurity::Open, 30, false, false),
            make_net(
                "/n/cafe-strong",
                "Cafe",
                WifiSecurity::Open,
                75,
                false,
                false,
            ),
            make_net(
                "/n/office",
                "Office",
                WifiSecurity::Enterprise,
                65,
                false,
                true,
            ),
            make_net("/n/home-strong", "Home", WifiSecurity::Psk, 88, false, true),
            make_net("/n/home-conn", "Home", WifiSecurity::Psk, 42, true, true),
            make_net("/n/alpha", "Alpha", WifiSecurity::Psk, 65, false, false),
        ];

        let out = normalize_networks(input);
        assert_eq!(
            out,
            vec![
                make_net("/n/home-conn", "Home", WifiSecurity::Psk, 42, true, true),
                make_net(
                    "/n/cafe-strong",
                    "Cafe",
                    WifiSecurity::Open,
                    75,
                    false,
                    false
                ),
                make_net("/n/alpha", "Alpha", WifiSecurity::Psk, 65, false, false),
                make_net(
                    "/n/office",
                    "Office",
                    WifiSecurity::Enterprise,
                    65,
                    false,
                    true
                ),
            ]
        );
    }

    #[test]
    fn normalize_networks_prefers_known_on_equal_signal_and_connection() {
        let input = vec![
            make_net("/n/a", "Guest", WifiSecurity::Psk, 55, false, false),
            make_net("/n/b", "Guest", WifiSecurity::Psk, 55, false, true),
        ];

        let out = normalize_networks(input);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "/n/b");
        assert!(out[0].known);
    }

    /// Builds a managed device object, with a `Station` interface only while powered (as `iwd` does).
    fn add_device(objects: &mut ManagedObjects, path: &str, mode: &str, powered: bool) {
        let device = [
            ("Mode", Variant::from(mode)),
            ("Powered", Variant::from(powered)),
        ];
        add_object(objects, path, DEVICE_IFACE, device);
        let station = [("Scanning", Variant::from(false))];
        if powered && mode == "station" {
            add_object(objects, path, STATION_IFACE, station);
        } else if let Some(interfaces) = objects.get_mut(&path_of(path)) {
            interfaces.remove(STATION_IFACE);
        }
    }

    fn add_object<const N: usize>(
        objects: &mut ManagedObjects,
        path: &str,
        interface: &'static str,
        properties: [(&str, Variant<'_>); N],
    ) {
        let properties = properties
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.try_into_owned().unwrap()))
            .collect();
        objects.entry(path_of(path)).or_default().insert(
            InterfaceName::from_static_str(interface).unwrap().into(),
            properties,
        );
    }

    fn path_of(path: &str) -> OwnedObjectPath {
        OwnedObjectPath::try_from(path).unwrap()
    }

    fn found_device(objects: &ManagedObjects, current: Option<&str>) -> Option<String> {
        find_station_device(objects, current.map(path_of).as_ref()).map(|path| path.to_string())
    }

    #[test]
    fn find_station_device_keeps_powered_off_device() {
        let mut objects = ManagedObjects::new();
        add_device(&mut objects, "/phy0/ap", "ap", true);
        assert_eq!(found_device(&objects, None), None);

        add_device(&mut objects, "/phy0/wlan0", "station", false);
        assert_eq!(found_device(&objects, None).as_deref(), Some("/phy0/wlan0"));
    }

    #[test]
    fn find_station_device_prefers_current_then_powered_device() {
        let mut objects = ManagedObjects::new();
        add_device(&mut objects, "/phy0/wlan0", "station", false);
        add_device(&mut objects, "/phy1/wlan1", "station", true);
        let current = Some("/phy1/wlan1");
        assert_eq!(found_device(&objects, None).as_deref(), current);

        // Switching the selected device off must not jump to another one.
        add_device(&mut objects, "/phy0/wlan0", "station", true);
        add_device(&mut objects, "/phy1/wlan1", "station", false);
        assert_eq!(found_device(&objects, current).as_deref(), current);

        // Once it leaves station mode, the other device takes over.
        add_device(&mut objects, "/phy1/wlan1", "ap", true);
        assert_eq!(
            found_device(&objects, current).as_deref(),
            Some("/phy0/wlan0")
        );
    }

    #[test]
    fn build_state_reads_networks_and_a_hidden_connection() {
        let mut objects = ManagedObjects::new();
        add_device(&mut objects, "/wlan0", "station", true);
        let known = [
            ("Name", Variant::from("Home")),
            ("Type", Variant::from("psk")),
            ("KnownNetwork", Variant::from("/home_psk")),
        ];
        let hidden = [
            ("Name", Variant::from("Hidden")),
            ("Type", Variant::from("8021x")),
        ];
        add_object(&mut objects, "/wlan0/home", NETWORK_IFACE, known);
        add_object(&mut objects, "/wlan0/hidden", NETWORK_IFACE, hidden);
        let device = path_of("/wlan0");
        let ordered = [(path_of("/wlan0/home"), -6000), (path_of("/gone"), -5000)];

        let mut home = make_net("/wlan0/home", "Home", WifiSecurity::Psk, 50, false, true);
        let state = build_state(&objects, &device, &ordered);
        assert!(state.available && state.powered && !state.scanning);
        assert_eq!(state.connected_ssid, None);
        assert_eq!(state.networks, [home.clone()]);

        let connect = |objects: &mut ManagedObjects, path| {
            let network = Variant::from(path_of(path));
            add_object(
                objects,
                "/wlan0",
                STATION_IFACE,
                [("ConnectedNetwork", network)],
            );
        };
        connect(&mut objects, "/wlan0/home");
        home.connected = true;
        let state = build_state(&objects, &device, &ordered);
        assert_eq!(state.connected_ssid.as_deref(), Some("Home"));
        assert_eq!(state.networks, [home]);

        connect(&mut objects, "/wlan0/hidden");
        let state = build_state(&objects, &device, &ordered);
        assert_eq!(state.connected_ssid.as_deref(), Some("Hidden"));

        add_device(&mut objects, "/wlan0", "station", false);
        let state = build_state(&objects, &device, &[]);
        assert!(state.available && !state.powered);
        assert_eq!(state.connected_ssid, None);
    }
}
