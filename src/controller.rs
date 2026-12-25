//! Carries out what the user does in the UI, and applies what the backends report.

use std::time::Duration;

use chrono::Local;
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;
use tokio::time::Instant;
use wayland_client::{Connection, QueueHandle};

use crate::backends::{
    BackendError, BackendEvent, Backends, BrightnessKind, BrightnessState, Failure, FailureArea,
    notifications, sysfs,
};
use crate::scripts;
use crate::slider_throttle::SliderThrottle;
use crate::state::{AppState, PopupKind, Slider, UiAction, clamp_unit};
use crate::ui::bar_view;
use crate::wayland::WaylandState;

/// How long an armed Reboot or Power Off tile waits for its confirming click.
const CONFIRM_WINDOW: Duration = Duration::from_secs(3);
/// Confirming clicks sooner than this after arming are ignored, so a double-click never confirms.
const CONFIRM_MIN_DELAY: Duration = Duration::from_millis(500);

pub struct Controller {
    pub wayland: WaylandState,
    conn: Connection,
    qh: QueueHandle<WaylandState>,
    backends: Backends,
    events: mpsc::UnboundedSender<BackendEvent>,
    sliders: SliderThrottle,
    /// When the armed Reboot or Power Off tile goes back to normal.
    confirm_deadline: Option<Instant>,
    password_prompt: Option<AbortHandle>,
}

impl Controller {
    pub fn new(
        wayland: WaylandState,
        conn: Connection,
        qh: QueueHandle<WaylandState>,
        events: mpsc::UnboundedSender<BackendEvent>,
    ) -> Self {
        let controller = Self {
            wayland,
            conn,
            qh,
            backends: Backends::spawn(&events),
            events,
            sliders: SliderThrottle::default(),
            confirm_deadline: None,
            password_prompt: None,
        };
        let audio = controller.backends.audio.clone();
        start_quietly("read the audio state", async move {
            audio.refresh_until_ready().await
        });
        controller.refresh_dnd();
        controller
    }

    /// Runs what the UI asked for since the last call.
    pub fn run_actions(&mut self) {
        for action in std::mem::take(&mut self.wayland.pending_actions) {
            self.run_action(action);
        }
    }

    /// When to call [`Self::on_deadline`], if at all.
    pub fn deadline(&self) -> Option<Instant> {
        let deadlines = [self.confirm_deadline, self.sliders.deadline()];
        deadlines.into_iter().flatten().min()
    }

    pub fn on_deadline(&mut self) {
        let is_due = |deadline: Option<Instant>| deadline.is_some_and(|at| at <= Instant::now());
        if is_due(self.confirm_deadline) {
            self.disarm_confirm();
        }
        if is_due(self.sliders.deadline()) {
            for (slider, value) in self.sliders.take() {
                self.write_slider(slider, value);
            }
        }
    }

    /// Updates what changes by itself as time passes.
    pub fn on_minute(&mut self) {
        self.wayland.app.update_clock(Local::now());
        self.handle_event(BackendEvent::BatteryUpdated(sysfs::read_battery()));
    }

    /// Reads everything again that other programs may have changed without labbar noticing.
    pub fn refresh(&mut self) {
        self.refresh_audio();
        self.refresh_dnd();
        self.handle_event(BackendEvent::BatteryUpdated(sysfs::read_battery()));
        for kind in [BrightnessKind::Display, BrightnessKind::Keyboard] {
            self.handle_event(read_brightness(kind));
        }
    }

