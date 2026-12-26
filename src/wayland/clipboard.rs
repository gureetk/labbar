//! Keeps the clipboard when the program that something was copied from closes.
//!
//! On Wayland, copied data stays in the program it came from, and is gone when that closes. So
//! labbar reads everything that is copied, and offers it itself once the clipboard becomes empty.
//! Until then the program stays in charge, because it can offer more formats than labbar keeps.

use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::pipe;
use tokio::sync::mpsc;
use wayland_client::{
    Connection, Dispatch, QueueHandle, event_created_child, globals::GlobalList,
    protocol::wl_seat::WlSeat,
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::{self, ExtDataControlManagerV1},
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};

use crate::backends::BackendEvent;
use crate::clipboard::{Clipboard, ClipboardItem, Format, MAX_FORMAT_BYTES, types_to_keep};
use crate::state::{AppState, PopupKind};
use crate::wayland::WaylandState;

/// Marks what labbar itself put on the clipboard.
const OWN_TYPE: &str = "application/x-labbar-clipboard";
/// How long the clipboard has to stay empty before labbar fills it again. Some programs, such as
/// Chromium, empty it for a moment between two copies, and the second one must not get lost.
const EMPTY_DELAY: Duration = Duration::from_millis(250);
/// How long a program may take to hand over what was copied.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Selection {
    Filled,
    /// Became empty less than [`EMPTY_DELAY`] ago.
    Emptied,
    Empty,
}

pub struct ClipboardState {
    manager: Option<ExtDataControlManagerV1>,
    device: Option<ExtDataControlDeviceV1>,
    /// The latest offer and its types. The next event says whether it is for the clipboard.
    offer: Option<(ExtDataControlOfferV1, Vec<String>)>,
    selection: Selection,
    /// Counts what is put on the clipboard, to tell which of several reads is the latest.
    copies: u32,
    events: mpsc::UnboundedSender<BackendEvent>,
}

impl ClipboardState {
    pub fn bind(
        globals: &GlobalList,
        qh: &QueueHandle<WaylandState>,
        events: mpsc::UnboundedSender<BackendEvent>,
        app: &mut AppState,
    ) -> Self {
        let manager: Option<ExtDataControlManagerV1> = globals.bind(qh, 1..=1, ()).ok();
        if manager.is_some() {
            app.clipboard = Some(Clipboard::default());
        } else {
            log::warn!("ext_data_control_v1 is missing, so labbar cannot keep copied items");
        }
        Self {
            manager,
            device: None,
            offer: None,
            selection: Selection::Empty,
            copies: 0,
            events,
        }
    }

    /// Starts to follow the clipboard of `seat`.
    pub fn follow_seat(&mut self, seat: &WlSeat, qh: &QueueHandle<WaylandState>) {
        self.unfollow_seat();
        self.device = self
            .manager
            .as_ref()
            .map(|manager| manager.get_data_device(seat, qh, ()));
    }

    pub fn unfollow_seat(&mut self) {
        if let Some((offer, _)) = self.offer.take() {
            offer.destroy();
        }
        if let Some(device) = self.device.take() {
            device.destroy();
        }
    }

    /// Something was put on the clipboard, or the clipboard became empty.
    fn on_selection(&mut self, offer: Option<ExtDataControlOfferV1>, app: &mut AppState) {
        let types = self.take_offer(offer.as_ref());
        let Some(offer) = offer else {
            self.selection = Selection::Emptied;
            let (copy, events) = (self.copies, self.events.clone());
            tokio::spawn(async move {
                tokio::time::sleep(EMPTY_DELAY).await;
                let _ = events.send(BackendEvent::ClipboardEmptied { copy });
            });
            return;
        };
        self.selection = Selection::Filled;
        if !types.iter().any(|mime| mime == OWN_TYPE) {
            self.copies += 1;
            change(app, |clipboard| clipboard.set_current(None));
            self.read(&offer, types_to_keep(&types));
        }
        offer.destroy();
    }

    /// Fills the clipboard again if it is still empty after what was on it as the `copy`th thing.
    pub fn on_emptied(&mut self, copy: u32, app: &AppState, qh: &QueueHandle<WaylandState>) {
        if copy != self.copies || self.selection != Selection::Emptied {
            return;
        }
        self.selection = Selection::Empty;
        let current = app.clipboard.as_ref().and_then(Clipboard::current);
        if let Some(item) = current {
            self.put(Arc::clone(item), qh);
        }
    }

    /// The types of `offer`, which is no longer the latest one after this.
    fn take_offer(&mut self, offer: Option<&ExtDataControlOfferV1>) -> Vec<String> {
        self.offer
            .take_if(|(latest, _)| Some(&*latest) == offer)
            .map(|(_, types)| types)
            .unwrap_or_default()
    }

    /// Asks for `types` and sends what arrives to [`Self::on_copied`].
    fn read(&self, offer: &ExtDataControlOfferV1, types: Vec<String>) {
        if types.is_empty() {
            return;
        }
        let reads: Vec<_> = types
            .into_iter()
            .filter_map(|mime| {
                let (reader, writer) = io::pipe()
                    .inspect_err(|err| log::warn!("cannot read the clipboard: {err}"))
                    .ok()?;
                offer.receive(mime.clone(), writer.as_fd());
                Some(read_format(mime, reader.into()))
            })
            .collect();
        let copy = self.copies;
        let events = self.events.clone();
        tokio::spawn(async move {
            let formats = join_all(reads).await.into_iter().flatten().collect();
            let _ = events.send(BackendEvent::Copied { copy, formats });
        });
    }

