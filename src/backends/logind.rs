use crate::backends::{BackendError, BoxFuture, PowerBackend};

const LOGIND_BUS_NAME: &str = "org.freedesktop.login1";
const SESSION_AUTO_PATH: &str = "/org/freedesktop/login1/session/auto";
const SESSION_INTERFACE: &str = "org.freedesktop.login1.Session";
const MANAGER_PATH: &str = "/org/freedesktop/login1";
const MANAGER_INTERFACE: &str = "org.freedesktop.login1.Manager";

/// `org.freedesktop.login1` power and backlight backend compatible with both Alpine `elogind`
/// and Fedora `systemd-logind`.
#[derive(Debug, Clone)]
pub struct LogindPowerBackend {
    conn: zbus::Connection,
}

impl LogindPowerBackend {
    /// Connects to the system D-Bus for `org.freedesktop.login1` calls.
    pub async fn connect() -> Result<Self, BackendError> {
        let conn = zbus::Connection::system()
            .await
            .map_err(|err| BackendError::Dbus(err.to_string()))?;
        Ok(Self { conn })
    }

    /// Reuses an existing system D-Bus [`zbus::Connection`].
    pub fn new(conn: zbus::Connection) -> Self {
        Self { conn }
    }

    fn call_manager_action(&self, method: &'static str) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async move {
            self.conn
                .call_method(
                    Some(LOGIND_BUS_NAME),
                    MANAGER_PATH,
                    Some(MANAGER_INTERFACE),
                    method,
                    &false,
                )
                .await
                .map_err(|err| BackendError::Dbus(err.to_string()))?;
            Ok(())
        })
    }
}

impl PowerBackend for LogindPowerBackend {
    fn set_brightness(
        &self,
        subsystem: &str,
        device: &str,
        value: u32,
    ) -> BoxFuture<'_, Result<(), BackendError>> {
        let subsystem = subsystem.to_owned();
        let device = device.to_owned();
        Box::pin(async move {
            self.conn
                .call_method(
                    Some(LOGIND_BUS_NAME),
                    SESSION_AUTO_PATH,
                    Some(SESSION_INTERFACE),
                    "SetBrightness",
                    &(subsystem.as_str(), device.as_str(), value),
                )
                .await
                .map_err(|err| BackendError::Dbus(err.to_string()))?;
            Ok(())
        })
    }

    fn suspend(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        self.call_manager_action("Suspend")
    }

    fn reboot(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        self.call_manager_action("Reboot")
    }

    fn power_off(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        self.call_manager_action("PowerOff")
    }
}
