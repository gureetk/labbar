use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use zbus::fdo::{DBusProxy, ManagedObjects, ObjectManagerProxy};
use zbus::message::Type as MessageType;
use zbus::names::InterfaceName;
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};
use zbus::{Connection, DBusError, MatchRule, MessageStream};

use super::{
    BackendError, BackendEvent, BluetoothBackend, BluetoothDevice, BluetoothState, BoxFuture,
};

const BLUEZ_SERVICE: &str = "org.bluez";
const BLUEZ_ROOT_PATH: &str = "/";
const BLUEZ_MANAGER_PATH: &str = "/org/bluez";
const ADAPTER_IFACE: &str = "org.bluez.Adapter1";
const DEVICE_IFACE: &str = "org.bluez.Device1";
const BATTERY_IFACE: &str = "org.bluez.Battery1";
const AGENT_MANAGER_IFACE: &str = "org.bluez.AgentManager1";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
const AGENT_PATH: &str = "/org/labbar/bluez/agent";
const AGENT_CAPABILITY: &str = "NoInputNoOutput";

type PropertyMap = HashMap<String, OwnedValue>;
type InterfaceMap = HashMap<String, PropertyMap>;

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
    inner: Arc<BluezInner>,
}

impl LabbarBluezAgent {
    fn decide(
        &self,
        request: &str,
        device: &ObjectPath<'_>,
        allowed: impl FnOnce(&BluezCache, &str) -> bool,
    ) -> Result<(), BluezAgentError> {
        let cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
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
pub fn looks_like_mac_alias(s: &str) -> bool {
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

/// Partitions Bluetooth devices into `(paired, discovered)` UI lists:
/// - `paired`: `paired == true`, sorted with connected devices first, then case-insensitive name.
/// - `discovered`: `paired == false`, excluding unnamed raw MAC-only BLE spam devices, sorted by
///   strongest `rssi` descending (unknown `None` last), then case-insensitive name.
pub fn partition_devices(
    devices: Vec<BluetoothDevice>,
) -> (Vec<BluetoothDevice>, Vec<BluetoothDevice>) {
    let mut paired = Vec::new();
    let mut discovered = Vec::new();

    for device in devices {
        if device.paired {
            paired.push(device);
        } else if !device.name.trim().is_empty() && !looks_like_mac_alias(&device.name) {
            discovered.push(device);
        }
    }

    paired.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| cmp_case_insensitive(&a.name, &b.name))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    });

    discovered.sort_by(|a, b| {
        b.rssi
            .cmp(&a.rssi)
            .then_with(|| cmp_case_insensitive(&a.name, &b.name))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    });

    (paired, discovered)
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
    raw_name: Option<String>,
    alias: Option<String>,
    icon: Option<String>,
    paired: bool,
    trusted: bool,
    connected: bool,
    rssi: Option<i16>,
}