    /// Stores what was read from the clipboard.
    pub fn on_copied(
        &mut self,
        copy: u32,
        formats: Vec<Format>,
        app: &mut AppState,
        qh: &QueueHandle<WaylandState>,
    ) {
        let is_latest = copy == self.copies;
        let mut current = None;
        change(app, |clipboard| {
            let id = clipboard.add(formats);
            if is_latest {
                clipboard.set_current(id);
                current = clipboard.current().cloned();
            }
        });
        // The program may have closed right after it handed over the data.
        if let Some(item) = current.filter(|_| self.selection == Selection::Empty) {
            self.put(item, qh);
        }
    }

    /// Puts an item from the list on the clipboard again.
    pub fn use_item(&mut self, id: u32, app: &mut AppState, qh: &QueueHandle<WaylandState>) {
        let mut chosen = None;
        change(app, |clipboard| {
            clipboard.move_to_front(id);
            if clipboard.current().is_none_or(|item| item.id != id) {
                clipboard.set_current(Some(id));
                chosen = clipboard.current().cloned();
            }
        });
        if let Some(item) = chosen {
            self.copies += 1;
            self.put(item, qh);
        }
    }

    /// Forgets an item. If it is on the clipboard now, it cannot be pasted anymore either.
    pub fn remove_item(&mut self, id: u32, app: &mut AppState) {
        let mut was_current = false;
        change(app, |clipboard| {
            was_current = clipboard.current().is_some_and(|item| item.id == id);
            clipboard.remove(id);
        });
        if was_current {
            self.empty_selection();
        }
    }

    /// Forgets everything and empties the clipboard.
    pub fn clear(&mut self, app: &mut AppState) {
        change(app, Clipboard::clear);
        self.empty_selection();
    }

    fn put(&mut self, item: Arc<ClipboardItem>, qh: &QueueHandle<WaylandState>) {
        let (Some(manager), Some(device)) = (&self.manager, &self.device) else {
            return;
        };
        let source = manager.create_data_source(qh, Arc::clone(&item));
        for mime in item.types() {
            source.offer(mime.to_owned());
        }
        source.offer(OWN_TYPE.to_owned());
        device.set_selection(Some(&source));
    }

    fn empty_selection(&mut self) {
        self.copies += 1;
        if let Some(device) = &self.device {
            device.set_selection(None);
        }
    }
}

/// Changes the list, and redraws what shows it.
fn change(app: &mut AppState, change: impl FnOnce(&mut Clipboard)) {
    let Some(clipboard) = app.clipboard.as_mut() else {
        return;
    };
    let was_empty = clipboard.items().is_empty();
    change(clipboard);
    app.bar_dirty |= clipboard.items().is_empty() != was_empty;
    app.mark_popup_dirty_if_open(PopupKind::Clipboard);
}

async fn read_format(mime: String, reader: OwnedFd) -> Option<Format> {
    let read = async {
        let mut data = Vec::new();
        pipe::Receiver::from_owned_fd(reader)?
            .take(MAX_FORMAT_BYTES as u64 + 1)
            .read_to_end(&mut data)
            .await?;
        io::Result::Ok(data)
    };
    match tokio::time::timeout(READ_TIMEOUT, read).await {
        Ok(Ok(data)) if data.len() > MAX_FORMAT_BYTES => {
            log::info!("not keeping copied {mime}: it is too large");
        }
        Ok(Ok(mut data)) => {
            data.shrink_to_fit();
            return Some(Format { mime, data });
        }
        Ok(Err(err)) => log::warn!("could not read copied {mime}: {err}"),
        Err(_) => log::warn!("could not read copied {mime}: the program did not answer"),
    }
    None
}

async fn write_data(item: &ClipboardItem, mime: &str, writer: OwnedFd) -> io::Result<()> {
    let data = item.data(mime).unwrap_or_default();
    pipe::Sender::from_owned_fd(writer)?.write_all(data).await
}

impl Dispatch<ExtDataControlManagerV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &ExtDataControlManagerV1,
        _event: ext_data_control_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        use ext_data_control_device_v1::Event;
        let clipboard = &mut state.clipboard;
        match event {
            Event::DataOffer { id } => {
                if let Some((unused, _)) = clipboard.offer.replace((id, Vec::new())) {
                    unused.destroy();
                }
            }
            Event::Selection { id } => clipboard.on_selection(id, &mut state.app),
            // The text that is selected right now, for pasting with a middle click.
            Event::PrimarySelection { id } => {
                clipboard.take_offer(id.as_ref());
                if let Some(offer) = id {
                    offer.destroy();
                }
            }
            Event::Finished => clipboard.unfollow_seat(),
            _ => {}
        }
    }

    event_created_child!(WaylandState, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &ExtDataControlOfferV1,
        event: ext_data_control_offer_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event
            && let Some((latest, types)) = &mut state.clipboard.offer
            && latest == proxy
        {
            types.push(mime_type);
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, Arc<ClipboardItem>> for WaylandState {
    fn event(
        _state: &mut Self,
        proxy: &ExtDataControlSourceV1,
        event: ext_data_control_source_v1::Event,
        item: &Arc<ClipboardItem>,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                let item = Arc::clone(item);
                tokio::spawn(async move {
                    if let Err(err) = write_data(&item, &mime_type, fd).await {
                        log::debug!("could not paste {mime_type}: {err}");
                    }
                });
            }
            ext_data_control_source_v1::Event::Cancelled => proxy.destroy(),
            _ => {}
        }
    }
}
