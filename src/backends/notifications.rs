//! Desktop notifications: lists the recent ones from `mako`, and sends labbar's own.
//!
//! Nothing stays connected to the session bus in between.

use std::collections::HashMap;

use zbus::proxy::{CacheProperties, MethodFlags};
use zbus::{Connection, OwnedVariant, Variant};

use super::BackendError;
use super::dbus::is_not_running;

/// Service and interface that every notification daemon has, mako included.
const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
const MAKO_PATH: &str = "/fr/emersion/Mako";
const MAKO_INTERFACE: &str = "fr.emersion.Mako";

/// App name `osd.sh` gives its volume and brightness pop-ups. They are not worth listing.
const OSD_APP_NAME: &str = "osd";
/// `notify-send` reports itself as the app unless told otherwise, which says nothing useful.
const NOTIFY_SEND_APP_NAME: &str = "notify-send";
/// Longest text kept per field, in characters. A popover row has room for less.
const MAX_TEXT_CHARS: usize = 160;
const URGENCY_CRITICAL: u8 = 2;

/// One notification as listed in the calendar popover, already reduced to plain single-line text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// Empty when the sender did not give a useful name.
    pub app_name: String,
    pub summary: String,
    pub body: String,
    pub critical: bool,
}

type RawNotification = HashMap<String, OwnedVariant>;

/// Lists the notifications on screen and in mako's history, newest first.
///
/// mako's `max-history` setting limits how many there are (5 by default).
pub async fn recent() -> Result<Vec<Notification>, BackendError> {
    let conn = Connection::session().await?;
    let proxy: zbus::Proxy<'_> = zbus::proxy::Builder::new(&conn)
        .destination(NOTIFICATIONS)
        .path(MAKO_PATH)
        .interface(MAKO_INTERFACE)
        .cache_properties(CacheProperties::No)
        .build()
        .await?;

    let mut raw = list(&proxy, "ListNotifications").await?;
    raw.extend(list(&proxy, "ListHistory").await?);
    Ok(newest_first(&raw))
}

/// Shows a notification from labbar.
pub async fn send(summary: &str, body: &str) -> Result<(), BackendError> {
    let (replaces, icon, expire_timeout) = (0_u32, "", -1_i32);
    let actions: &[&str] = &[];
    let hints: HashMap<&str, Variant<'_>> = HashMap::new();
    Connection::session()
        .await?
        .call_method(
            Some(NOTIFICATIONS),
            "/org/freedesktop/Notifications",
            Some(NOTIFICATIONS),
            "Notify",
            &(
                "labbar",
                replaces,
                icon,
                summary,
                escape_markup(body),
                actions,
                hints,
                expire_timeout,
            ),
        )
        .await?;
    Ok(())
}

/// Keeps characters that mean something in a notification body from being read as markup.
fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

async fn list(
    proxy: &zbus::Proxy<'_>,
    method: &'static str,
) -> Result<Vec<RawNotification>, BackendError> {
    // Without `NO_AUTO_START`, D-Bus would launch mako just to answer that there is nothing to list.
    match proxy
        .call_with_flags(method, MethodFlags::NO_AUTO_START, &())
        .await
    {
        Ok(reply) => Ok(reply.unwrap_or_default()),
        Err(err) if is_not_running(&err) => Ok(Vec::new()),
        Err(err) => Err(err.into()),
    }
}

/// mako numbers notifications as they arrive, so the highest id is the newest.
fn newest_first(raw: &[RawNotification]) -> Vec<Notification> {
    let mut items: Vec<(u32, Notification)> = raw
        .iter()
        .filter_map(|fields| Some((id(fields), parse(fields)?)))
        .collect();
    items.sort_by_key(|(id, _)| std::cmp::Reverse(*id));
    items.into_iter().map(|(_, item)| item).collect()
}

fn id(fields: &RawNotification) -> u32 {
    fields
        .get("id")
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(0)
}

/// Returns `None` for pop-ups that are not worth listing.
fn parse(fields: &RawNotification) -> Option<Notification> {
    let text = |key: &str| {
        fields
            .get(key)
            .and_then(|value| <&str>::try_from(value).ok())
            .unwrap_or("")
    };

    let app_name = text("app-name");
    if app_name == OSD_APP_NAME {
        return None;
    }
    let app_name = if app_name == NOTIFY_SEND_APP_NAME {
        String::new()
    } else {
        single_line(app_name)
    };
    let mut summary = single_line(text("summary"));
    let mut body = single_line(&strip_markup(text("body")));
    if summary.is_empty() {
        summary = std::mem::take(&mut body);
    }
    if summary.is_empty() {
        return None;
    }

    Some(Notification {
        app_name,
        summary,
        body,
        critical: fields
            .get("urgency")
            .and_then(|value| u8::try_from(value).ok())
            == Some(URGENCY_CRITICAL),
    })
}