    pub fn handle_event(&mut self, event: BackendEvent) {
        use PopupKind::{Audio, Bluetooth, Calendar, ControlCenter, Wifi};
        match event {
            BackendEvent::WifiUpdated(wifi) => self.store(Wifi, |app| &mut app.wifi, wifi),
            BackendEvent::BluetoothUpdated(bluetooth) => {
                self.store(Bluetooth, |app| &mut app.bluetooth, bluetooth);
            }
            BackendEvent::AudioUpdated(audio) => self.store(Audio, |app| &mut app.audio, audio),
            BackendEvent::BatteryUpdated(battery) => {
                self.store(ControlCenter, |app| &mut app.battery, battery);
            }
            BackendEvent::DisplayBrightnessUpdated(brightness) => {
                self.store(ControlCenter, |app| &mut app.display_brightness, brightness);
            }
            BackendEvent::KbdBrightnessUpdated(brightness) => {
                self.store(ControlCenter, |app| &mut app.kbd_brightness, brightness);
            }
            BackendEvent::DndUpdated(dnd) => {
                self.store(ControlCenter, |app| &mut app.dnd_active, dnd);
            }
            BackendEvent::NotificationsUpdated(items) => {
                self.store(Calendar, |app| &mut app.notifications, items);
            }
            BackendEvent::Copied { copy, formats } => {
                let WaylandState { clipboard, app, .. } = &mut self.wayland;
                clipboard.on_copied(copy, formats, app, &self.qh);
            }
            BackendEvent::ClipboardEmptied { copy } => {
                let WaylandState { clipboard, app, .. } = &mut self.wayland;
                clipboard.on_emptied(copy, app, &self.qh);
            }
            BackendEvent::Failed(failure) => self.show_failure(failure),
            BackendEvent::PasswordNeeded { ssid, reply } => self.ask_password(ssid, reply),
        }
    }

