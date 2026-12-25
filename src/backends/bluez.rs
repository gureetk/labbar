//! Bluetooth through BlueZ (`org.bluez`) on the system D-Bus.
//!
//! BlueZ announces every change with a signal, so nothing is polled. The signals keep a copy of
//! its objects up to date.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use zbus::fdo::ManagedObjects;
use zbus::{DBusError, Message, ObjectPath, Variant};

use super::dbus::{
    InterfacesAdded, InterfacesRemoved, NameOwnerChanged, OBJECT_MANAGER_IFACE, PROPERTIES_IFACE,
    Properties, PropertiesChanged, Service, SystemBus, error_name, is_not_running, property,
};
use super::{BackendError, BackendEvent, BluetoothDevice, BluetoothState};

const BLUEZ_SERVICE: &str = "org.bluez";
const BLUEZ_ROOT_PATH: &str = "/";
const BLUEZ_MANAGER_PATH: &str = "/org/bluez";
const ADAPTER_IFACE: &str = "org.bluez.Adapter1";
const DEVICE_IFACE: &str = "org.bluez.Device1";
const BATTERY_IFACE: &str = "org.bluez.Battery1";
const AGENT_MANAGER_IFACE: &str = "org.bluez.AgentManager1";
const AGENT_PATH: &str = "/org/labbar/bluez/agent";
const AGENT_CAPABILITY: &str = "NoInputNoOutput";

/// How long a scan runs. Scanning uses power and slows down connected devices.
const DISCOVERY_TIME: Duration = Duration::from_secs(30);

/// D-Bus error returned by [`LabbarBluezAgent`] for requests the user did not start.
#[derive(Debug, DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum BluezAgentError {
    Rejected(String),
}

/// Minimal `NoInputNoOutput` BlueZ pairing agent so headless Alpine setups can pair
/// headphones and mice without running an external Bluetooth agent daemon.
///
/// BlueZ also asks the agent about devices that start pairing or connecting on their own. There is
/// no prompt to show for those, so only devices the user picked in labbar (or already trusts) are
/// approved and everything else is rejected.
struct LabbarBluezAgent {
    bluez: Bluez,
}

impl LabbarBluezAgent {
    fn decide(
        &self,
        request: &str,
        device: &ObjectPath<'_>,
        allowed: impl FnOnce(&BluezCache, &str) -> bool,
    ) -> Result<(), BluezAgentError> {
        let cache = self.bluez.cache();
        if allowed(&cache, device.as_str()) {
            log::debug!("bluez agent approved {request} for {device}");
            Ok(())
        } else {
            log::warn!("bluez agent rejected unrequested {request} from {device}");
            Err(BluezAgentError::Rejected(
                "not requested by the user".into(),
            ))
        }
    }
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl LabbarBluezAgent {
    fn release(&self) {
        log::debug!("bluez agent released");
    }

    fn cancel(&self) {
        log::debug!("bluez agent pairing request canceled");
    }

    fn authorize_service(&self, device: ObjectPath<'_>, uuid: &str) -> Result<(), BluezAgentError> {
        self.decide(
            &format!("service {uuid}"),
            &device,
            BluezCache::may_use_service,
        )
    }

    fn request_confirmation(
        &self,
        device: ObjectPath<'_>,
        _passkey: u32,
    ) -> Result<(), BluezAgentError> {
        self.decide("pairing confirmation", &device, BluezCache::may_pair)
    }

    fn request_authorization(&self, device: ObjectPath<'_>) -> Result<(), BluezAgentError> {
        self.decide("pairing", &device, BluezCache::may_pair)
    }
}

/// Returns `true` if `s` looks like a raw MAC address alias (`AA:BB:CC:DD:EE:FF` or
/// `AA-BB-CC-DD-EE-FF`), ignoring surrounding whitespace.
fn looks_like_mac_alias(s: &str) -> bool {
    let bytes = s.trim().as_bytes();
    if bytes.len() != 17 {
        return false;
    }
    let sep = bytes[2];
    if sep != b':' && sep != b'-' {
        return false;
    }
    bytes.iter().enumerate().all(|(idx, &b)| {
        if (idx + 1) % 3 == 0 {
            b == sep
        } else {
            b.is_ascii_hexdigit()
        }
    })
}

fn cmp_case_insensitive(a: &str, b: &str) -> Ordering {
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
}

#[derive(Debug, Clone, Default)]
struct AdapterProps {
    powered: bool,
    discovering: bool,
}

#[derive(Debug, Clone, Default)]
struct DeviceProps {
    address: String,
    name: Option<String>,
    alias: Option<String>,
    paired: bool,
    trusted: bool,
    connected: bool,
    rssi: Option<i16>,
}

impl DeviceProps {
    fn display_name(&self) -> &str {
        self.name
            .as_deref()
            .or(self.alias.as_deref())
            .unwrap_or(&self.address)
    }

