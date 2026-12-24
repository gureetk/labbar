use std::collections::HashMap;
use std::future::pending;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use futures_util::StreamExt;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};
use tokio::task::JoinHandle;
use zbus::fdo::{
    DBusProxy, Error as FdoError, InterfacesAddedStream, InterfacesRemovedStream, ManagedObjects,
    ObjectManagerProxy, PropertiesChangedStream, PropertiesProxy,
};
use zbus::names::InterfaceName;
use zbus::proxy::{Builder as ProxyBuilder, CacheProperties};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, DBusError, Error as ZbusError, Proxy, interface};

use super::{
    BackendError, BackendEvent, BoxFuture, WifiBackend, WifiNetwork, WifiSecurity, WifiState,
};

const IWD_SERVICE: &str = "net.connman.iwd";
const IWD_ROOT_PATH: &str = "/";
const IWD_AGENT_MANAGER_PATH: &str = "/net/connman/iwd";
const IWD_AGENT_MANAGER_IFACE: &str = "net.connman.iwd.AgentManager";
const IWD_DEVICE_IFACE: &str = "net.connman.iwd.Device";
const IWD_STATION_IFACE: &str = "net.connman.iwd.Station";
const IWD_NETWORK_IFACE: &str = "net.connman.iwd.Network";
const IWD_ERR_IN_PROGRESS: &str = "net.connman.iwd.InProgress";
const IWD_ERR_ALREADY_EXISTS: &str = "net.connman.iwd.AlreadyExists";
const AGENT_OBJECT_PATH: &str = "/org/labbar/iwd/agent";

const MIN_SIGNAL_DBM_X100: i32 = -9000;
const MAX_SIGNAL_DBM_X100: i32 = -3000;

/// D-Bus error returned by [`IwdAgent`] when a passphrase prompt is canceled.
#[derive(Debug, DBusError)]
#[zbus(prefix = "net.connman.iwd.Agent.Error")]
enum IwdAgentError {
    Canceled(String),
}

/// Active `iwd` object paths for the selected station-mode Wi-Fi interface.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StationPaths {
    device_path: OwnedObjectPath,
    station_path: OwnedObjectPath,
}

/// `net.connman.iwd.Agent` D-Bus object exported at `/org/labbar/iwd/agent`.
struct IwdAgent {
    connection: Connection,
    tx: mpsc::UnboundedSender<BackendEvent>,
    registered: Arc<AtomicBool>,
}

#[interface(name = "net.connman.iwd.Agent")]
impl IwdAgent {
    fn release(&self) {
        log::info!("iwd agent released");
        self.registered.store(false, Ordering::Release);
    }

    fn cancel(&self, reason: &str) {
        log::info!("iwd agent request canceled: {reason}");
    }

    async fn request_passphrase(&self, network: OwnedObjectPath) -> Result<String, IwdAgentError> {
        let ssid = resolve_network_ssid(&self.connection, network.as_ref()).await;
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(BackendEvent::RequestFuzzelPassword {
                ssid,
                reply: reply_tx,
            })
            .is_err()
        {
            return Err(IwdAgentError::Canceled("UI event loop closed".into()));
        }

        match reply_rx.await {
            Ok(Some(passphrase)) if !passphrase.is_empty() => Ok(passphrase),
            _ => Err(IwdAgentError::Canceled("Canceled".into())),
        }
    }
}

struct IwdShared {
    connection: Option<Connection>,
    tx: mpsc::UnboundedSender<BackendEvent>,
    active: RwLock<Option<StationPaths>>,
    agent_registered: Arc<AtomicBool>,
    agent_exported: AtomicBool,
    agent_lock: AsyncMutex<()>,
    state_cache: Mutex<CachedState>,
}

#[derive(Debug, Default)]
struct CachedState {
    scanning: bool,
    last_error: Option<String>,
}

/// Permanent Alpine-first Wi-Fi backend talking directly to `net.connman.iwd` over system D-Bus.
pub struct IwdWifiBackend {
    shared: Arc<IwdShared>,
    watcher: Option<JoinHandle<()>>,
}

impl IwdWifiBackend {
    /// Connects to the system bus, registers the passphrase agent if `iwd` is available,
    /// emits initial [`BackendEvent::WifiUpdated`], and starts the event-driven signal listener.
    pub async fn new(tx: mpsc::UnboundedSender<BackendEvent>) -> Self {
        match Connection::system().await {
            Ok(connection) => Self::from_connection(connection, tx).await,
            Err(err) => {
                log::warn!("failed to connect to system D-Bus for iwd: {err}");
                let shared = Arc::new(IwdShared {
                    connection: None,
                    tx,
                    active: RwLock::new(None),
                    agent_registered: Arc::new(AtomicBool::new(false)),
                    agent_exported: AtomicBool::new(false),
                    agent_lock: AsyncMutex::new(()),
                    state_cache: Mutex::new(CachedState::default()),
                });
                shared.emit_unavailable();
                Self {
                    shared,
                    watcher: None,
                }
            }
        }
    }

