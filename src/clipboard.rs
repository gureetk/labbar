//! What the user copied recently. It is only kept in memory, so nothing copied ends up on disk.

use std::sync::Arc;

const MAX_ITEMS: usize = 20;
/// Limit for all items together. The oldest go first, and the newest stays whatever its size.
const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;
/// Anything larger than this is not kept.
pub const MAX_FORMAT_BYTES: usize = 32 * 1024 * 1024;
const MAX_LABEL_CHARS: usize = 120;

/// Names for UTF-8 text that labbar asks for, best first.
const TEXT_TYPES: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
/// Older names for text, which some programs still look for.
const LEGACY_TEXT_TYPES: [&str; 2] = ["TEXT", "STRING"];
const FILES_TYPE: &str = "text/uri-list";
/// Kept as they are: formatted text, and files that were copied or cut in a file manager.
const OTHER_TYPES: [&str; 4] = [
    "text/html",
    FILES_TYPE,
    "x-special/gnome-copied-files",
    "application/x-kde-cutselection",
];
/// Password managers and browsers add this to passwords, to keep them out of clipboard histories.
const SECRET_TYPE: &str = "x-kde-passwordManagerHint";

/// Which of the offered types to keep. Empty for passwords and for formats labbar does not know.
pub fn types_to_keep(offered: &[String]) -> Vec<String> {
    let find = |wanted: &str| {
        offered
            .iter()
            .find(|mime| mime.eq_ignore_ascii_case(wanted))
    };
    if find(SECRET_TYPE).is_some() {
        return Vec::new();
    }
    let text = TEXT_TYPES.into_iter().find_map(find);
    let others = OTHER_TYPES.into_iter().filter_map(find);
    // Programs offer the same picture in many formats. One is enough, and all of them read PNG.
    let image = find("image/png").or_else(|| offered.iter().find(|mime| is_image(mime)));
    text.into_iter()
        .chain(others)
        .chain(image)
        .cloned()
        .collect()
}

fn is_image(mime: &str) -> bool {
    mime.starts_with("image/")
}

fn is_text(mime: &str) -> bool {
    TEXT_TYPES
        .iter()
        .any(|text| text.eq_ignore_ascii_case(mime))
}

/// Something copied, in one of the formats it was offered in.
#[derive(Clone, PartialEq, Eq)]
pub struct Format {
    pub mime: String,
    pub data: Vec<u8>,
}

/// Leaves out the data, so that nothing copied can end up in a log.
impl std::fmt::Debug for Format {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({} bytes)", self.mime, self.data.len())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Text,
    Image,
    Files,
}

#[derive(Debug)]
pub struct ClipboardItem {
    pub id: u32,
    pub kind: ItemKind,
    /// Describes the item on one line.
    pub label: String,
    formats: Vec<Format>,
}

impl ClipboardItem {
    fn new(id: u32, formats: Vec<Format>) -> Self {
        let (kind, label) = describe(&formats);
        Self {
            id,
            kind,
            label,
            formats,
        }
    }

    /// All types that other programs can ask for with [`Self::data`].
    pub fn types(&self) -> impl Iterator<Item = &str> {
        let has_text = self.formats.iter().any(|format| is_text(&format.mime));
        let text = TEXT_TYPES.into_iter().chain(LEGACY_TEXT_TYPES);
        let others = self.formats.iter().map(|format| format.mime.as_str());
        text.filter(move |_| has_text)
            .chain(others.filter(|mime| !is_text(mime)))
    }

    pub fn data(&self, mime: &str) -> Option<&[u8]> {
        let wants_text = is_text(mime) || LEGACY_TEXT_TYPES.contains(&mime);
        self.formats
            .iter()
            .find(|format| format.mime == mime || (wants_text && is_text(&format.mime)))
            .map(|format| format.data.as_slice())
    }

    fn size(&self) -> usize {
        self.formats.iter().map(|format| format.data.len()).sum()
    }
}

/// Recently copied items, newest first.
#[derive(Debug, Clone, Default)]
pub struct Clipboard {
    items: Vec<Arc<ClipboardItem>>,
    /// The item that is on the clipboard now. `None` if that is something labbar did not keep.
    current: Option<u32>,
    last_id: u32,
}

impl Clipboard {
    pub fn items(&self) -> &[Arc<ClipboardItem>] {
        &self.items
    }

    pub fn current(&self) -> Option<&Arc<ClipboardItem>> {
        self.items.iter().find(|item| Some(item.id) == self.current)
    }

    pub fn set_current(&mut self, id: Option<u32>) {
        self.current = id;
    }

    /// Adds what was just copied and returns its id, or `None` if there was nothing in it.
    /// Copying the same thing again moves it to the front.
    pub fn add(&mut self, mut formats: Vec<Format>) -> Option<u32> {
        formats.retain(|format| !format.data.is_empty());
        let main = formats.first()?;
        self.items.retain(|item| item.formats.first() != Some(main));

        self.last_id += 1;
        let item = ClipboardItem::new(self.last_id, formats);
        self.items.insert(0, Arc::new(item));
        self.drop_oldest();
        Some(self.last_id)
    }