    fn apply_properties(&mut self, props: &Properties, invalidated: &[String]) {
        fn update<'a, T: TryFrom<&'a Variant<'static>>>(
            field: &mut T,
            props: &'a Properties,
            name: &str,
        ) {
            if let Some(value) = property(props, name) {
                *field = value;
            }
        }
        update(&mut self.address, props, "Address");
        update(&mut self.paired, props, "Paired");
        update(&mut self.trusted, props, "Trusted");
        update(&mut self.connected, props, "Connected");
        if let Some(name) = property(props, "Name") {
            self.name = non_empty_trimmed(name);
        }
        if let Some(alias) = property(props, "Alias") {
            self.alias = non_empty_trimmed(alias);
        }
        if let Some(rssi) = property(props, "RSSI") {
            self.rssi = Some(rssi);
        }

        for key in invalidated {
            match key.as_str() {
                "Name" => self.name = None,
                "Alias" => self.alias = None,
                "RSSI" => self.rssi = None,
                _ => {}
            }
        }
    }
}

#[derive(Debug, Default)]
struct BluezCache {
    adapters: BTreeMap<String, AdapterProps>,
    devices: BTreeMap<String, DeviceProps>,
    batteries: BTreeMap<String, u8>,
    connecting: BTreeSet<String>,
    /// Devices with a `Pair` call in flight that the user started.
    pairing: BTreeSet<String>,
    /// Paths of the discovered devices in the order they are listed.
    listed: Vec<String>,
    last_emitted: Option<BluetoothState>,
}

impl BluezCache {
    fn clear_objects(&mut self) {
        self.adapters.clear();
        self.devices.clear();
        self.batteries.clear();
        self.connecting.clear();
        self.pairing.clear();
    }

    /// Whether a pairing request from `path` answers the user's own click on that device.
    fn may_pair(&self, path: &str) -> bool {
        self.pairing.contains(path)
    }

    /// Whether `path` may use a service: the user is connecting to it, or paired and trusts it.
    fn may_use_service(&self, path: &str) -> bool {
        self.connecting.contains(path)
            || self
                .devices
                .get(path)
                .is_some_and(|device| device.paired && device.trusted)
    }

    fn replace_from_managed_objects(&mut self, objects: &ManagedObjects) {
        self.adapters.clear();
        self.devices.clear();
        self.batteries.clear();

        for (path, interfaces) in objects {
            for (iface, props) in interfaces {
                self.apply_interface_props(path.as_str(), iface.as_str(), props);
            }
        }

        self.connecting
            .retain(|path| self.devices.contains_key(path));
        self.pairing.retain(|path| self.devices.contains_key(path));
    }

    fn active_adapter(&self) -> Option<(&str, &AdapterProps)> {
        self.adapters
            .iter()
            .next()
            .map(|(path, props)| (path.as_str(), props))
    }