    /// Initializes the backend on an existing D-Bus [`Connection`].
    pub async fn from_connection(
        connection: Connection,
        tx: mpsc::UnboundedSender<BackendEvent>,
    ) -> Self {
        let shared = Arc::new(IwdShared {
            connection: Some(connection.clone()),
            tx,
            active: RwLock::new(None),
            agent_registered: Arc::new(AtomicBool::new(false)),
            agent_exported: AtomicBool::new(false),
            agent_lock: AsyncMutex::new(()),
            state_cache: Mutex::new(CachedState::default()),
        });

        let _ = shared.ensure_agent_registered().await;
        shared.rediscover_and_emit(true).await;

        let watcher_shared = Arc::clone(&shared);
        let watcher = tokio::spawn(async move {
            run_event_loop(connection, watcher_shared).await;
        });

        Self {
            shared,
            watcher: Some(watcher),
        }
    }

    /// Stops the signal listener and unregisters the `iwd` passphrase agent if registered.
    pub async fn shutdown(&mut self) {
        if let Some(handle) = self.watcher.take() {
            handle.abort();
        }
        let Some(conn) = self.shared.connection.clone() else {
            return;
        };
        unregister_and_remove_agent(
            &conn,
            &self.shared.agent_registered,
            self.shared.agent_exported.swap(false, Ordering::AcqRel),
        )
        .await;
    }
}

impl Drop for IwdWifiBackend {
    fn drop(&mut self) {
        if let Some(handle) = self.watcher.take() {
            handle.abort();
        }

        let was_registered = self.shared.agent_registered.swap(false, Ordering::AcqRel);
        let was_exported = self.shared.agent_exported.swap(false, Ordering::AcqRel);
        if (!was_registered && !was_exported) || self.shared.connection.is_none() {
            return;
        }

        let Some(conn) = self.shared.connection.clone() else {
            return;
        };

        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if was_registered {
                    let _ = call_unregister_agent(&conn).await;
                }
                if was_exported {
                    let _ = conn
                        .object_server()
                        .remove::<IwdAgent, _>(AGENT_OBJECT_PATH)
                        .await;
                }
            });
        }
    }
}

impl WifiBackend for IwdWifiBackend {
    fn set_powered(&self, powered: bool) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async move {
            let conn = self.shared.require_connection()?;
            let paths = self.shared.require_station()?;
            let proxy = properties_proxy(&conn, paths.device_path.as_ref()).await?;
            let iface = InterfaceName::from_static_str(IWD_DEVICE_IFACE)
                .map_err(|err| BackendError::Dbus(err.to_string()))?;
            let value = Value::from(powered);
            proxy
                .set(iface, "Powered", value)
                .await
                .map_err(|err| BackendError::Dbus(err.to_string()))?;
            if !powered {
                self.shared.set_last_error(None);
            }
            Ok(())
        })
    }

    fn scan(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async move {
            let conn = self.shared.require_connection()?;
            let paths = self.shared.require_station()?;
            let proxy = station_proxy(&conn, paths.station_path.as_ref()).await?;
            match proxy.call::<_, _, ()>("Scan", &()).await {
                Ok(()) => Ok(()),
                Err(err) if is_dbus_error(&err, IWD_ERR_IN_PROGRESS) => Ok(()),
                Err(err) => Err(BackendError::Dbus(err.to_string())),
            }
        })
    }

    fn connect(&self, network_id: &str) -> BoxFuture<'_, Result<(), BackendError>> {
        let network_id = network_id.to_owned();
        Box::pin(async move {
            let conn = match self.shared.require_connection() {
                Ok(conn) => conn,
                Err(err) => {
                    self.shared.emit_error(err.to_string());
                    return Err(err);
                }
            };

            if let Err(err) = self.shared.ensure_agent_registered().await {
                log::warn!("failed to register iwd agent before connect: {err}");
            }

            let network_path = match OwnedObjectPath::try_from(network_id.as_str()) {
                Ok(path) => path,
                Err(err) => {
                    let msg = format!("invalid iwd network path '{network_id}': {err}");
                    self.shared.emit_error(msg.clone());
                    return Err(BackendError::Dbus(msg));
                }
            };

            self.shared.set_last_error(None);

            let proxy = match build_iwd_proxy(&conn, network_path.as_ref(), IWD_NETWORK_IFACE).await
            {
                Ok(proxy) => proxy,
                Err(err) => {
                    let msg = err.to_string();
                    self.shared.emit_error(msg.clone());
                    return Err(err);
                }
            };

            match proxy.call::<_, _, ()>("Connect", &()).await {
                Ok(()) => {
                    self.shared.set_last_error(None);
                    Ok(())
                }
                Err(err) => {
                    let msg = format_iwd_error(&err);
                    self.shared.emit_error(msg.clone());
                    Err(BackendError::Dbus(msg))
                }
            }
        })
    }

    fn disconnect(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async move {
            let conn = self.shared.require_connection()?;
            let paths = self.shared.require_station()?;
            let proxy = station_proxy(&conn, paths.station_path.as_ref()).await?;
            proxy
                .call::<_, _, ()>("Disconnect", &())
                .await
                .map_err(|err| BackendError::Dbus(err.to_string()))
        })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async move {
            if self.shared.connection.is_none() {
                self.shared.emit_unavailable();
                return Ok(());
            }
            self.shared.rediscover_and_emit(true).await;
            Ok(())
        })
    }
}