    fn drop_oldest(&mut self) {
        let mut total = 0;
        let kept = self.items.iter().take(MAX_ITEMS).take_while(|item| {
            total += item.size();
            total <= MAX_TOTAL_BYTES
        });
        let kept = kept.count().max(1);
        self.items.truncate(kept);
    }

    /// Moves an item to the front.
    pub fn move_to_front(&mut self, id: u32) {
        if let Some(position) = self.items.iter().position(|item| item.id == id) {
            self.items[..=position].rotate_right(1);
        }
    }

    pub fn remove(&mut self, id: u32) {
        self.items.retain(|item| item.id != id);
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.current = None;
    }
}

/// Works out what an item is, and a short description of it.
fn describe(formats: &[Format]) -> (ItemKind, String) {
    let data = |is_wanted: fn(&str) -> bool| {
        let format = formats.iter().find(|format| is_wanted(&format.mime));
        format.map(|format| format.data.as_slice())
    };
    let text = data(is_text).map(String::from_utf8_lossy);

    if let Some(names) = data(|mime| mime == FILES_TYPE).and_then(file_names) {
        return (ItemKind::Files, names);
    }
    if let Some(image) = data(is_image) {
        // Browsers add the address of a copied picture. Other programs add a picture of copied text.
        let only_address = |text: &str| {
            let text = text.trim();
            (text.contains("://") || text.starts_with("data:"))
                && !text.contains(char::is_whitespace)
        };
        if text.as_deref().is_none_or(only_address) {
            return (ItemKind::Image, image_label(image));
        }
    }
    let html = || data(|mime| mime == "text/html").map(String::from_utf8_lossy);
    let label = single_line(&text.or_else(html).unwrap_or_default());
    if label.is_empty() {
        return (ItemKind::Text, "Blank text".to_owned());
    }
    (ItemKind::Text, label)
}