    fn apply_interface_props(&mut self, path: &str, iface: &str, props: &Properties) {
        match iface {
            ADAPTER_IFACE => {
                self.adapters.entry(path.to_string()).or_default();
                self.apply_adapter_props(path, props);
            }
            DEVICE_IFACE => {
                let entry = self.devices.entry(path.to_string()).or_default();
                entry.apply_properties(props, &[]);
            }
            BATTERY_IFACE => {
                if let Some(pct) = property(props, "Percentage") {
                    self.batteries.insert(path.to_string(), pct);
                }
            }
            _ => {}
        }
    }

    fn apply_adapter_props(&mut self, path: &str, props: &Properties) {
        let Some(adapter) = self.adapters.get_mut(path) else {
            return;
        };
        if let Some(powered) = property(props, "Powered") {
            adapter.powered = powered;
        }
        if let Some(discovering) = property(props, "Discovering") {
            if discovering && !adapter.discovering {
                // A new scan is the one time the list may change its order.
                self.listed.clear();
            }
            adapter.discovering = discovering;
        }
    }

    fn apply_interfaces_added(&mut self, path: &str, interfaces: &HashMap<String, Properties>) {
        for (iface, props) in interfaces {
            self.apply_interface_props(path, iface.as_str(), props);
        }
    }

    fn apply_interfaces_removed(&mut self, path: &str, interfaces: &[String]) {
        for iface in interfaces {
            match iface.as_str() {
                ADAPTER_IFACE => {
                    self.adapters.remove(path);
                }
                DEVICE_IFACE => {
                    self.devices.remove(path);
                    self.connecting.remove(path);
                    self.pairing.remove(path);
                }
                BATTERY_IFACE => {
                    self.batteries.remove(path);
                }
                _ => {}
            }
        }
    }

    fn apply_properties_changed(
        &mut self,
        path: &str,
        iface: &str,
        changed: &Properties,
        invalidated: &[String],
    ) {
        match iface {
            ADAPTER_IFACE => self.apply_adapter_props(path, changed),
            DEVICE_IFACE => {
                if let Some(device) = self.devices.get_mut(path) {
                    device.apply_properties(changed, invalidated);
                }
            }
            BATTERY_IFACE => {
                if let Some(pct) = property(changed, "Percentage") {
                    self.batteries.insert(path.to_string(), pct);
                } else if invalidated.iter().any(|k| k == "Percentage") {
                    self.batteries.remove(path);
                }
            }
            _ => {}
        }
    }

    fn snapshot(&mut self) -> BluetoothState {
        let Some((adapter_path, adapter)) = self.active_adapter() else {
            return BluetoothState::default();
        };
        let (powered, discovering) = (adapter.powered, adapter.discovering);
        let prefix = format!("{adapter_path}/");
        self.list_discovered(&prefix);

        let mut paired: Vec<BluetoothDevice> = self
            .devices
            .iter()
            .filter(|(path, props)| props.paired && path.starts_with(&prefix))
            .map(|(path, props)| self.device(path, props))
            .collect();
        paired.sort_by(|a, b| {
            b.connected
                .cmp(&a.connected)
                .then_with(|| cmp_case_insensitive(&a.name, &b.name))
        });
        let discovered = self
            .listed
            .iter()
            .filter_map(|path| Some(self.device(path, self.devices.get(path)?)))
            .collect();

        BluetoothState {
            available: true,
            powered,
            discovering,
            paired,
            discovered,
        }
    }

    /// Brings `listed` up to date without moving devices that are already in it, so that a row
    /// never slips away from under the pointer. New devices go to the end, strongest signal first.
    ///
    /// Devices without a name are left out. There can be dozens, and nobody could tell them apart.
    fn list_discovered(&mut self, adapter_prefix: &str) {
        let mut wanted: Vec<(&String, &DeviceProps)> = self
            .devices
            .iter()
            .filter(|(path, props)| {
                !props.paired
                    && path.starts_with(adapter_prefix)
                    && !looks_like_mac_alias(props.display_name())
            })
            .collect();
        wanted.sort_by(|(_, a), (_, b)| {
            b.rssi
                .cmp(&a.rssi)
                .then_with(|| cmp_case_insensitive(a.display_name(), b.display_name()))
        });

        self.listed
            .retain(|listed| wanted.iter().any(|(path, _)| *path == listed));
        for (path, _) in wanted {
            if !self.listed.contains(path) {
                self.listed.push(path.clone());
            }
        }
    }