impl IwdShared {
    fn require_connection(&self) -> Result<Connection, BackendError> {
        self.connection
            .clone()
            .ok_or_else(|| BackendError::Unavailable("system D-Bus connection unavailable".into()))
    }

    fn require_station(&self) -> Result<StationPaths, BackendError> {
        self.active
            .read()
            .ok()
            .and_then(|guard| guard.clone())
            .ok_or_else(|| BackendError::Unavailable("no iwd station device available".into()))
    }

    fn current_station(&self) -> Option<StationPaths> {
        self.active.read().ok().and_then(|guard| guard.clone())
    }

    fn set_station(&self, paths: Option<StationPaths>) {
        if let Ok(mut guard) = self.active.write() {
            *guard = paths;
        }
    }

    fn is_scanning(&self) -> bool {
        self.state_cache
            .lock()
            .map(|guard| guard.scanning)
            .unwrap_or(false)
    }

    fn set_scanning(&self, scanning: bool) {
        if let Ok(mut guard) = self.state_cache.lock() {
            guard.scanning = scanning;
        }
    }

    fn last_error(&self) -> Option<String> {
        self.state_cache
            .lock()
            .ok()
            .and_then(|guard| guard.last_error.clone())
    }

    fn set_last_error(&self, err: Option<String>) {
        if let Ok(mut guard) = self.state_cache.lock() {
            guard.last_error = err;
        }
    }

    fn emit_state(&self, state: WifiState) {
        let _ = self.tx.send(BackendEvent::WifiUpdated(state));
    }

    fn emit_unavailable(&self) {
        self.set_station(None);
        self.set_scanning(false);
        self.set_last_error(None);
        self.emit_state(WifiState::default());
    }

    fn emit_error(&self, message: String) {
        self.set_last_error(Some(message.clone()));
        let _ = self.tx.send(BackendEvent::WifiError(message));
    }

    async fn ensure_agent_registered(&self) -> Result<(), BackendError> {
        let Some(conn) = self.connection.clone() else {
            return Err(BackendError::Unavailable(
                "system D-Bus connection unavailable".into(),
            ));
        };

        let _guard = self.agent_lock.lock().await;

        if !self.agent_exported.load(Ordering::Acquire) {
            let agent = IwdAgent {
                connection: conn.clone(),
                tx: self.tx.clone(),
                registered: Arc::clone(&self.agent_registered),
            };
            match conn.object_server().at(AGENT_OBJECT_PATH, agent).await {
                Ok(_) => {
                    self.agent_exported.store(true, Ordering::Release);
                }
                Err(err) => {
                    return Err(BackendError::Dbus(format!(
                        "failed to export iwd agent at {AGENT_OBJECT_PATH}: {err}"
                    )));
                }
            }
        }

        if self.agent_registered.load(Ordering::Acquire) {
            return Ok(());
        }

        let manager_path = ObjectPath::try_from(IWD_AGENT_MANAGER_PATH)
            .map_err(|err| BackendError::Dbus(err.to_string()))?;
        let proxy = build_iwd_proxy(&conn, manager_path, IWD_AGENT_MANAGER_IFACE).await?;

        let agent_path = ObjectPath::try_from(AGENT_OBJECT_PATH)
            .map_err(|err| BackendError::Dbus(err.to_string()))?;

        match proxy
            .call::<_, _, ()>("RegisterAgent", &(agent_path,))
            .await
        {
            Ok(()) => {
                self.agent_registered.store(true, Ordering::Release);
                Ok(())
            }
            Err(err) if is_dbus_error(&err, IWD_ERR_ALREADY_EXISTS) => {
                self.agent_registered.store(true, Ordering::Release);
                Ok(())
            }
            Err(err) => Err(BackendError::Dbus(err.to_string())),
        }
    }