    fn run_action(&mut self, action: UiAction) {
        match action {
            UiAction::TogglePopup {
                kind,
                anchor_rect,
                serial,
            } => self
                .wayland
                .toggle_popup(kind, anchor_rect, serial, &self.qh),
            UiAction::SetSlider {
                slider,
                value,
                final_write,
            } => self.set_slider(slider, value, final_write),

            UiAction::SpawnLauncher => {
                self.close_popup();
                self.run_script(&self.wayland.app.theme.scripts.launcher, &[]);
            }
            UiAction::SpawnNotifications => {
                self.close_popup();
                self.run_script(&self.wayland.app.theme.scripts.notifications, &[]);
            }
            UiAction::SpawnScript {
                path,
                args,
                dismiss_popup,
            } => {
                if dismiss_popup {
                    self.close_popup();
                }
                self.run_script(&path, &args);
            }
            UiAction::ToggleDnd => {
                let events = self.events.clone();
                self.start(
                    FailureArea::System,
                    "Could not switch Do Not Disturb",
                    async move {
                        let dnd = scripts::toggle_dnd().await?;
                        let _ = events.send(BackendEvent::DndUpdated(dnd));
                        Ok(())
                    },
                );
            }
            UiAction::RefreshNotifications => self.refresh_notifications(),

            UiAction::ActivateWorkspace(id) => self.wayland.activate_workspace(id),
            UiAction::ToggleToplevel(id) => match self.wayland.primary_seat() {
                Some(seat) => self.wayland.toggle_toplevel(id, seat),
                None => log::debug!("cannot toggle window {id}: no seat yet"),
            },
            UiAction::CloseToplevel(id) => self.wayland.close_toplevel(id),
            UiAction::SetTaskbarView(view) => {
                let app = &mut self.wayland.app;
                if app.settings.taskbar_view != view {
                    app.settings.taskbar_view = view;
                    app.settings.save();
                    app.bar_dirty = true;
                    app.mark_popup_dirty_if_open(PopupKind::ControlCenter);
                }
            }

            UiAction::ClipboardUse(id) => {
                let WaylandState { clipboard, app, .. } = &mut self.wayland;
                clipboard.use_item(id, app, &self.qh);
                self.close_popup();
            }
            UiAction::ClipboardRemove(id) => {
                let WaylandState { clipboard, app, .. } = &mut self.wayland;
                clipboard.remove_item(id, app);
            }
            UiAction::ClipboardClear => {
                let WaylandState { clipboard, app, .. } = &mut self.wayland;
                clipboard.clear(app);
            }

            UiAction::WifiSetPowered(powered) => {
                let wifi = self.backends.wifi.clone();
                let summary = format!("Could not turn Wi-Fi {}", on_or_off(powered));
                self.start(FailureArea::Wifi, summary, async move {
                    wifi.set_powered(powered).await
                });
            }
            UiAction::WifiScan => {
                let wifi = self.backends.wifi.clone();
                start_quietly("scan for Wi-Fi networks", async move { wifi.scan().await });
            }
            UiAction::WifiConnect { id, ssid } => {
                let wifi = self.backends.wifi.clone();
                let summary = format!("Could not connect to {ssid}");
                self.start(FailureArea::Wifi, summary, async move {
                    wifi.connect(&id).await
                });
            }
            UiAction::WifiDisconnect => {
                let wifi = self.backends.wifi.clone();
                self.start(
                    FailureArea::Wifi,
                    "Could not disconnect Wi-Fi",
                    async move { wifi.disconnect().await },
                );
            }

            UiAction::BtSetPowered(powered) => {
                let bluetooth = self.backends.bluetooth.clone();
                let summary = format!("Could not turn Bluetooth {}", on_or_off(powered));
                self.start(FailureArea::Bluetooth, summary, async move {
                    bluetooth.set_powered(powered).await
                });
            }
            UiAction::BtSetDiscovery(true) => {
                let bluetooth = self.backends.bluetooth.clone();
                self.start(
                    FailureArea::Bluetooth,
                    "Could not look for Bluetooth devices",
                    async move { bluetooth.set_discovery(true).await },
                );
            }
            UiAction::BtSetDiscovery(false) => {
                let bluetooth = self.backends.bluetooth.clone();
                start_quietly("stop looking for Bluetooth devices", async move {
                    bluetooth.set_discovery(false).await
                });
            }
            UiAction::BtConnect(path) => {
                let bluetooth = self.backends.bluetooth.clone();
                let summary = format!("Could not connect to {}", self.bluetooth_name(&path));
                self.start(FailureArea::Bluetooth, summary, async move {
                    bluetooth.connect(&path).await
                });
            }
            UiAction::BtDisconnect(path) => {
                let bluetooth = self.backends.bluetooth.clone();
                let summary = format!("Could not disconnect {}", self.bluetooth_name(&path));
                self.start(FailureArea::Bluetooth, summary, async move {
                    bluetooth.disconnect(&path).await
                });
            }
            UiAction::BtPairAndConnect(path) => {
                let bluetooth = self.backends.bluetooth.clone();
                let summary = format!("Could not pair with {}", self.bluetooth_name(&path));
                self.start(FailureArea::Bluetooth, summary, async move {
                    bluetooth.pair_and_connect(&path).await
                });
            }

            UiAction::AudioRefresh => self.refresh_audio(),
            UiAction::AudioAdjustSinkVolume(delta) => {
                self.sliders.cancel(Slider::OutputVolume);
                let audio = self.backends.audio.clone();
                let osd = self.wayland.app.theme.scripts.osd.clone();
                start_quietly("change the volume", async move {
                    audio.adjust_sink_volume(delta).await?;
                    scripts::spawn_detached(&osd, &["volume".to_owned()])
                });
            }
            UiAction::AudioToggleSinkMute => {
                let audio = self.backends.audio.clone();
                self.start(
                    FailureArea::System,
                    "Could not mute the sound",
                    async move { audio.toggle_sink_mute().await },
                );
            }
            UiAction::AudioToggleSourceMute => {
                let audio = self.backends.audio.clone();
                self.start(
                    FailureArea::System,
                    "Could not mute the microphone",
                    async move { audio.toggle_source_mute().await },
                );
            }
            UiAction::AudioSetDefault(node_id) => {
                let audio = self.backends.audio.clone();
                self.start(
                    FailureArea::System,
                    "Could not switch the audio device",
                    async move { audio.set_default(node_id).await },
                );
            }

            UiAction::AdjustDisplayBrightness(delta) => self.adjust_display_brightness(delta),

            UiAction::ArmConfirm(target) => {
                self.wayland.app.armed_confirm = Some(target);
                self.confirm_deadline = Some(Instant::now() + CONFIRM_WINDOW);
                self.wayland
                    .app
                    .mark_popup_dirty_if_open(PopupKind::ControlCenter);
            }
            UiAction::DisarmConfirm => self.disarm_confirm(),
            UiAction::PowerReboot | UiAction::PowerOff
                if !is_deliberate_confirm(self.confirm_deadline, Instant::now()) =>
            {
                log::debug!("ignoring {action:?}: confirmed too soon after arming");
            }
            UiAction::PowerSuspend => {
                let power = self.backends.power.clone();
                self.close_popup();
                self.start(FailureArea::System, "Could not suspend", async move {
                    power.suspend().await
                });
            }
            UiAction::PowerReboot => {
                let power = self.backends.power.clone();
                self.close_popup();
                self.start(FailureArea::System, "Could not restart", async move {
                    power.reboot().await
                });
            }
            UiAction::PowerOff => {
                let power = self.backends.power.clone();
                self.close_popup();
                self.start(FailureArea::System, "Could not shut down", async move {
                    power.power_off().await
                });
            }

            UiAction::RefreshExternalState => self.refresh(),
        }
    }