    fn device(&self, path: &str, props: &DeviceProps) -> BluetoothDevice {
        BluetoothDevice {
            path: path.to_owned(),
            address: props.address.clone(),
            name: props.display_name().to_owned(),
            paired: props.paired,
            connected: props.connected,
            connecting: self.connecting.contains(path),
            battery_percent: self.batteries.get(path).copied(),
        }
    }

    /// Returns the state if it differs from the last one returned.
    fn take_changed_snapshot(&mut self) -> Option<BluetoothState> {
        let next = self.snapshot();
        if self.last_emitted.as_ref() == Some(&next) {
            return None;
        }
        self.last_emitted = Some(next.clone());
        Some(next)
    }
}

fn non_empty_trimmed(value: String) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == value.len() {
        Some(value)
    } else {
        Some(trimmed.to_string())
    }
}

struct Shared {
    /// Not shared with other backends: while a scan floods this connection with signals, their
    /// calls would have to wait.
    bus: SystemBus,
    cache: Mutex<BluezCache>,
    events: mpsc::UnboundedSender<BackendEvent>,
    discovery_timeout: Mutex<Option<AbortHandle>>,
}

#[derive(Clone)]
pub struct Bluez(Arc<Shared>);

impl Bluez {
    /// Starts watching BlueZ in the background. It may be started or restarted at any time.
    pub fn spawn(events: mpsc::UnboundedSender<BackendEvent>) -> Self {
        let bluez = Self(Arc::new(Shared {
            bus: SystemBus::default(),
            cache: Mutex::new(BluezCache::default()),
            events,
            discovery_timeout: Mutex::new(None),
        }));
        let watcher = bluez.clone();
        tokio::spawn(async move {
            if let Err(err) = watcher.watch().await {
                log::warn!("stopped watching BlueZ: {err}");
            }
        });
        bluez
    }

    pub async fn set_powered(&self, powered: bool) -> Result<(), BackendError> {
        let adapter = self.require_adapter()?;
        self.service()
            .await?
            .set_property(&adapter, ADAPTER_IFACE, "Powered", Variant::from(powered))
            .await?;
        Ok(())
    }