    async fn rediscover_and_emit(&self, clear_error: bool) -> Option<StationPaths> {
        let Some(conn) = self.connection.clone() else {
            self.emit_unavailable();
            return None;
        };

        if clear_error {
            self.set_last_error(None);
        }

        let objects = match get_managed_objects(&conn).await {
            Ok(objects) => objects,
            Err(err) => {
                if is_service_missing(&err) {
                    log::debug!("iwd service not present on system D-Bus: {err}");
                } else {
                    log::warn!("failed to query iwd managed objects: {err}");
                }
                self.agent_registered.store(false, Ordering::Release);
                self.emit_unavailable();
                return None;
            }
        };

        let current = self.current_station();
        let Some(paths) = find_station_paths(&objects, current.as_ref()) else {
            log::debug!("no iwd station device found");
            self.emit_unavailable();
            return None;
        };

        self.set_station(Some(paths.clone()));
        let state = self.build_wifi_state(&conn, &paths, &objects).await;
        self.emit_state(state);
        Some(paths)
    }

    async fn build_wifi_state(
        &self,
        conn: &Connection,
        paths: &StationPaths,
        objects: &ManagedObjects,
    ) -> WifiState {
        let device_props = objects
            .get(&paths.device_path)
            .and_then(|ifaces| ifaces.get(IWD_DEVICE_IFACE));
        let station_props = objects
            .get(&paths.station_path)
            .and_then(|ifaces| ifaces.get(IWD_STATION_IFACE));

        let powered = device_props
            .and_then(|p| get_bool(p, "Powered"))
            .unwrap_or(false);
        let scanning = if powered {
            station_props
                .and_then(|p| get_bool(p, "Scanning"))
                .unwrap_or(false)
        } else {
            false
        };
        let connected_path = if powered {
            station_props.and_then(|p| get_object_path_str(p, "ConnectedNetwork"))
        } else {
            None
        };

        self.set_scanning(scanning);

        if !powered {
            self.set_last_error(None);
            return WifiState {
                available: true,
                powered: false,
                scanning: false,
                connected_ssid: None,
                signal_strength: 0,
                last_error: None,
                networks: Vec::new(),
            };
        }

        let ordered = match station_proxy(conn, paths.station_path.as_ref()).await {
            Ok(proxy) => match proxy
                .call::<_, _, Vec<(OwnedObjectPath, i16)>>("GetOrderedNetworks", &())
                .await
            {
                Ok(list) => list,
                Err(err) => {
                    log::debug!("iwd Station.GetOrderedNetworks failed: {err}");
                    Vec::new()
                }
            },
            Err(err) => {
                log::warn!("failed to create iwd Station proxy: {err}");
                Vec::new()
            }
        };

        let mut raw_networks = Vec::with_capacity(ordered.len());
        for (net_path, raw_signal) in ordered {
            let props = objects
                .get(&net_path)
                .and_then(|ifaces| ifaces.get(IWD_NETWORK_IFACE));
            let network = match props {
                Some(map) => build_network_from_props(
                    net_path.as_str(),
                    raw_signal,
                    map,
                    connected_path.as_deref(),
                ),
                None => match fetch_network_properties(conn, net_path.as_ref()).await {
                    Some(fetched) => build_network_from_props(
                        net_path.as_str(),
                        raw_signal,
                        &fetched,
                        connected_path.as_deref(),
                    ),
                    None => continue,
                },
            };
            raw_networks.push(network);
        }

        let networks = normalize_networks(raw_networks);
        let (connected_ssid, signal_strength) =
            if let Some(connected) = networks.iter().find(|n| n.connected) {
                (Some(connected.ssid.clone()), connected.signal)
            } else if let Some(ref conn_path) = connected_path {
                let ssid = OwnedObjectPath::try_from(conn_path.as_str())
                    .ok()
                    .and_then(|path| objects.get(&path))
                    .and_then(|ifaces| ifaces.get(IWD_NETWORK_IFACE))
                    .and_then(|p| get_str(p, "Name").map(str::to_owned));
                let resolved = match ssid {
                    Some(name) if !name.trim().is_empty() => Some(name),
                    _ => match ObjectPath::try_from(conn_path.as_str()) {
                        Ok(path) => {
                            let name = resolve_network_ssid(conn, path).await;
                            if name.is_empty() || name == "Wi-Fi" {
                                None
                            } else {
                                Some(name)
                            }
                        }
                        Err(_) => None,
                    },
                };
                (resolved, 0)
            } else {
                (None, 0)
            };

        if connected_ssid.is_some() {
            self.set_last_error(None);
        }

        WifiState {
            available: true,
            powered: true,
            scanning,
            connected_ssid,
            signal_strength,
            last_error: self.last_error(),
            networks,
        }
    }
}