    /// Stores a new state, and redraws what shows it if it is different.
    fn store<T: PartialEq>(
        &mut self,
        popup: PopupKind,
        field: fn(&mut AppState) -> &mut T,
        value: T,
    ) {
        if *field(&mut self.wayland.app) != value {
            self.update(popup, |app| *field(app) = value);
        }
    }

    /// Changes something that `popup` shows. The bar shows less detail, so it is only redrawn if
    /// it would look different.
    fn update(&mut self, popup: PopupKind, change: impl FnOnce(&mut AppState)) {
        let app = &mut self.wayland.app;
        let on_bar = |app: &AppState| (bar_view::status_items(app), app.dnd_active);
        let before = on_bar(app);
        change(app);
        app.bar_dirty |= on_bar(app) != before;
        app.mark_popup_dirty_if_open(popup);
    }

    /// Closes the popover right away, so that its grab does not get in the way of what follows.
    fn close_popup(&mut self) {
        self.wayland.close_popup();
        self.confirm_deadline = None;
        let _ = self.conn.flush(); // The event loop reports a lost connection.
    }

    fn disarm_confirm(&mut self) {
        self.confirm_deadline = None;
        let app = &mut self.wayland.app;
        if app.armed_confirm.take().is_some() {
            app.mark_popup_dirty_if_open(PopupKind::ControlCenter);
        }
    }

    /// Runs an action that the user asked for, and tells them if it does not work.
    fn start(
        &mut self,
        area: FailureArea,
        summary: impl Into<String>,
        action: impl Future<Output = Result<(), BackendError>> + Send + 'static,
    ) {
        let app = &mut self.wayland.app;
        if app.popup_error.take().is_some() {
            app.popup_dirty = true;
        }
        let summary = summary.into();
        let events = self.events.clone();
        tokio::spawn(async move {
            if let Err(err) = action.await {
                report(&events, area, summary, &err);
            }
        });
    }

    /// Shows why an action did not work, in its popover if that is open.
    fn show_failure(&mut self, failure: Failure) {
        let popup = match failure.area {
            FailureArea::Wifi => Some(PopupKind::Wifi),
            FailureArea::Bluetooth => Some(PopupKind::Bluetooth),
            FailureArea::System => None,
        };
        let app = &mut self.wayland.app;
        if popup.is_some() && app.active_popup == popup {
            app.popup_error = Some(failure.reason);
            app.popup_dirty = true;
            return;
        }
        start_quietly("send a notification", async move {
            notifications::send(&failure.summary, &failure.reason).await
        });
    }

    fn run_script(&self, path: &str, args: &[String]) {
        if let Err(err) = scripts::spawn_detached(path, args) {
            let name = path.rsplit('/').next().unwrap_or(path);
            let summary = format!("Could not start {name}");
            report(&self.events, FailureArea::System, summary, &err);
        }
    }