    /// Starts or stops scanning for new devices. A scan stops by itself after [`DISCOVERY_TIME`].
    pub async fn set_discovery(&self, enabled: bool) -> Result<(), BackendError> {
        let timeout = enabled.then(|| {
            let bluez = self.clone();
            let timeout = tokio::spawn(async move {
                tokio::time::sleep(DISCOVERY_TIME).await;
                if let Err(err) = bluez.call_discovery(false).await {
                    log::warn!("failed to end the Bluetooth scan: {err}");
                }
            });
            timeout.abort_handle()
        });
        let previous = {
            let mut current = self
                .0
                .discovery_timeout
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *current, timeout)
        };
        if let Some(previous) = previous {
            previous.abort();
        }
        self.call_discovery(enabled).await
    }

    async fn call_discovery(&self, enabled: bool) -> Result<(), BackendError> {
        let adapter = self.require_adapter()?;
        let method = if enabled {
            "StartDiscovery"
        } else {
            "StopDiscovery"
        };
        match self.call(&adapter, ADAPTER_IFACE, method).await {
            Err(BackendError::Dbus(err)) if is_ignorable_discovery_error(enabled, &err) => Ok(()),
            result => result,
        }
    }

    pub async fn connect(&self, device: &str) -> Result<(), BackendError> {
        self.while_connecting(device, self.call_connect(device))
            .await
    }

    pub async fn disconnect(&self, device: &str) -> Result<(), BackendError> {
        self.call(device, DEVICE_IFACE, "Disconnect").await
    }

    pub async fn pair_and_connect(&self, device: &str) -> Result<(), BackendError> {
        self.while_connecting(device, async {
            self.cache().pairing.insert(device.to_owned());
            let paired = self.call(device, DEVICE_IFACE, "Pair").await;
            self.cache().pairing.remove(device);
            match paired {
                Err(BackendError::Dbus(err)) if is_already_exists_error(&err) => {}
                result => result?,
            }
            self.service()
                .await?
                .set_property(device, DEVICE_IFACE, "Trusted", Variant::from(true))
                .await?;
            self.call_connect(device).await
        })
        .await
    }

    /// Runs `action` while the device is marked as connecting. Does nothing if it already is, so
    /// a second click cannot end the approval of an attempt that is still running.
    async fn while_connecting(
        &self,
        device: &str,
        action: impl Future<Output = Result<(), BackendError>>,
    ) -> Result<(), BackendError> {
        if !self.cache().connecting.insert(device.to_owned()) {
            return Ok(());
        }
        self.publish();
        let result = action.await;
        self.cache().connecting.remove(device);
        self.publish();
        result
    }

    async fn call_connect(&self, device: &str) -> Result<(), BackendError> {
        self.call(device, DEVICE_IFACE, "Connect")
            .await
            .map_err(explain_connect_error)
    }

    async fn call(&self, path: &str, interface: &str, method: &str) -> Result<(), BackendError> {
        self.service()
            .await?
            .call::<_, ()>(path, interface, method, &())
            .await?;
        Ok(())
    }

    async fn service(&self) -> Result<Service<'_>, BackendError> {
        Ok(Service {
            conn: self.0.bus.get().await?,
            name: BLUEZ_SERVICE,
        })
    }

    fn cache(&self) -> MutexGuard<'_, BluezCache> {
        self.0.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn require_adapter(&self) -> Result<String, BackendError> {
        self.cache()
            .active_adapter()
            .map(|(path, _)| path.to_owned())
            .ok_or_else(|| BackendError::Unavailable("No Bluetooth adapter found".into()))
    }

    fn publish(&self) {
        if let Some(state) = self.cache().take_changed_snapshot() {
            let _ = self.0.events.send(BackendEvent::BluetoothUpdated(state));
        }
    }

    /// Keeps the state up to date until the bus connection is lost.
    async fn watch(&self) -> Result<(), BackendError> {
        let bluez = self.service().await?;
        let agent = LabbarBluezAgent {
            bluez: self.clone(),
        };
        bluez.conn.object_server().at(AGENT_PATH, agent).await?;

        // Subscribe before the first read, so that no change is missed in between.
        let mut owners = bluez.owner_changes().await?;
        let mut added = bluez
            .signals(OBJECT_MANAGER_IFACE, "InterfacesAdded")
            .await?;
        let mut removed = bluez
            .signals(OBJECT_MANAGER_IFACE, "InterfacesRemoved")
            .await?;
        let mut changed = bluez.signals(PROPERTIES_IFACE, "PropertiesChanged").await?;

        let mut owner = bluez.owner().await?;
        self.read_all(bluez).await;
        loop {
            tokio::select! {
                Some(Ok(message)) = owners.next() => {
                    let Ok((_, _, new_owner)) = message.body().deserialize::<NameOwnerChanged>()
                    else {
                        continue;
                    };
                    if new_owner.is_empty() {
                        owner = None;
                        self.cache().clear_objects();
                        self.publish();
                    } else {
                        owner = Some(new_owner);
                        self.read_all(bluez).await;
                    }
                }
                Some(Ok(message)) = added.next() => {
                    if is_from(&message, owner.as_deref())
                        && let Ok((path, interfaces)) =
                            message.body().deserialize::<InterfacesAdded>()
                    {
                        self.cache().apply_interfaces_added(&path, &interfaces);
                        self.publish();
                    }
                }
                Some(Ok(message)) = removed.next() => {
                    if is_from(&message, owner.as_deref())
                        && let Ok((path, interfaces)) =
                            message.body().deserialize::<InterfacesRemoved>()
                    {
                        self.cache().apply_interfaces_removed(&path, &interfaces);
                        self.publish();
                    }
                }
                Some(Ok(message)) = changed.next() => {
                    if is_from(&message, owner.as_deref())
                        && let Some(path) = message.header().path()
                        && let Ok((interface, changed, invalidated)) =
                            message.body().deserialize::<PropertiesChanged>()
                    {
                        self.cache()
                            .apply_properties_changed(path, &interface, &changed, &invalidated);
                        self.publish();
                    }
                }
                else => {
                    self.cache().clear_objects();
                    self.publish();
                    return Err(BackendError::Unavailable("system bus connection lost".into()));
                }
            }
        }
    }

    async fn read_all(&self, bluez: Service<'_>) {
        match bluez.objects(BLUEZ_ROOT_PATH).await {
            Ok(objects) => {
                self.cache().replace_from_managed_objects(&objects);
                register_agent(bluez).await;
            }
            Err(err) => {
                if is_not_running(&err) {
                    log::debug!("BlueZ is not running");
                } else {
                    log::warn!("failed to read the Bluetooth state from BlueZ: {err}");
                }
                self.cache().clear_objects();
            }
        }
        self.publish();
    }
}