async fn run_event_loop(conn: Connection, shared: Arc<IwdShared>) {
    let mut owner_stream = match DBusProxy::new(&conn).await {
        Ok(dbus) => match dbus
            .receive_name_owner_changed_with_args(&[(0, IWD_SERVICE)])
            .await
        {
            Ok(stream) => Some(stream),
            Err(err) => {
                log::warn!("failed to watch iwd NameOwnerChanged: {err}");
                None
            }
        },
        Err(err) => {
            log::warn!("failed to create DBusProxy: {err}");
            None
        }
    };

    let (mut added_stream, mut removed_stream): (
        Option<InterfacesAddedStream>,
        Option<InterfacesRemovedStream>,
    ) = match object_manager_proxy(&conn).await {
        Ok(om) => (
            om.receive_interfaces_added().await.ok(),
            om.receive_interfaces_removed().await.ok(),
        ),
        Err(err) => {
            log::warn!("failed to create iwd ObjectManager proxy: {err}");
            (None, None)
        }
    };

    let mut active_paths = shared.current_station();
    let (mut device_props_stream, mut station_props_stream) =
        subscribe_station_streams(&conn, active_paths.as_ref()).await;

    loop {
        tokio::select! {
            item = next_opt(&mut owner_stream) => {
                let Some(signal) = item else {
                    owner_stream = None;
                    continue;
                };
                let Ok(args) = signal.args() else {
                    continue;
                };
                if args.new_owner().is_some() {
                    shared.agent_registered.store(false, Ordering::Release);
                    let _ = shared.ensure_agent_registered().await;
                    let next_paths = shared.rediscover_and_emit(false).await;
                    if next_paths != active_paths {
                        active_paths = next_paths;
                        let (dev, sta) = subscribe_station_streams(&conn, active_paths.as_ref()).await;
                        device_props_stream = dev;
                        station_props_stream = sta;
                    }
                } else {
                    shared.agent_registered.store(false, Ordering::Release);
                    active_paths = None;
                    device_props_stream = None;
                    station_props_stream = None;
                    shared.emit_unavailable();
                }
            }
            item = next_opt(&mut added_stream) => {
                let Some(signal) = item else {
                    added_stream = None;
                    continue;
                };
                let Ok(args) = signal.args() else {
                    continue;
                };
                let ifaces = args.interfaces_and_properties();
                if ifaces.contains_key(IWD_AGENT_MANAGER_IFACE) {
                    let _ = shared.ensure_agent_registered().await;
                }
                // `iwd` re-creates `Station` on the active device after it is powered back on.
                let adds_station = ifaces.contains_key(IWD_STATION_IFACE)
                    || (active_paths.is_none() && ifaces.contains_key(IWD_DEVICE_IFACE));
                if adds_station {
                    let _ = shared.ensure_agent_registered().await;
                    let next_paths = shared.rediscover_and_emit(false).await;
                    if next_paths != active_paths {
                        active_paths = next_paths;
                        let (dev, sta) = subscribe_station_streams(&conn, active_paths.as_ref()).await;
                        device_props_stream = dev;
                        station_props_stream = sta;
                    }
                } else if active_paths.is_some()
                    && ifaces.contains_key(IWD_NETWORK_IFACE)
                    && !shared.is_scanning()
                {
                    let _ = shared.rediscover_and_emit(false).await;
                }
            }
            item = next_opt(&mut removed_stream) => {
                let Some(signal) = item else {
                    removed_stream = None;
                    continue;
                };
                let Ok(args) = signal.args() else {
                    continue;
                };
                let removed_path = args.object_path();
                let removed_ifaces = args.interfaces();
                let lost_active = active_paths.as_ref().is_some_and(|paths| {
                    (*removed_path == paths.device_path.as_ref()
                        && removed_ifaces.iter().any(|i| i.as_str() == IWD_DEVICE_IFACE))
                        || (*removed_path == paths.station_path.as_ref()
                            && removed_ifaces.iter().any(|i| i.as_str() == IWD_STATION_IFACE))
                });
                if lost_active {
                    let next_paths = shared.rediscover_and_emit(false).await;
                    active_paths = next_paths;
                    let (dev, sta) = subscribe_station_streams(&conn, active_paths.as_ref()).await;
                    device_props_stream = dev;
                    station_props_stream = sta;
                } else if active_paths.is_some()
                    && removed_ifaces.iter().any(|i| i.as_str() == IWD_NETWORK_IFACE)
                    && !shared.is_scanning()
                {
                    let _ = shared.rediscover_and_emit(false).await;
                }
            }
            item = next_opt(&mut device_props_stream) => {
                let Some(signal) = item else {
                    device_props_stream = None;
                    continue;
                };
                handle_properties_changed(&conn, &shared, &mut active_paths, &mut device_props_stream, &mut station_props_stream, signal).await;
            }
            item = next_opt(&mut station_props_stream) => {
                let Some(signal) = item else {
                    station_props_stream = None;
                    continue;
                };
                handle_properties_changed(&conn, &shared, &mut active_paths, &mut device_props_stream, &mut station_props_stream, signal).await;
            }
        }
    }
}