/// Puts the start of `text` on one line.
fn single_line(text: &str) -> String {
    let mut line = String::new();
    for word in text.split(|c: char| c.is_whitespace() || c.is_control()) {
        if word.is_empty() {
            continue;
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.extend(word.chars().take(MAX_LABEL_CHARS));
        if line.chars().count() >= MAX_LABEL_CHARS {
            break;
        }
    }
    line
}

/// Names the local files in a `text/uri-list`, or returns `None` if there are none.
fn file_names(list: &[u8]) -> Option<String> {
    let list = String::from_utf8_lossy(list);
    let mut paths = list
        .lines()
        .filter_map(|line| line.trim().strip_prefix("file://"));
    let first = paths.next()?.trim_end_matches('/');
    let name = decode_percent(first.rsplit('/').next().unwrap_or(first));
    let name = single_line(&name);
    Some(match paths.count() {
        0 => name,
        more => format!("{name} and {more} more"),
    })
}

/// Turns `%20` and the like back into the characters they stand for.
fn decode_percent(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        let hex = |digit: u8| char::from(digit).to_digit(16);
        if let [b'%', high, low, after @ ..] = rest
            && let (Some(high), Some(low)) = (hex(*high), hex(*low))
        {
            bytes.push((high * 16 + low) as u8);
            rest = after;
        } else {
            bytes.push(*first);
            rest = tail;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Describes an image by its size, which a PNG states at the start.
fn image_label(data: &[u8]) -> String {
    let size = match data.len() {
        bytes if bytes < 1_000_000 => format!("{} KB", bytes.div_ceil(1000)),
        bytes => format!("{:.1} MB", bytes as f32 / 1e6),
    };
    let number = |at: usize| {
        let bytes = data.get(at..at + 4)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?))
    };
    let dimensions = data
        .starts_with(b"\x89PNG")
        .then(|| number(16).zip(number(20)))
        .flatten();
    match dimensions {
        Some((width, height)) => format!("Image, {width} × {height}, {size}"),
        None => format!("Image, {size}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(mime: &str, data: impl AsRef<[u8]>) -> Format {
        Format {
            mime: mime.to_owned(),
            data: data.as_ref().to_owned(),
        }
    }

    fn text(content: &str) -> Vec<Format> {
        vec![format("text/plain", content)]
    }

    fn labels(clipboard: &Clipboard) -> Vec<&str> {
        let items = clipboard.items().iter();
        items.map(|item| item.label.as_str()).collect()
    }

    fn keep(offered: &[&str]) -> Vec<String> {
        let offered: Vec<String> = offered.iter().map(|&mime| mime.to_owned()).collect();
        types_to_keep(&offered)
    }

    #[test]
    fn keeps_each_kind_of_content_once() {
        let browser_image = [
            "text/html",
            "text/plain",
            "image/jpeg",
            "image/png",
            "image/bmp",
        ];
        assert_eq!(
            keep(&browser_image),
            ["text/plain", "text/html", "image/png"]
        );
        let gtk_text = ["TEXT", "STRING", "UTF8_STRING", "text/plain;charset=UTF-8"];
        assert_eq!(keep(&gtk_text), ["text/plain;charset=UTF-8"]);
        assert_eq!(
            keep(&["image/svg+xml", "application/x-inkscape"]),
            ["image/svg+xml"]
        );
        assert!(keep(&["application/x-unknown"]).is_empty());
    }

    #[test]
    fn passwords_are_not_kept() {
        assert!(keep(&["text/plain", "x-kde-passwordManagerHint"]).is_empty());
    }

    #[test]
    fn text_can_be_pasted_under_every_name() {
        let mut clipboard = Clipboard::default();
        clipboard.add(vec![
            format("text/plain;charset=UTF-8", "hé"),
            format("text/html", "<b>hé</b>"),
        ]);
        let item = &clipboard.items()[0];
        let types: Vec<&str> = item.types().collect();
        assert_eq!(
            types,
            [
                "text/plain;charset=utf-8",
                "UTF8_STRING",
                "text/plain",
                "TEXT",
                "STRING",
                "text/html"
            ]
        );
        for mime in &types[..5] {
            assert_eq!(item.data(mime), Some("hé".as_bytes()));
        }
        assert_eq!(item.data("text/html"), Some("<b>hé</b>".as_bytes()));
        assert_eq!(item.data("image/png"), None);
    }

    #[test]
    fn newest_comes_first_without_duplicates() {
        let mut clipboard = Clipboard::default();
        let first = clipboard.add(text("one")).unwrap();
        clipboard.add(text("two"));
        clipboard.add(text("three"));
        assert_eq!(labels(&clipboard), ["three", "two", "one"]);

        let again = clipboard.add(text("one")).unwrap();
        assert_ne!(first, again);
        assert_eq!(labels(&clipboard), ["one", "three", "two"]);

        let last = clipboard.items()[2].id;
        clipboard.move_to_front(last);
        assert_eq!(labels(&clipboard), ["two", "one", "three"]);

        assert_eq!(clipboard.add(text("")), None);
        assert_eq!(clipboard.items().len(), 3);
    }

    #[test]
    fn oldest_items_go_when_there_are_too_many_or_they_are_too_large() {
        let mut clipboard = Clipboard::default();
        for number in 0..MAX_ITEMS + 5 {
            clipboard.add(text(&number.to_string()));
        }
        assert_eq!(clipboard.items().len(), MAX_ITEMS);
        assert_eq!(clipboard.items()[0].label, (MAX_ITEMS + 4).to_string());

        let image = |size: usize| vec![format("image/png", vec![7; size])];
        clipboard.add(image(MAX_TOTAL_BYTES - 1000));
        assert_eq!(clipboard.items().len(), MAX_ITEMS);
        clipboard.add(image(1001));
        assert_eq!(clipboard.items().len(), 1);

        // The newest is what the user wants to paste next, so it stays whatever its size.
        clipboard.add(image(MAX_TOTAL_BYTES * 2));
        assert_eq!(clipboard.items().len(), 1);
        clipboard.add(text("small"));
        assert_eq!(labels(&clipboard), ["small"]);
    }

    #[test]
    fn current_item_is_gone_once_removed() {
        let mut clipboard = Clipboard::default();
        let id = clipboard.add(text("one"));
        clipboard.set_current(id);
        assert_eq!(clipboard.current().unwrap().label, "one");
        clipboard.remove(id.unwrap());
        assert!(clipboard.current().is_none());
    }

    #[test]
    fn labels_say_what_was_copied() {
        let label = |formats: &[Format]| describe(formats);

        assert_eq!(
            label(&text("  fn main() {\n\tprintln!();\n}\n")),
            (ItemKind::Text, "fn main() { println!(); }".into())
        );
        assert_eq!(label(&text(" \n ")).1, "Blank text");
        assert_eq!(
            label(&text(&"ä".repeat(5000))).1.chars().count(),
            MAX_LABEL_CHARS
        );

        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend([0, 0, 10, 0, 0, 0, 6, 64]);
        png.resize(1_250_000, 0);
        let png = format("image/png", png);
        let image = (ItemKind::Image, "Image, 2560 × 1600, 1.2 MB".to_owned());
        assert_eq!(label(std::slice::from_ref(&png)), image);
        let address = format("text/plain", "https://example.org/cat.png");
        assert_eq!(label(&[address, png.clone()]), image);
        // A spreadsheet offers a picture of the cells too.
        let cells = format("text/plain", "a\tb");
        assert_eq!(label(&[cells, png]), (ItemKind::Text, "a b".into()));
        assert_eq!(label(&[format("image/png", "x")]).1, "Image, 1 KB");

        let files = "file:///home/me/My%20caf%C3%A9.pdf\r\nfile:///tmp/b\r\n";
        assert_eq!(
            label(&[format("text/uri-list", files)]),
            (ItemKind::Files, "My café.pdf and 1 more".into())
        );
        assert_eq!(decode_percent("100%"), "100%");
        assert_eq!(decode_percent("%zz%4"), "%zz%4");
    }

    #[test]
    fn copied_content_stays_out_of_logs() {
        let shown = format!("{:?}", text("hunter2"));
        assert_eq!(shown, "[text/plain (7 bytes)]");
    }
}