/// Whether the signal comes from BlueZ itself. Any program on the system bus can send a signal
/// that looks like it, and the state decides which devices the pairing agent trusts.
fn is_from(message: &Message, owner: Option<&str>) -> bool {
    owner.is_some() && message.header().sender().map(|name| name.as_str()) == owner
}

async fn register_agent(bluez: Service<'_>) {
    let agent = ObjectPath::from_static_str_unchecked(AGENT_PATH);
    let result: zbus::Result<()> = bluez
        .call(
            BLUEZ_MANAGER_PATH,
            AGENT_MANAGER_IFACE,
            "RegisterAgent",
            &(agent, AGENT_CAPABILITY),
        )
        .await;
    if let Err(err) = result
        && !is_already_exists_error(&err)
    {
        log::warn!("BlueZ cannot ask labbar about pairing: {err}");
    }
}

fn is_already_exists_error(err: &zbus::Error) -> bool {
    error_name(err) == Some("org.bluez.Error.AlreadyExists")
}

/// Whether the scan already was in the requested state.
fn is_ignorable_discovery_error(enabled: bool, err: &zbus::Error) -> bool {
    match err {
        zbus::Error::MethodError(name, detail, _) => {
            is_ignorable_discovery_reply(enabled, name, detail.as_deref().unwrap_or_default())
        }
        _ => false,
    }
}

fn is_ignorable_discovery_reply(enabled: bool, name: &str, detail: &str) -> bool {
    if enabled {
        name == "org.bluez.Error.InProgress"
    } else {
        // The adapter is not ready while it is switched off, which also ends a scan.
        name == "org.bluez.Error.NotReady"
            || (name == "org.bluez.Error.Failed" && detail == "No discovery started")
    }
}