async fn handle_properties_changed(
    conn: &Connection,
    shared: &IwdShared,
    active_paths: &mut Option<StationPaths>,
    device_props_stream: &mut Option<PropertiesChangedStream>,
    station_props_stream: &mut Option<PropertiesChangedStream>,
    signal: zbus::fdo::PropertiesChanged,
) {
    let Ok(args) = signal.args() else {
        return;
    };
    let iface = args.interface_name().as_str();
    let changed = args.changed_properties();
    let invalidated = args.invalidated_properties();

    let has_key = |key: &str| changed.contains_key(key) || invalidated.contains(&key);

    if iface == IWD_DEVICE_IFACE {
        if has_key("Mode") {
            let next_paths = shared.rediscover_and_emit(false).await;
            if next_paths != *active_paths {
                *active_paths = next_paths;
                let (dev, sta) = subscribe_station_streams(conn, active_paths.as_ref()).await;
                *device_props_stream = dev;
                *station_props_stream = sta;
            }
        } else if has_key("Powered") {
            let _ = shared.rediscover_and_emit(false).await;
        }
    } else if iface == IWD_STATION_IFACE {
        let scanning_changed = has_key("Scanning");
        let state_changed = has_key("State");
        let connected_changed = has_key("ConnectedNetwork");
        if scanning_changed || state_changed || connected_changed {
            let _ = shared.rediscover_and_emit(false).await;
        }
    }
}

async fn subscribe_station_streams(
    conn: &Connection,
    paths: Option<&StationPaths>,
) -> (
    Option<PropertiesChangedStream>,
    Option<PropertiesChangedStream>,
) {
    let Some(paths) = paths else {
        return (None, None);
    };

    let dev_stream = match properties_proxy(conn, paths.device_path.as_ref()).await {
        Ok(proxy) => proxy.receive_properties_changed().await.ok(),
        Err(err) => {
            log::warn!("failed to subscribe to iwd Device properties: {err}");
            None
        }
    };

    // In `iwd`, `Device` and `Station` normally share the same object path; avoid duplicating
    // the signal stream when they match.
    let sta_stream = if paths.station_path == paths.device_path {
        None
    } else {
        match properties_proxy(conn, paths.station_path.as_ref()).await {
            Ok(proxy) => proxy.receive_properties_changed().await.ok(),
            Err(err) => {
                log::warn!("failed to subscribe to iwd Station properties: {err}");
                None
            }
        }
    };

    (dev_stream, sta_stream)
}

async fn next_opt<S>(stream: &mut Option<S>) -> Option<S::Item>
where
    S: StreamExt + Unpin,
{
    match stream {
        Some(s) => s.next().await,
        None => pending().await,
    }
}

async fn object_manager_proxy(conn: &Connection) -> Result<ObjectManagerProxy<'_>, BackendError> {
    ObjectManagerProxy::builder(conn)
        .destination(IWD_SERVICE)
        .and_then(|b| b.path(IWD_ROOT_PATH))
        .map_err(|err| BackendError::Dbus(err.to_string()))?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|err| BackendError::Dbus(err.to_string()))
}

async fn properties_proxy<'a>(
    conn: &'a Connection,
    path: ObjectPath<'a>,
) -> Result<PropertiesProxy<'a>, BackendError> {
    PropertiesProxy::builder(conn)
        .destination(IWD_SERVICE)
        .and_then(|b| b.path(path))
        .map_err(|err| BackendError::Dbus(err.to_string()))?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|err| BackendError::Dbus(err.to_string()))
}

async fn build_iwd_proxy<'a>(
    conn: &'a Connection,
    path: ObjectPath<'a>,
    interface: &'static str,
) -> Result<Proxy<'a>, BackendError> {
    ProxyBuilder::<Proxy<'a>>::new(conn)
        .destination(IWD_SERVICE)
        .and_then(|b| b.path(path))
        .and_then(|b| b.interface(interface))
        .map_err(|err| BackendError::Dbus(err.to_string()))?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|err| BackendError::Dbus(err.to_string()))
}