    /// Lets the user type a Wi-Fi password. The prompt goes away when nobody waits for it anymore.
    fn ask_password(&mut self, ssid: String, mut reply: oneshot::Sender<Option<String>>) {
        self.close_popup();
        let events = self.events.clone();
        let prompt = tokio::spawn(async move {
            let password = tokio::select! {
                password = scripts::ask_password(&ssid) => password,
                () = reply.closed() => return,
            };
            match password {
                Ok(password) => {
                    let _ = reply.send(password);
                }
                Err(err) => {
                    let summary = "Could not ask for the Wi-Fi password".to_owned();
                    report(&events, FailureArea::Wifi, summary, &err);
                }
            }
        });
        if let Some(previous) = self.password_prompt.replace(prompt.abort_handle()) {
            previous.abort();
        }
    }

    fn refresh_audio(&self) {
        let audio = self.backends.audio.clone();
        start_quietly("read the audio state", async move { audio.refresh().await });
    }

    fn refresh_dnd(&self) {
        let events = self.events.clone();
        start_quietly("read the Do Not Disturb state", async move {
            let dnd = scripts::query_dnd().await;
            let _ = events.send(BackendEvent::DndUpdated(*dnd.as_ref().unwrap_or(&false)));
            dnd.map(drop)
        });
    }

    fn refresh_notifications(&self) {
        let events = self.events.clone();
        start_quietly("read recent notifications", async move {
            let (items, result) = match notifications::recent().await {
                Ok(items) => (Some(items), Ok(())),
                Err(err) => (None, Err(err)),
            };
            let _ = events.send(BackendEvent::NotificationsUpdated(items));
            result
        });
    }

    fn bluetooth_name(&self, path: &str) -> String {
        let bluetooth = &self.wayland.app.bluetooth;
        let mut devices = bluetooth.paired.iter().chain(&bluetooth.discovered);
        devices
            .find(|device| device.path == path)
            .map_or_else(|| "the device".to_owned(), |device| device.name.clone())
    }

    /// Shows the new position of a slider at once. The system follows a little later while the
    /// slider is being dragged, and right away when it is dropped.
    fn set_slider(&mut self, slider: Slider, value: f32, final_write: bool) {
        let value = clamp_unit(value);
        let popup = match slider {
            Slider::OutputVolume | Slider::InputVolume => PopupKind::Audio,
            Slider::DisplayBrightness | Slider::KeyboardBrightness => PopupKind::ControlCenter,
        };
        self.update(popup, |app| {
            let brightness = match slider {
                Slider::OutputVolume => {
                    app.audio.sink_volume = value;
                    return;
                }
                Slider::InputVolume => {
                    app.audio.source_volume = value;
                    return;
                }
                Slider::DisplayBrightness => &mut app.display_brightness,
                Slider::KeyboardBrightness => &mut app.kbd_brightness,
            };
            if let Some(brightness) = brightness {
                brightness.current = brightness.raw_from_percent(value);
            }
        });

        if final_write {
            self.sliders.cancel(slider);
            self.write_slider(slider, value);
        } else {
            self.sliders.queue(slider, value, Instant::now());
        }
    }

    fn write_slider(&self, slider: Slider, value: f32) {
        let app = &self.wayland.app;
        let audio = self.backends.audio.clone();
        match slider {
            Slider::OutputVolume => start_quietly("set the volume", async move {
                audio.set_sink_volume(value).await
            }),
            Slider::InputVolume => start_quietly("set the microphone volume", async move {
                audio.set_source_volume(value).await
            }),
            Slider::DisplayBrightness | Slider::KeyboardBrightness => {
                let brightness = if slider == Slider::DisplayBrightness {
                    &app.display_brightness
                } else {
                    &app.kbd_brightness
                };
                if let Some(brightness) = brightness {
                    let level = brightness.raw_from_percent(value);
                    let write = self.write_brightness(brightness, level);
                    start_quietly("set the brightness", write);
                }
            }
        }
    }