impl DeviceProps {
    fn display_name(&self) -> String {
        if let Some(name) = self
            .raw_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            name.to_string()
        } else if let Some(alias) = self
            .alias
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            alias.to_string()
        } else {
            self.address.clone()
        }
    }

    fn apply_properties(&mut self, props: &PropertyMap, invalidated: &[String]) {
        if let Some(val) = get_string(props, "Address") {
            self.address = val;
        }
        if let Some(val) = get_string(props, "Name") {
            self.raw_name = non_empty_trimmed(val);
        }
        if let Some(val) = get_string(props, "Alias") {
            self.alias = non_empty_trimmed(val);
        }
        if let Some(val) = get_string(props, "Icon") {
            self.icon = non_empty_trimmed(val);
        }
        if let Some(val) = get_bool(props, "Paired") {
            self.paired = val;
        }
        if let Some(val) = get_bool(props, "Trusted") {
            self.trusted = val;
        }
        if let Some(val) = get_bool(props, "Connected") {
            self.connected = val;
        }
        if let Some(val) = get_i16(props, "RSSI") {
            self.rssi = Some(val);
        }

        for key in invalidated {
            match key.as_str() {
                "Name" => self.raw_name = None,
                "Alias" => self.alias = None,
                "Icon" => self.icon = None,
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
    last_error: Option<String>,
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

    fn active_adapter_path(&self) -> Option<String> {
        self.adapters.keys().next().cloned()
    }

    fn apply_interface_props(&mut self, path: &str, iface: &str, props: &PropertyMap) {
        match iface {
            ADAPTER_IFACE => {
                let entry = self.adapters.entry(path.to_string()).or_default();
                apply_adapter_props(entry, props);
            }
            DEVICE_IFACE => {
                let entry = self.devices.entry(path.to_string()).or_default();
                entry.apply_properties(props, &[]);
            }
            BATTERY_IFACE => {
                if let Some(pct) = get_u8(props, "Percentage") {
                    self.batteries.insert(path.to_string(), pct);
                }
            }
            _ => {}
        }
    }

    fn apply_interfaces_added(&mut self, path: &str, interfaces: &InterfaceMap) {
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
        changed: &PropertyMap,
        invalidated: &[String],
    ) {
        match iface {
            ADAPTER_IFACE => {
                if let Some(adapter) = self.adapters.get_mut(path) {
                    apply_adapter_props(adapter, changed);
                }
            }
            DEVICE_IFACE => {
                if let Some(device) = self.devices.get_mut(path) {
                    device.apply_properties(changed, invalidated);
                }
            }
            BATTERY_IFACE => {
                if let Some(pct) = get_u8(changed, "Percentage") {
                    self.batteries.insert(path.to_string(), pct);
                } else if invalidated.iter().any(|k| k == "Percentage") {
                    self.batteries.remove(path);
                }
            }
            _ => {}
        }
    }

    fn snapshot(&self) -> BluetoothState {
        let Some((adapter_path, adapter)) = self.active_adapter() else {
            return BluetoothState {
                available: false,
                last_error: self.last_error.clone(),
                ..BluetoothState::default()
            };
        };

        let prefix = format!("{adapter_path}/");
        let devices = self
            .devices
            .iter()
            .filter(|(path, _)| path.starts_with(&prefix))
            .map(|(path, props)| BluetoothDevice {
                path: path.clone(),
                address: props.address.clone(),
                name: props.display_name(),
                icon: props.icon.clone(),
                paired: props.paired,
                connected: props.connected,
                connecting: self.connecting.contains(path),
                battery_percent: self.batteries.get(path).copied(),
                rssi: props.rssi,
            })
            .collect();

        let (paired, discovered) = partition_devices(devices);

        BluetoothState {
            available: true,
            powered: adapter.powered,
            discovering: adapter.discovering,
            last_error: self.last_error.clone(),
            paired,
            discovered,
        }
    }

    fn take_changed_snapshot(&mut self, force: bool) -> Option<BluetoothState> {
        let next = self.snapshot();
        if force || self.last_emitted.as_ref() != Some(&next) {
            self.last_emitted = Some(next.clone());
            Some(next)
        } else {
            None
        }
    }
}

fn apply_adapter_props(adapter: &mut AdapterProps, props: &PropertyMap) {
    if let Some(powered) = get_bool(props, "Powered") {
        adapter.powered = powered;
    }
    if let Some(discovering) = get_bool(props, "Discovering") {
        adapter.discovering = discovering;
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

fn get_string(props: &PropertyMap, key: &str) -> Option<String> {
    props.get(key).and_then(|v| match &**v {
        Value::Str(s) => Some(s.as_str().to_string()),
        _ => None,
    })
}

fn get_bool(props: &PropertyMap, key: &str) -> Option<bool> {
    props.get(key).and_then(|v| bool::try_from(v).ok())
}

fn get_i16(props: &PropertyMap, key: &str) -> Option<i16> {
    props.get(key).and_then(|v| i16::try_from(v).ok())
}

fn get_u8(props: &PropertyMap, key: &str) -> Option<u8> {
    props.get(key).and_then(|v| u8::try_from(v).ok())
}

struct BluezInner {
    conn: Mutex<Option<Connection>>,
    cache: Mutex<BluezCache>,
    tx: mpsc::UnboundedSender<BackendEvent>,
}

impl BluezInner {
    fn connection(&self) -> Result<Connection, BackendError> {
        self.conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| BackendError::Unavailable("system D-Bus connection unavailable".into()))
    }

    fn adapter_path(&self) -> Result<String, BackendError> {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_adapter_path()
            .ok_or_else(|| BackendError::Unavailable("no Bluetooth adapter available".into()))
    }

    fn emit_if_changed(&self, force: bool) {
        let maybe_state = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_changed_snapshot(force);
        if let Some(state) = maybe_state {
            let _ = self.tx.send(BackendEvent::BluetoothUpdated(state));
        }
    }

    /// Marks `path` as connecting or not. Returns `false` if it already was.
    fn set_connecting(&self, path: &str, connecting: bool) -> bool {
        let changed = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if connecting {
                cache.connecting.insert(path.to_string())
            } else {
                cache.connecting.remove(path)
            }
        };
        self.emit_if_changed(false);
        changed
    }

    fn set_pairing(&self, path: &str, pairing: bool) {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if pairing {
            cache.pairing.insert(path.to_string());
        } else {
            cache.pairing.remove(path);
        }
    }

    fn clear_error(&self) {
        let changed = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.last_error.take().is_some()
        };
        if changed {
            self.emit_if_changed(false);
        }
    }

    fn record_error(&self, err: BackendError) -> BackendError {
        let msg = err.to_string();
        {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.last_error = Some(msg.clone());
        }
        self.emit_if_changed(false);
        let _ = self.tx.send(BackendEvent::BluetoothError(msg));
        err
    }
}

/// Event-driven BlueZ (`org.bluez`) backend over system D-Bus with zero polling.
pub struct BluezBackend {
    inner: Arc<BluezInner>,
    task: JoinHandle<()>,
}

impl Drop for BluezBackend {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl BluezBackend {
    /// Spawns the event-driven BlueZ D-Bus listener on the current Tokio runtime.
    ///
    /// Emits `BluetoothState { available: false, .. }` when system D-Bus, `org.bluez`,
    /// or any `org.bluez.Adapter1` is unavailable.
    pub fn spawn(tx: mpsc::UnboundedSender<BackendEvent>) -> Self {
        let inner = Arc::new(BluezInner {
            conn: Mutex::new(None),
            cache: Mutex::new(BluezCache::default()),
            tx,
        });
        let worker_inner = Arc::clone(&inner);
        let task = tokio::spawn(async move {
            run_watcher(worker_inner).await;
        });
        Self { inner, task }
    }
}

async fn run_watcher(inner: Arc<BluezInner>) {
    let conn = match Connection::system().await {
        Ok(conn) => conn,
        Err(err) => {
            log::warn!("bluez backend unavailable (system D-Bus connect failed): {err}");
            inner.emit_if_changed(true);
            return;
        }
    };

    *inner.conn.lock().unwrap_or_else(|e| e.into_inner()) = Some(conn.clone());

    let agent = LabbarBluezAgent {
        inner: Arc::clone(&inner),
    };
    if let Err(err) = conn.object_server().at(AGENT_PATH, agent).await {
        log::warn!("failed to export org.bluez.Agent1 at {AGENT_PATH}: {err}");
    }

    let dbus_proxy = match DBusProxy::new(&conn).await {
        Ok(proxy) => proxy,
        Err(err) => {
            log::warn!("bluez backend failed to create DBusProxy: {err}");
            inner.emit_if_changed(true);
            return;
        }
    };
    let mut owner_stream = match dbus_proxy
        .receive_name_owner_changed_with_args(&[(0, BLUEZ_SERVICE)])
        .await
    {
        Ok(stream) => stream,
        Err(err) => {
            log::warn!("bluez backend failed to subscribe to NameOwnerChanged: {err}");
            inner.emit_if_changed(true);
            return;
        }
    };

    let obj_manager = match ObjectManagerProxy::builder(&conn)
        .destination(BLUEZ_SERVICE)
        .and_then(|b| b.path(BLUEZ_ROOT_PATH))
    {
        Ok(builder) => match builder.cache_properties(CacheProperties::No).build().await {
            Ok(proxy) => proxy,
            Err(err) => {
                log::warn!("bluez backend failed to build ObjectManagerProxy: {err}");
                inner.emit_if_changed(true);
                return;
            }
        },
        Err(err) => {
            log::warn!("bluez backend invalid ObjectManagerProxy target: {err}");
            inner.emit_if_changed(true);
            return;
        }
    };

    let mut added_stream = match obj_manager.receive_interfaces_added().await {
        Ok(stream) => stream,
        Err(err) => {
            log::warn!("bluez backend failed to subscribe to InterfacesAdded: {err}");
            inner.emit_if_changed(true);
            return;
        }
    };

    let mut removed_stream = match obj_manager.receive_interfaces_removed().await {
        Ok(stream) => stream,
        Err(err) => {
            log::warn!("bluez backend failed to subscribe to InterfacesRemoved: {err}");
            inner.emit_if_changed(true);
            return;
        }
    };

    let props_rule = match MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(BLUEZ_SERVICE)
        .and_then(|b| b.interface(PROPERTIES_IFACE))
        .and_then(|b| b.member("PropertiesChanged"))
        .map(|b| b.build())
    {
        Ok(rule) => rule,
        Err(err) => {
            log::warn!("bluez backend failed to build PropertiesChanged match rule: {err}");
            inner.emit_if_changed(true);
            return;
        }
    };

    let mut props_stream = match MessageStream::for_match_rule(props_rule, &conn, None).await {
        Ok(stream) => stream,
        Err(err) => {
            log::warn!("bluez backend failed to subscribe to PropertiesChanged: {err}");
            inner.emit_if_changed(true);
            return;
        }
    };

    // Initial snapshot after subscriptions are live so no transitions are missed.
    sync_from_bluez(&conn, &obj_manager, &inner, true).await;

    loop {
        tokio::select! {
            owner_evt = owner_stream.next() => {
                let Some(signal) = owner_evt else {
                    break;
                };
                if let Ok(args) = signal.args() {
                    if args.name().as_str() == BLUEZ_SERVICE {
                        let has_owner = args.new_owner().as_ref().is_some_and(|s| !s.is_empty());
                        if has_owner {
                            sync_from_bluez(&conn, &obj_manager, &inner, false).await;
                        } else {
                            inner.cache.lock().unwrap_or_else(|e| e.into_inner()).clear_objects();
                            inner.emit_if_changed(false);
                        }
                    }
                }
            }
            added_evt = added_stream.next() => {
                let Some(signal) = added_evt else {
                    break;
                };
                if let Ok(args) = signal.args() {
                    let path = args.object_path().as_str();
                    if let Ok(interfaces) = decode_interfaces_added(args.interfaces_and_properties()) {
                        inner
                            .cache
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .apply_interfaces_added(path, &interfaces);
                        inner.emit_if_changed(false);
                    }
                }
            }
            removed_evt = removed_stream.next() => {
                let Some(signal) = removed_evt else {
                    break;
                };
                if let Ok(args) = signal.args() {
                    let path = args.object_path().as_str();
                    let interfaces: Vec<String> = args
                        .interfaces()
                        .iter()
                        .map(|iface| iface.as_str().to_string())
                        .collect();
                    inner
                        .cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .apply_interfaces_removed(path, &interfaces);
                    inner.emit_if_changed(false);
                }
            }
            props_evt = props_stream.next() => {
                let Some(msg_res) = props_evt else {
                    break;
                };
                if let Ok(msg) = msg_res {
                    let header = msg.header();
                    let Some(path) = header.path().map(|p| p.as_str().to_string()) else {
                        continue;
                    };
                    if let Ok((iface, changed, invalidated)) =
                        msg.body().deserialize::<(String, PropertyMap, Vec<String>)>()
                    {
                        inner
                            .cache
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .apply_properties_changed(&path, &iface, &changed, &invalidated);
                        inner.emit_if_changed(false);
                    }
                }
            }
        }
    }
}

fn decode_interfaces_added(
    raw: &HashMap<InterfaceName<'_>, HashMap<&str, Value<'_>>>,
) -> Result<InterfaceMap, zbus::zvariant::Error> {
    let mut out = HashMap::with_capacity(raw.len());
    for (iface, props) in raw {
        let mut owned_props = HashMap::with_capacity(props.len());
        for (&key, val) in props {
            owned_props.insert(key.to_string(), val.try_to_owned()?);
        }
        out.insert(iface.as_str().to_string(), owned_props);
    }
    Ok(out)
}

async fn sync_from_bluez(
    conn: &Connection,
    obj_manager: &ObjectManagerProxy<'_>,
    inner: &BluezInner,
    force_emit: bool,
) {
    match obj_manager.get_managed_objects().await {
        Ok(objects) => {
            inner
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .replace_from_managed_objects(&objects);
            inner.emit_if_changed(force_emit);
            register_agent(conn).await;
        }
        Err(err) => {
            log::info!("org.bluez unavailable: {err}");
            inner
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_objects();
            inner.emit_if_changed(force_emit);
        }
    }
}

async fn register_agent(conn: &Connection) {
    let agent_path = match ObjectPath::try_from(AGENT_PATH) {
        Ok(path) => path,
        Err(err) => {
            log::warn!("invalid BlueZ agent object path {AGENT_PATH}: {err}");
            return;
        }
    };
    let result = conn
        .call_method(
            Some(BLUEZ_SERVICE),
            BLUEZ_MANAGER_PATH,
            Some(AGENT_MANAGER_IFACE),
            "RegisterAgent",
            &(agent_path, AGENT_CAPABILITY),
        )
        .await;
    if let Err(err) = result {
        if !is_already_exists_error(&err) {
            log::warn!("failed to register BlueZ Agent1: {err}");
        }
    }
}

async fn set_property(
    conn: &Connection,
    path: &str,
    iface: &str,
    property: &str,
    value: Value<'_>,
) -> Result<(), BackendError> {
    let obj_path = ObjectPath::try_from(path).map_err(|e| BackendError::Dbus(e.to_string()))?;
    conn.call_method(
        Some(BLUEZ_SERVICE),
        obj_path,
        Some(PROPERTIES_IFACE),
        "Set",
        &(iface, property, value),
    )
    .await
    .map_err(|e| BackendError::Dbus(e.to_string()))?;
    Ok(())
}

async fn call_no_args(
    conn: &Connection,
    path: &str,
    iface: &str,
    method: &str,
) -> Result<(), zbus::Error> {
    let obj_path = ObjectPath::try_from(path)?;
    conn.call_method(Some(BLUEZ_SERVICE), obj_path, Some(iface), method, &())
        .await?;
    Ok(())
}

fn is_already_exists_error(err: &zbus::Error) -> bool {
    matches!(err, zbus::Error::MethodError(name, _, _) if name.as_str() == "org.bluez.Error.AlreadyExists")
}

fn is_ignorable_discovery_error(enabled: bool, err_name: &str, msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    if enabled {
        err_name == "org.bluez.Error.InProgress"
            || lower.contains("already in progress")
            || lower.contains("already discovering")
    } else {
        lower.contains("no discovery started")
            || lower.contains("not discovering")
            || lower.contains("no discovery in progress")
    }
}

fn error_parts(err: &zbus::Error) -> (&str, &str) {
    match err {
        zbus::Error::MethodError(name, msg, _) => (name.as_str(), msg.as_deref().unwrap_or("")),
        _ => ("", ""),
    }
}

impl BluetoothBackend for BluezBackend {
    fn set_powered(&self, powered: bool) -> BoxFuture<'_, Result<(), BackendError>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            let conn = match inner.connection() {
                Ok(c) => c,
                Err(e) => return Err(inner.record_error(e)),
            };
            let adapter_path = match inner.adapter_path() {
                Ok(p) => p,
                Err(e) => return Err(inner.record_error(e)),
            };
            match set_property(
                &conn,
                &adapter_path,
                ADAPTER_IFACE,
                "Powered",
                Value::from(powered),
            )
            .await
            {
                Ok(()) => {
                    inner.clear_error();
                    Ok(())
                }
                Err(e) => Err(inner.record_error(e)),
            }
        })
    }

    fn set_discovery(&self, enabled: bool) -> BoxFuture<'_, Result<(), BackendError>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            let conn = match inner.connection() {
                Ok(c) => c,
                Err(e) => return Err(inner.record_error(e)),
            };
            let adapter_path = match inner.adapter_path() {
                Ok(p) => p,
                Err(e) => return Err(inner.record_error(e)),
            };
            let method = if enabled {
                "StartDiscovery"
            } else {
                "StopDiscovery"
            };
            match call_no_args(&conn, &adapter_path, ADAPTER_IFACE, method).await {
                Ok(()) => {
                    inner.clear_error();
                    Ok(())
                }
                Err(err) => {
                    let (name, msg) = error_parts(&err);
                    if is_ignorable_discovery_error(enabled, name, msg) {
                        Ok(())
                    } else {
                        Err(inner.record_error(BackendError::Dbus(err.to_string())))
                    }
                }
            }
        })
    }

    fn connect(&self, device_path: &str) -> BoxFuture<'_, Result<(), BackendError>> {
        let inner = Arc::clone(&self.inner);
        let path = device_path.to_string();
        Box::pin(async move {
            let conn = match inner.connection() {
                Ok(c) => c,
                Err(e) => return Err(inner.record_error(e)),
            };
            inner.set_connecting(&path, true);
            let result = call_no_args(&conn, &path, DEVICE_IFACE, "Connect").await;
            inner.set_connecting(&path, false);
            match result {
                Ok(()) => {
                    inner.clear_error();
                    Ok(())
                }
                Err(err) => Err(inner.record_error(BackendError::Dbus(err.to_string()))),
            }
        })
    }

    fn disconnect(&self, device_path: &str) -> BoxFuture<'_, Result<(), BackendError>> {
        let inner = Arc::clone(&self.inner);
        let path = device_path.to_string();
        Box::pin(async move {
            let conn = match inner.connection() {
                Ok(c) => c,
                Err(e) => return Err(inner.record_error(e)),
            };
            match call_no_args(&conn, &path, DEVICE_IFACE, "Disconnect").await {
                Ok(()) => {
                    inner.clear_error();
                    Ok(())
                }
                Err(err) => Err(inner.record_error(BackendError::Dbus(err.to_string()))),
            }
        })
    }

    fn pair_and_connect(&self, device_path: &str) -> BoxFuture<'_, Result<(), BackendError>> {
        let inner = Arc::clone(&self.inner);
        let path = device_path.to_string();
        Box::pin(async move {
            let conn = match inner.connection() {
                Ok(c) => c,
                Err(e) => return Err(inner.record_error(e)),
            };
            if !inner.set_connecting(&path, true) {
                // A repeated click must not end the approval of the attempt already in flight.
                return Ok(());
            }
            let result = async {
                inner.set_pairing(&path, true);
                let paired = call_no_args(&conn, &path, DEVICE_IFACE, "Pair").await;
                inner.set_pairing(&path, false);
                if let Err(err) = paired {
                    if !is_already_exists_error(&err) {
                        return Err(BackendError::Dbus(err.to_string()));
                    }
                }
                set_property(&conn, &path, DEVICE_IFACE, "Trusted", Value::from(true)).await?;
                call_no_args(&conn, &path, DEVICE_IFACE, "Connect")
                    .await
                    .map_err(|err| BackendError::Dbus(err.to_string()))?;
                Ok(())
            }
            .await;
            inner.set_connecting(&path, false);

            match result {
                Ok(()) => {
                    inner.clear_error();
                    Ok(())
                }
                Err(err) => Err(inner.record_error(err)),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_device(
        path: &str,
        name: &str,
        paired: bool,
        connected: bool,
        rssi: Option<i16>,
    ) -> BluetoothDevice {
        BluetoothDevice {
            path: path.into(),
            address: "00:11:22:33:44:55".into(),
            name: name.into(),
            icon: None,
            paired,
            connected,
            connecting: false,
            battery_percent: None,
            rssi,
        }
    }

    fn prop_str(s: &str) -> OwnedValue {
        Value::from(s).try_to_owned().expect("owned string value")
    }

    fn prop_bool(b: bool) -> OwnedValue {
        Value::from(b).try_to_owned().expect("owned bool value")
    }

    fn prop_i16(n: i16) -> OwnedValue {
        Value::from(n).try_to_owned().expect("owned i16 value")
    }

    fn prop_u8(n: u8) -> OwnedValue {
        Value::from(n).try_to_owned().expect("owned u8 value")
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
    fn partition_devices_sorts_connected_paired_first_then_name() {
        let devices = vec![
            make_device("/dev/z", "Zebra Buds", true, false, None),
            make_device("/dev/b", "beta headphones", true, true, None),
            make_device("/dev/a", "Alpha Mouse", true, false, None),
            make_device("/dev/c", "AirPods Pro", true, true, None),
        ];

        let (paired, discovered) = partition_devices(devices);
        assert!(discovered.is_empty());
        let names: Vec<&str> = paired.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "AirPods Pro",
                "beta headphones",
                "Alpha Mouse",
                "Zebra Buds"
            ]
        );
    }

    #[test]
    fn partition_devices_filters_mac_spam_and_sorts_discovered_by_rssi() {
        let devices = vec![
            make_device("/dev/spam1", "AA:BB:CC:DD:EE:FF", false, false, Some(-30)),
            make_device("/dev/spam2", "11-22-33-44-55-66", false, false, Some(-35)),
            make_device("/dev/empty", "   ", false, false, Some(-25)),
            make_device("/dev/weak", "WH-1000XM5", false, false, Some(-80)),
            make_device("/dev/strong", "Keychron K3", false, false, Some(-45)),
            make_device("/dev/none_b", "Zeta Speaker", false, false, None),
            make_device("/dev/none_a", "alpha speaker", false, false, None),
            make_device("/dev/tie", "Bose QC45", false, false, Some(-45)),
        ];

        let (paired, discovered) = partition_devices(devices);
        assert!(paired.is_empty());
        let names: Vec<&str> = discovered.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Bose QC45",
                "Keychron K3",
                "WH-1000XM5",
                "alpha speaker",
                "Zeta Speaker",
            ]
        );
    }

    #[test]
    fn cache_attaches_and_updates_battery_percentage_on_matching_device() {
        let mut cache = BluezCache::default();
        assert!(!cache.snapshot().available);

        let mut adapter_ifaces = InterfaceMap::new();
        let mut adapter_props = PropertyMap::new();
        adapter_props.insert("Powered".into(), prop_bool(true));
        adapter_props.insert("Discovering".into(), prop_bool(false));
        adapter_ifaces.insert(ADAPTER_IFACE.into(), adapter_props);
        cache.apply_interfaces_added("/org/bluez/hci0", &adapter_ifaces);

        let dev_path = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF";
        let mut dev_ifaces = InterfaceMap::new();
        let mut dev_props = PropertyMap::new();
        dev_props.insert("Address".into(), prop_str("AA:BB:CC:DD:EE:FF"));
        dev_props.insert("Name".into(), prop_str("AirPods Pro"));
        dev_props.insert("Alias".into(), prop_str("AA-BB-CC-DD-EE-FF"));
        dev_props.insert("Icon".into(), prop_str("audio-headphones"));
        dev_props.insert("Paired".into(), prop_bool(true));
        dev_props.insert("Connected".into(), prop_bool(true));
        dev_ifaces.insert(DEVICE_IFACE.into(), dev_props);

        let mut batt_props = PropertyMap::new();
        batt_props.insert("Percentage".into(), prop_u8(84));
        dev_ifaces.insert(BATTERY_IFACE.into(), batt_props);
        cache.apply_interfaces_added(dev_path, &dev_ifaces);

        // Second device on another path without Battery1 must remain `None`.
        let other_path = "/org/bluez/hci0/dev_11_22_33_44_55_66";
        let mut other_ifaces = InterfaceMap::new();
        let mut other_props = PropertyMap::new();
        other_props.insert("Address".into(), prop_str("11:22:33:44:55:66"));
        other_props.insert("Alias".into(), prop_str("MX Master 3S"));
        other_props.insert("Paired".into(), prop_bool(true));
        other_props.insert("Connected".into(), prop_bool(false));
        other_ifaces.insert(DEVICE_IFACE.into(), other_props);
        cache.apply_interfaces_added(other_path, &other_ifaces);

        // Discovered spam device with only MAC alias should be omitted from `discovered`.
        let spam_path = "/org/bluez/hci0/dev_DE_AD_BE_EF_00_01";
        let mut spam_ifaces = InterfaceMap::new();
        let mut spam_props = PropertyMap::new();
        spam_props.insert("Address".into(), prop_str("DE:AD:BE:EF:00:01"));
        spam_props.insert("Alias".into(), prop_str("DE-AD-BE-EF-00-01"));
        spam_props.insert("Paired".into(), prop_bool(false));
        spam_props.insert("RSSI".into(), prop_i16(-40));
        spam_ifaces.insert(DEVICE_IFACE.into(), spam_props);
        cache.apply_interfaces_added(spam_path, &spam_ifaces);

        let state = cache.snapshot();
        assert!(state.available);
        assert!(state.powered);
        assert!(!state.discovering);
        assert_eq!(state.paired.len(), 2);
        assert!(state.discovered.is_empty());

        let airpods = &state.paired[0];
        assert_eq!(airpods.path, dev_path);
        assert_eq!(airpods.name, "AirPods Pro");
        assert_eq!(airpods.battery_percent, Some(84));
        assert_eq!(state.paired[1].battery_percent, None);

        // Update Battery1 via PropertiesChanged.
        let mut changed = PropertyMap::new();
        changed.insert("Percentage".into(), prop_u8(62));
        cache.apply_properties_changed(dev_path, BATTERY_IFACE, &changed, &[]);
        assert_eq!(cache.snapshot().paired[0].battery_percent, Some(62));

        // Remove Battery1 interface cleanly without removing Device1.
        cache.apply_interfaces_removed(dev_path, &[BATTERY_IFACE.into()]);
        let after_remove = cache.snapshot();
        assert_eq!(after_remove.paired.len(), 2);
        assert_eq!(after_remove.paired[0].battery_percent, None);
    }

    #[test]
    fn discovery_errors_ignored_only_for_idempotent_states() {
        assert!(is_ignorable_discovery_error(
            true,
            "org.bluez.Error.InProgress",
            "Operation already in progress"
        ));
        assert!(!is_ignorable_discovery_error(
            true,
            "org.bluez.Error.NotReady",
            "Resource Not Ready"
        ));
        assert!(is_ignorable_discovery_error(
            false,
            "org.bluez.Error.Failed",
            "No discovery started"
        ));
        assert!(!is_ignorable_discovery_error(
            false,
            "org.bluez.Error.NotReady",
            "Resource Not Ready"
        ));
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
            let props = HashMap::from([
                ("Paired".to_string(), prop_bool(paired)),
                ("Trusted".to_string(), prop_bool(trusted)),
            ]);
            cache.apply_interface_props(path, DEVICE_IFACE, &props);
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