async fn station_proxy<'a>(
    conn: &'a Connection,
    path: ObjectPath<'a>,
) -> Result<Proxy<'a>, BackendError> {
    build_iwd_proxy(conn, path, IWD_STATION_IFACE).await
}

async fn get_managed_objects(conn: &Connection) -> Result<ManagedObjects, ZbusError> {
    let om = ObjectManagerProxy::builder(conn)
        .destination(IWD_SERVICE)?
        .path(IWD_ROOT_PATH)?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    Ok(om.get_managed_objects().await?)
}

async fn fetch_network_properties(
    conn: &Connection,
    path: ObjectPath<'_>,
) -> Option<HashMap<String, OwnedValue>> {
    let proxy = properties_proxy(conn, path).await.ok()?;
    let iface = InterfaceName::from_static_str(IWD_NETWORK_IFACE).ok()?;
    proxy.get_all(iface).await.ok()
}

async fn resolve_network_ssid(conn: &Connection, path: ObjectPath<'_>) -> String {
    let Ok(proxy) = properties_proxy(conn, path).await else {
        return "Wi-Fi".into();
    };
    let Ok(iface) = InterfaceName::from_static_str(IWD_NETWORK_IFACE) else {
        return "Wi-Fi".into();
    };
    match proxy.get(iface, "Name").await {
        Ok(val) => {
            if let Ok(name) = String::try_from(val) {
                if !name.trim().is_empty() {
                    return name;
                }
            }
            "Wi-Fi".into()
        }
        Err(err) => {
            log::warn!("failed to read iwd Network.Name for passphrase prompt: {err}");
            "Wi-Fi".into()
        }
    }
}

async fn call_unregister_agent(conn: &Connection) -> Result<(), BackendError> {
    let manager_path = ObjectPath::try_from(IWD_AGENT_MANAGER_PATH)
        .map_err(|err| BackendError::Dbus(err.to_string()))?;
    let proxy = build_iwd_proxy(conn, manager_path, IWD_AGENT_MANAGER_IFACE).await?;
    let agent_path = ObjectPath::try_from(AGENT_OBJECT_PATH)
        .map_err(|err| BackendError::Dbus(err.to_string()))?;
    proxy
        .call::<_, _, ()>("UnregisterAgent", &(agent_path,))
        .await
        .map_err(|err| BackendError::Dbus(err.to_string()))
}

async fn unregister_and_remove_agent(
    conn: &Connection,
    registered: &AtomicBool,
    was_exported: bool,
) {
    if registered.swap(false, Ordering::AcqRel) {
        if let Err(err) = call_unregister_agent(conn).await {
            log::debug!("iwd AgentManager.UnregisterAgent failed during shutdown: {err}");
        }
    }
    if was_exported {
        let _ = conn
            .object_server()
            .remove::<IwdAgent, _>(AGENT_OBJECT_PATH)
            .await;
    }
}

/// Selects the station-mode device labbar controls.
///
/// `iwd` drops the `Station` interface while a device is powered off, so a device counts by its
/// `Mode` alone; otherwise switching Wi-Fi off would leave nothing to switch back on. Keeps
/// `current` while it is still a station-mode device, then prefers a device that is powered on.
fn find_station_paths(
    objects: &ManagedObjects,
    current: Option<&StationPaths>,
) -> Option<StationPaths> {
    let is_station_device = |ifaces: &HashMap<_, HashMap<String, OwnedValue>>| {
        ifaces
            .get(IWD_DEVICE_IFACE)
            .is_some_and(|props| get_str(props, "Mode") == Some("station"))
    };

    if let Some(paths) = current {
        if objects
            .get(&paths.device_path)
            .is_some_and(is_station_device)
        {
            return Some(paths.clone());
        }
    }

    objects
        .iter()
        .filter(|(_, ifaces)| is_station_device(ifaces))
        .min_by_key(|(path, ifaces)| (!ifaces.contains_key(IWD_STATION_IFACE), path.as_str()))
        .map(|(path, _)| StationPaths {
            device_path: path.clone(),
            station_path: path.clone(),
        })
}

fn build_network_from_props(
    id: &str,
    raw_signal: i16,
    props: &HashMap<String, OwnedValue>,
    connected_path: Option<&str>,
) -> WifiNetwork {
    let ssid = get_str(props, "Name").unwrap_or_default().to_owned();
    let security = parse_iwd_security(get_str(props, "Type").unwrap_or_default());
    let connected = get_bool(props, "Connected").unwrap_or(false) || connected_path == Some(id);
    let known = props.contains_key("KnownNetwork");
    WifiNetwork {
        id: id.to_owned(),
        ssid,
        security,
        signal: iwd_signal_to_percent(raw_signal),
        connected,
        known,
    }
}