    fn adjust_display_brightness(&mut self, delta: f32) {
        self.sliders.cancel(Slider::DisplayBrightness);
        let Some(brightness) = self.wayland.app.display_brightness.clone() else {
            return;
        };
        let level = brightness.raw_after_step(delta);
        let write = self.write_brightness(&brightness, level);
        let osd = self.wayland.app.theme.scripts.osd.clone();
        start_quietly("change the brightness", async move {
            write.await?;
            scripts::spawn_detached(&osd, &["brightness".to_owned()])
        });
        self.update(PopupKind::ControlCenter, |app| {
            app.display_brightness = Some(BrightnessState {
                current: level,
                ..brightness
            });
        });
    }

    /// Sets a device to `level`. If that fails, the slider goes back to where the device really is.
    fn write_brightness(
        &self,
        brightness: &BrightnessState,
        level: u32,
    ) -> impl Future<Output = Result<(), BackendError>> + Send + 'static {
        let kind = brightness.kind;
        let device = brightness.device.clone();
        let power = self.backends.power.clone();
        let events = self.events.clone();
        async move {
            let result = power.set_brightness(kind.subsystem(), &device, level).await;
            if result.is_err() {
                let _ = events.send(read_brightness(kind));
            }
            result
        }
    }
}

fn read_brightness(kind: BrightnessKind) -> BackendEvent {
    match kind {
        BrightnessKind::Display => {
            BackendEvent::DisplayBrightnessUpdated(sysfs::read_display_brightness())
        }
        BrightnessKind::Keyboard => {
            BackendEvent::KbdBrightnessUpdated(sysfs::read_kbd_brightness())
        }
    }
}

/// Runs something in the background. If it does not work, only the log says so.
fn start_quietly(
    what: &'static str,
    action: impl Future<Output = Result<(), BackendError>> + Send + 'static,
) {
    tokio::spawn(async move {
        if let Err(err) = action.await {
            log::warn!("failed to {what}: {err}");
        }
    });
}

/// Logs why an action did not work and passes it on to be shown to the user.
fn report(
    events: &mpsc::UnboundedSender<BackendEvent>,
    area: FailureArea,
    summary: String,
    err: &BackendError,
) {
    if matches!(err, BackendError::Canceled) {
        return;
    }
    log::warn!("{summary}: {err}");
    let reason = err.reason();
    let _ = events.send(BackendEvent::Failed(Failure {
        area,
        summary,
        reason,
    }));
}

fn on_or_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// Whether a confirming click came long enough after the click that armed the action.
fn is_deliberate_confirm(confirm_deadline: Option<Instant>, now: Instant) -> bool {
    confirm_deadline.is_some_and(|deadline| now + CONFIRM_WINDOW >= deadline + CONFIRM_MIN_DELAY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_click_does_not_confirm_power_actions() {
        let armed_at = Instant::now();
        let deadline = Some(armed_at + CONFIRM_WINDOW);
        let after_ms = |ms| armed_at + Duration::from_millis(ms);

        assert!(!is_deliberate_confirm(deadline, after_ms(0)));
        assert!(!is_deliberate_confirm(deadline, after_ms(499)));
        assert!(is_deliberate_confirm(deadline, after_ms(500)));
        assert!(!is_deliberate_confirm(None, after_ms(1000)));
    }

    #[tokio::test]
    async fn only_real_failures_are_reported() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        report(
            &tx,
            FailureArea::Wifi,
            "Could not connect to Cafe".into(),
            &BackendError::Canceled,
        );
        report(
            &tx,
            FailureArea::Wifi,
            "Could not connect to Home".into(),
            &BackendError::Failed("Wrong password".into()),
        );
        let Some(BackendEvent::Failed(failure)) = rx.recv().await else {
            panic!("expected a failure");
        };
        assert_eq!(failure.summary, "Could not connect to Home");
        assert_eq!(failure.reason, "Wrong password");
        assert!(rx.is_empty());
    }
}