/// Collapses whitespace and line breaks to single spaces and drops other control characters.
fn single_line(text: &str) -> String {
    let mut line = String::new();
    let words = text.split(|c: char| c.is_whitespace() || c.is_control());
    for word in words.filter(|word| !word.is_empty()) {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
        if line.len() > MAX_TEXT_CHARS * 4 {
            break; // Enough for `MAX_TEXT_CHARS` characters of any script.
        }
    }
    if let Some((end, _)) = line.char_indices().nth(MAX_TEXT_CHARS) {
        line.truncate(end);
    }
    line
}

/// Removes the tags and entities that the notification spec allows in a body.
fn strip_markup(body: &str) -> String {
    let mut plain = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(pos) = rest.find(['<', '&']) {
        plain.push_str(&rest[..pos]);
        rest = &rest[pos..];

        if let Some(len) = tag_len(rest) {
            if rest[..len].starts_with("<br") {
                plain.push(' ');
            }
            rest = &rest[len..];
        } else if let Some((ch, len)) = entity(rest) {
            plain.push(ch);
            rest = &rest[len..];
        } else {
            // A lone `<` or `&` is ordinary text.
            plain.push_str(&rest[..1]);
            rest = &rest[1..];
        }
    }
    plain.push_str(rest);
    plain
}

/// Length of the tag at the start of `text`, if there is one.
fn tag_len(text: &str) -> Option<usize> {
    let inner = text.strip_prefix('<')?;
    let name = inner.strip_prefix('/').unwrap_or(inner);
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    text.find('>').map(|end| end + 1)
}

/// The character for the entity at the start of `text`, and the entity's length.
fn entity(text: &str) -> Option<(char, usize)> {
    let inner = text.strip_prefix('&')?;
    let (name, _) = inner.split_once(';')?;
    let ch = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)?
        }
    };
    Some((ch, name.len() + 2))
}

#[cfg(test)]
mod tests {
    use zbus::Variant;

    use super::*;

    fn raw(id: u32, app: &str, summary: &str, body: &str, urgency: u8) -> RawNotification {
        [
            ("id", Variant::from(id)),
            ("app-name", Variant::from(app)),
            ("summary", Variant::from(summary)),
            ("body", Variant::from(body)),
            ("urgency", Variant::from(urgency)),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.try_into().unwrap()))
        .collect()
    }

    #[test]
    fn lists_newest_first_without_osd_popups_or_empty_entries() {
        let items = newest_first(&[
            raw(7, "LibreWolf", "Download finished", "alpine.iso", 1),
            raw(12, "osd", "Volume 45%", "", 0),
            raw(9, "notify-send", "Battery low", "", 2),
            raw(8, "app", "", "", 1),
            raw(11, "app", "", "Only a body", 1),
        ]);

        let summaries: Vec<&str> = items.iter().map(|n| n.summary.as_str()).collect();
        assert_eq!(
            summaries,
            ["Only a body", "Battery low", "Download finished"]
        );
        assert_eq!(items[0].body, "");
        assert_eq!(items[1].app_name, "");
        assert!(items[1].critical);
        assert_eq!(items[2].app_name, "LibreWolf");
        assert!(!items[2].critical);
    }

    #[test]
    fn missing_or_mistyped_fields_do_not_panic() {
        let mut fields = raw(1, "app", "Title", "Body", 1);
        fields.insert(
            "urgency".to_owned(),
            Variant::from("high").try_into().unwrap(),
        );
        fields.remove("body");
        let item = parse(&fields).unwrap();
        assert_eq!((item.body.as_str(), item.critical), ("", false));
        assert_eq!(parse(&HashMap::new()), None);
    }

    #[test]
    fn body_markup_becomes_plain_text() {
        for (markup, plain) in [
            ("<b>Bold</b> &amp; <i>it</i>", "Bold & it"),
            ("<a href=\"https://x.org/?a=1\">link</a>", "link"),
            ("one<br/>two", "one two"),
            ("1 < 2 && 3 > 2", "1 < 2 && 3 > 2"),
            ("caf&#233; &#x2713; &bogus; &", "café ✓ &bogus; &"),
            ("ends with <b", "ends with <b"),
            ("&lt;b&gt;", "<b>"),
            ("日本 <u>語</u>", "日本 語"),
        ] {
            assert_eq!(strip_markup(markup), plain, "{markup}");
            assert_eq!(strip_markup(&escape_markup(markup)), markup);
        }
    }

    #[test]
    fn long_or_multiline_text_is_kept_to_one_short_line() {
        assert_eq!(single_line("  a\n\n b\t c\u{7} "), "a b c");
        assert_eq!(single_line(&"é".repeat(500)).chars().count(), 160);
        assert_eq!(single_line(&"wörd ".repeat(500)).chars().count(), 160);
    }
}