fn get_str<'a>(props: &'a HashMap<String, OwnedValue>, key: &str) -> Option<&'a str> {
    match props.get(key).map(|v| &**v) {
        Some(Value::Str(s)) => Some(s.as_str()),
        _ => None,
    }
}

fn get_bool(props: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    match props.get(key).map(|v| &**v) {
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    }
}

fn get_object_path_str(props: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    match props.get(key).map(|v| &**v) {
        Some(Value::ObjectPath(p)) => Some(p.as_str().to_owned()),
        _ => None,
    }
}

fn is_dbus_error(err: &ZbusError, expected_name: &str) -> bool {
    matches!(err, ZbusError::MethodError(name, _, _) if name.as_str() == expected_name)
}

fn is_service_missing(err: &ZbusError) -> bool {
    match err {
        ZbusError::MethodError(name, _, _) => {
            name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown"
                || name.as_str() == "org.freedesktop.DBus.Error.NameHasNoOwner"
        }
        ZbusError::FDO(fdo_err) => matches!(
            fdo_err.as_ref(),
            FdoError::ServiceUnknown(_) | FdoError::NameHasNoOwner(_)
        ),
        _ => false,
    }
}

fn format_iwd_error(err: &ZbusError) -> String {
    match err {
        ZbusError::MethodError(name, detail, _) => {
            if let Some(msg) = detail {
                if !msg.trim().is_empty() {
                    return msg.clone();
                }
            }
            name.as_str()
                .rsplit('.')
                .next()
                .unwrap_or("Connection failed")
                .to_owned()
        }
        other => other.to_string(),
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
    result.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.signal.cmp(&a.signal))
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
    result
}

fn should_replace_network(existing: &WifiNetwork, candidate: &WifiNetwork) -> bool {
    (candidate.connected, candidate.signal, candidate.known)
        > (existing.connected, existing.signal, existing.known)
}

#[cfg(test)]
mod tests {
    use zbus::names::OwnedInterfaceName;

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
        let props = HashMap::from([
            ("Mode".to_owned(), owned(Value::from(mode))),
            ("Powered".to_owned(), owned(Value::from(powered))),
        ]);
        let mut ifaces = HashMap::from([(iface(IWD_DEVICE_IFACE), props)]);
        if powered && mode == "station" {
            ifaces.insert(iface(IWD_STATION_IFACE), HashMap::new());
        }
        objects.insert(OwnedObjectPath::try_from(path).unwrap(), ifaces);
    }

    fn owned(value: Value<'_>) -> OwnedValue {
        value.try_to_owned().unwrap()
    }

    fn iface(name: &'static str) -> OwnedInterfaceName {
        InterfaceName::from_static_str(name).unwrap().into()
    }

    fn device_path(paths: Option<StationPaths>) -> Option<String> {
        paths.map(|paths| paths.device_path.as_str().to_owned())
    }

    #[test]
    fn find_station_paths_keeps_powered_off_device() {
        let mut objects = ManagedObjects::new();
        add_device(&mut objects, "/phy0/ap", "ap", true);
        assert_eq!(find_station_paths(&objects, None), None);

        add_device(&mut objects, "/phy0/wlan0", "station", false);
        assert_eq!(
            device_path(find_station_paths(&objects, None)).as_deref(),
            Some("/phy0/wlan0")
        );
    }

    #[test]
    fn find_station_paths_prefers_current_then_powered_device() {
        let mut objects = ManagedObjects::new();
        add_device(&mut objects, "/phy0/wlan0", "station", false);
        add_device(&mut objects, "/phy1/wlan1", "station", true);

        let selected = find_station_paths(&objects, None);
        assert_eq!(
            device_path(selected.clone()).as_deref(),
            Some("/phy1/wlan1")
        );

        // Switching the selected device off must not jump to another one.
        add_device(&mut objects, "/phy0/wlan0", "station", true);
        add_device(&mut objects, "/phy1/wlan1", "station", false);
        assert_eq!(
            device_path(find_station_paths(&objects, selected.as_ref())).as_deref(),
            Some("/phy1/wlan1")
        );

        // Once it leaves station mode, the other device takes over.
        add_device(&mut objects, "/phy1/wlan1", "ap", true);
        assert_eq!(
            device_path(find_station_paths(&objects, selected.as_ref())).as_deref(),
            Some("/phy0/wlan0")
        );
    }
}
