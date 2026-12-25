//! Power actions and brightness through `org.freedesktop.login1`, which both Alpine's `elogind`
//! and Fedora's `systemd-logind` provide.

use super::BackendError;
use super::dbus::{Service, SystemBus};

const LOGIND_SERVICE: &str = "org.freedesktop.login1";
const SESSION_PATH: &str = "/org/freedesktop/login1/session/auto";
const SESSION_IFACE: &str = "org.freedesktop.login1.Session";
const MANAGER_PATH: &str = "/org/freedesktop/login1";
const MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";

#[derive(Clone)]
pub struct Logind {
    bus: SystemBus,
}

impl Logind {
    pub fn new(bus: SystemBus) -> Self {
        Self { bus }
    }

    /// Sets the raw brightness of a device under `/sys/class/<subsystem>`.
    pub async fn set_brightness(
        &self,
        subsystem: &str,
        device: &str,
        value: u32,
    ) -> Result<(), BackendError> {
        self.service()
            .await?
            .call::<_, ()>(
                SESSION_PATH,
                SESSION_IFACE,
                "SetBrightness",
                &(subsystem, device, value),
            )
            .await?;
        Ok(())
    }

    pub async fn suspend(&self) -> Result<(), BackendError> {
        self.call_manager("Suspend").await
    }

    pub async fn reboot(&self) -> Result<(), BackendError> {
        self.call_manager("Reboot").await
    }

    pub async fn power_off(&self) -> Result<(), BackendError> {
        self.call_manager("PowerOff").await
    }

    async fn call_manager(&self, method: &str) -> Result<(), BackendError> {
        // There is no agent to ask for a password, so the action must be allowed without one.
        let interactive = false;
        self.service()
            .await?
            .call::<_, ()>(MANAGER_PATH, MANAGER_IFACE, method, &interactive)
            .await?;
        Ok(())
    }

    async fn service(&self) -> Result<Service<'_>, BackendError> {
        Ok(Service {
            conn: self.bus.get().await?,
            name: LOGIND_SERVICE,
        })
    }
}