/// Replaces the codes BlueZ uses for the most common connection problems with plain words.
fn explain_connect_error(err: BackendError) -> BackendError {
    let reason = err.reason().to_ascii_lowercase();
    if reason.contains("page-timeout") || reason == "host is down" {
        BackendError::Failed("It did not answer. Is it on and nearby?".into())
    } else if reason.contains("profile-unavailable") {
        BackendError::Failed("Nothing on this computer can use it right now".into())
    } else {
        err
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADAPTER: &str = "/org/bluez/hci0";

    fn props<const N: usize>(values: [(&str, Variant<'_>); N]) -> Properties {
        values
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.try_into_owned().unwrap()))
            .collect()
    }

    fn cache_with_adapter() -> BluezCache {
        let mut cache = BluezCache::default();
        let adapter = props([
            ("Powered", Variant::from(true)),
            ("Discovering", Variant::from(false)),
        ]);
        cache.apply_interface_props(ADAPTER, ADAPTER_IFACE, &adapter);
        cache
    }

    fn device_path(name: &str) -> String {
        format!("{ADAPTER}/{name}")
    }

    fn add_device(cache: &mut BluezCache, name: &str, paired: bool, connected: bool) {
        let device = props([
            ("Address", Variant::from("00:11:22:33:44:55")),
            ("Alias", Variant::from(name)),
            ("Paired", Variant::from(paired)),
            ("Connected", Variant::from(connected)),
        ]);
        cache.apply_interface_props(&device_path(name), DEVICE_IFACE, &device);
    }

    fn set_rssi(cache: &mut BluezCache, name: &str, rssi: i16) {
        let changed = props([("RSSI", Variant::from(rssi))]);
        cache.apply_properties_changed(&device_path(name), DEVICE_IFACE, &changed, &[]);
    }

    fn names(devices: &[BluetoothDevice]) -> Vec<&str> {
        devices.iter().map(|device| device.name.as_str()).collect()
    }

    #[test]
    fn looks_like_mac_alias_detects_colon_and_hyphen_formats() {
        assert!(looks_like_mac_alias("AA:BB:CC:DD:EE:FF"));
        assert!(looks_like_mac_alias("AA-BB-CC-DD-EE-FF"));
        assert!(looks_like_mac_alias("ab:cd:ef:01:23:45"));
        assert!(looks_like_mac_alias("  ab-cd-ef-01-23-45  "));
        assert!(!looks_like_mac_alias("AirPods Pro"));
        assert!(!looks_like_mac_alias("AA:BB-CC:DD:EE:FF"));
        assert!(!looks_like_mac_alias("AA:BB:CC:DD:EE:GG"));
        assert!(!looks_like_mac_alias("AA:BB:CC:DD:EE"));
        assert!(!looks_like_mac_alias(""));
    }

    #[test]
    fn paired_devices_list_connected_ones_first_then_by_name() {
        let mut cache = cache_with_adapter();
        add_device(&mut cache, "Zebra", true, false);
        add_device(&mut cache, "beta", true, true);
        add_device(&mut cache, "Alpha", true, false);
        add_device(&mut cache, "AirPods", true, true);

        let state = cache.snapshot();
        assert!(state.available && state.powered && !state.discovering);
        assert!(state.discovered.is_empty());
        assert_eq!(names(&state.paired), ["AirPods", "beta", "Alpha", "Zebra"]);
    }

    #[test]
    fn discovered_devices_keep_their_place_until_the_next_scan() {
        let mut cache = cache_with_adapter();
        add_device(&mut cache, "Weak", false, false);
        set_rssi(&mut cache, "Weak", -80);
        add_device(&mut cache, "Strong", false, false);
        set_rssi(&mut cache, "Strong", -45);
        add_device(&mut cache, "Unknown", false, false);
        // Only an address for a name.
        let nameless = props([("Address", Variant::from("DE:AD:BE:EF:00:01"))]);
        cache.apply_interface_props(&device_path("nameless"), DEVICE_IFACE, &nameless);
        assert_eq!(
            names(&cache.snapshot().discovered),
            ["Strong", "Weak", "Unknown"]
        );

        // New signal levels and new devices do not move the rows that are already there.
        set_rssi(&mut cache, "Weak", -20);
        add_device(&mut cache, "New", false, false);
        set_rssi(&mut cache, "New", -10);
        assert_eq!(
            names(&cache.snapshot().discovered),
            ["Strong", "Weak", "Unknown", "New"]
        );

        // A device leaves when it is gone or paired.
        cache.apply_interfaces_removed(&device_path("Unknown"), &[DEVICE_IFACE.into()]);
        add_device(&mut cache, "Weak", true, false);
        assert_eq!(names(&cache.snapshot().discovered), ["Strong", "New"]);

        let scanning = props([("Discovering", Variant::from(true))]);
        cache.apply_properties_changed(ADAPTER, ADAPTER_IFACE, &scanning, &[]);
        assert_eq!(names(&cache.snapshot().discovered), ["New", "Strong"]);
    }

    #[test]
    fn signal_levels_alone_do_not_change_the_state() {
        let mut cache = cache_with_adapter();
        add_device(&mut cache, "Speaker", false, false);
        assert!(cache.take_changed_snapshot().is_some());
        set_rssi(&mut cache, "Speaker", -50);
        assert_eq!(cache.take_changed_snapshot(), None);
    }

    #[test]
    fn battery_level_follows_the_device_it_belongs_to() {
        let mut cache = BluezCache::default();
        assert!(!cache.snapshot().available);
        cache = cache_with_adapter();
        add_device(&mut cache, "AirPods", true, true);
        add_device(&mut cache, "Mouse", true, false);
        let airpods = device_path("AirPods");
        let batteries = |cache: &mut BluezCache| -> Vec<Option<u8>> {
            let state = cache.snapshot();
            state.paired.iter().map(|dev| dev.battery_percent).collect()
        };

        let level = |percent: u8| props([("Percentage", Variant::from(percent))]);
        cache.apply_interface_props(&airpods, BATTERY_IFACE, &level(84));
        assert_eq!(batteries(&mut cache), [Some(84), None]);
        cache.apply_properties_changed(&airpods, BATTERY_IFACE, &level(62), &[]);
        assert_eq!(batteries(&mut cache), [Some(62), None]);
        cache.apply_interfaces_removed(&airpods, &[BATTERY_IFACE.into()]);
        assert_eq!(batteries(&mut cache), [None, None]);
    }

    #[test]
    fn discovery_errors_are_ignored_when_there_is_nothing_to_do() {
        let ignored = is_ignorable_discovery_reply;
        let in_progress = "org.bluez.Error.InProgress";
        let not_ready = "org.bluez.Error.NotReady";
        let failed = "org.bluez.Error.Failed";
        assert!(ignored(true, in_progress, "Operation already in progress"));
        assert!(!ignored(true, not_ready, "Resource Not Ready"));
        assert!(ignored(false, failed, "No discovery started"));
        assert!(ignored(false, not_ready, "Resource Not Ready"));
        assert!(!ignored(false, failed, "Something else"));
    }

    #[test]
    fn agent_approves_only_devices_the_user_picked_or_trusts() {
        let mut cache = BluezCache::default();
        for (path, paired, trusted) in [
            ("/dev/stranger", false, false),
            ("/dev/picked", false, false),
            ("/dev/trusted", true, true),
            ("/dev/untrusted", true, false),
        ] {
            let device = props([
                ("Paired", Variant::from(paired)),
                ("Trusted", Variant::from(trusted)),
            ]);
            cache.apply_interface_props(path, DEVICE_IFACE, &device);
        }

        cache.pairing.insert("/dev/picked".into());
        cache.connecting.insert("/dev/picked".into());

        assert!(cache.may_pair("/dev/picked"));
        assert!(cache.may_use_service("/dev/picked"));
        assert!(cache.may_use_service("/dev/trusted"));
        assert!(!cache.may_pair("/dev/trusted"));
        assert!(!cache.may_use_service("/dev/untrusted"));
        for path in ["/dev/stranger", "/dev/unknown"] {
            assert!(!cache.may_pair(path));
            assert!(!cache.may_use_service(path));
        }

        // The approval ends with the pairing attempt or when the device disappears.
        cache.apply_interfaces_removed("/dev/picked", &[DEVICE_IFACE.to_string()]);
        assert!(!cache.may_pair("/dev/picked"));
        assert!(!cache.may_use_service("/dev/picked"));
    }
}
