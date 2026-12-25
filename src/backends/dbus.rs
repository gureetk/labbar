//! What the D-Bus backends share.

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::OnceCell;
use zbus::fdo::{self, ManagedObjects};
use zbus::message::Type as MessageType;
use zbus::{
    Connection, DBusError, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant, Variant,
};

pub const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
pub const OBJECT_MANAGER_IFACE: &str = "org.freedesktop.DBus.ObjectManager";
const DBUS_SERVICE: &str = "org.freedesktop.DBus";

pub type Properties = HashMap<String, OwnedVariant>;

/// Body of an `InterfacesAdded` signal: the object and its new interfaces.
pub type InterfacesAdded = (OwnedObjectPath, HashMap<String, Properties>);
/// Body of an `InterfacesRemoved` signal: the object and the interfaces it lost.
pub type InterfacesRemoved = (OwnedObjectPath, Vec<String>);
/// Body of a `PropertiesChanged` signal: the interface, new values, and properties that changed
/// without their value being sent.
pub type PropertiesChanged = (String, Properties, Vec<String>);
/// Body of a `NameOwnerChanged` signal: the service, and its old and new connection. The latter is
/// empty when the service stopped.
pub type NameOwnerChanged = (String, String, String);

/// A system bus connection that is opened on first use and shared from then on.
#[derive(Debug, Clone, Default)]
pub struct SystemBus(Arc<OnceCell<Connection>>);

impl SystemBus {
    pub async fn get(&self) -> zbus::Result<&Connection> {
        self.0.get_or_try_init(Connection::system).await
    }
}

/// A service on the bus, by its well-known name.
#[derive(Debug, Clone, Copy)]
pub struct Service<'a> {
    pub conn: &'a Connection,
    pub name: &'static str,
}

impl Service<'_> {
    pub async fn call<B, R>(
        &self,
        path: &str,
        interface: &str,
        method: &str,
        body: &B,
    ) -> zbus::Result<R>
    where
        B: serde::Serialize + zbus::DynamicType,
        R: serde::de::DeserializeOwned + zbus::Type,
    {
        self.conn
            .call_method(Some(self.name), path, Some(interface), method, body)
            .await?
            .body()
            .deserialize()
    }

    pub async fn set_property(
        &self,
        path: &str,
        interface: &str,
        property: &str,
        value: Variant<'_>,
    ) -> zbus::Result<()> {
        self.call(path, PROPERTIES_IFACE, "Set", &(interface, property, value))
            .await
    }

    /// Reads every object the service has, with all properties, in one call.
    pub async fn objects(&self, root: &str) -> zbus::Result<ManagedObjects> {
        self.call(root, OBJECT_MANAGER_IFACE, "GetManagedObjects", &())
            .await
    }

    /// Streams the signals `interface.member` from all objects of the service.
    pub async fn signals(
        &self,
        interface: &'static str,
        member: &'static str,
    ) -> zbus::Result<MessageStream> {
        let rule = MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender(self.name)
            .interface(interface)
            .member(member)
            .build()?;
        MessageStream::for_match_rule(rule, self.conn, None).await
    }

    /// The unique name of the connection that provides the service, if it is running.
    pub async fn owner(&self) -> zbus::Result<Option<String>> {
        let owner = self
            .conn
            .call_method(
                Some(DBUS_SERVICE),
                "/org/freedesktop/DBus",
                Some(DBUS_SERVICE),
                "GetNameOwner",
                &self.name,
            )
            .await;
        match owner {
            Ok(message) => message.body().deserialize().map(Some),
            Err(err) if is_not_running(&err) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Streams the signals that tell when the service starts and stops.
    pub async fn owner_changes(&self) -> zbus::Result<MessageStream> {
        let rule = MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender(DBUS_SERVICE)
            .interface(DBUS_SERVICE)
            .member("NameOwnerChanged")
            .arg(0, self.name)
            .build()?;
        MessageStream::for_match_rule(rule, self.conn, None).await
    }
}

/// Reads one property, or `None` if it is missing or has another type.
pub fn property<'a, T>(properties: &'a Properties, name: &str) -> Option<T>
where
    T: TryFrom<&'a Variant<'static>>,
{
    let value: &Variant<'static> = properties.get(name)?;
    T::try_from(value).ok()
}

/// The name of the error a service answered with, unless it is a standard D-Bus one.
pub fn error_name(err: &zbus::Error) -> Option<&str> {
    match err {
        zbus::Error::MethodError(name, ..) => Some(name.as_str()),
        _ => None,
    }
}

/// Whether the call failed because the service is not running.
pub fn is_not_running(err: &zbus::Error) -> bool {
    matches!(err, zbus::Error::FDO(err) if matches!(
        **err,
        fdo::Error::NameHasNoOwner(_) | fdo::Error::ServiceUnknown(_)
    ))
}

/// Says in a few words, for the user, why a call failed.
pub fn describe(err: &zbus::Error) -> String {
    if is_not_running(err) {
        return "The service is not running".into();
    }
    let (name, detail) = match err {
        zbus::Error::MethodError(name, detail, _) => (name.to_string(), detail.as_deref()),
        zbus::Error::FDO(err) => (err.name().to_string(), err.description()),
        _ => return err.to_string(),
    };
    match detail.map(str::trim) {
        Some(detail) if !detail.is_empty() => detail.into(),
        _ => name.rsplit('.').next().unwrap_or(&name).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_leaves_out_technical_names() {
        let error = |err: fdo::Error| describe(&zbus::Error::FDO(Box::new(err)));
        assert_eq!(
            error(fdo::Error::AccessDenied("Not allowed.".into())),
            "Not allowed."
        );
        assert_eq!(error(fdo::Error::NoReply(" ".into())), "NoReply");
        assert_eq!(
            error(fdo::Error::ServiceUnknown(
                "The name is not activatable".into()
            )),
            "The service is not running"
        );
    }
}
