use std::os::fd::{AsFd, AsRawFd, RawFd};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use chrono::Local;
use labbar::backends::{
    AudioBackend, BackendEvent, Backends, BrightnessState, PowerBackend, notifications, sysfs,
};
use labbar::scripts;
use labbar::settings::Settings;
use labbar::state::{AppState, PopupKind, UiAction, duration_until_next_minute};
use labbar::theme::Theme;
use labbar::wayland::WaylandState;
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::process::Command;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio::time::Instant;
use wayland_client::{
    Connection, QueueHandle, backend::WaylandError, globals::registry_queue_init,
};

const SLIDER_THROTTLE_INTERVAL: Duration = Duration::from_millis(50);

/// How long an armed Reboot/Power Off tile waits for its confirming click.
const CONFIRM_WINDOW: Duration = Duration::from_secs(3);
/// Confirming clicks sooner than this after arming are ignored, so a double-click never confirms.
const CONFIRM_MIN_DELAY: Duration = Duration::from_millis(500);

/// Keeps a cloned Wayland `Connection` alive for `tokio::io::unix::AsyncFd`.
struct WaylandFd(Connection);

impl AsRawFd for WaylandFd {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_fd().as_raw_fd()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingBrightnessWrite {
    subsystem: String,
    device: String,
    value: u32,
}

#[derive(Debug, Default, PartialEq)]
struct PendingSliderFlush {
    sink_volume: Option<f32>,
    source_volume: Option<f32>,
    display_brightness: Option<PendingBrightnessWrite>,
    kbd_brightness: Option<PendingBrightnessWrite>,
}

/// Coalesces non-final slider drag writes behind a single optional 50 ms one-shot timer.
///
/// Registers zero wakeups when idle (`deadline == None`) and preserves the initial deadline
/// during continuous drags so writes throttle cleanly instead of starving.
#[derive(Debug, Default)]
struct SliderThrottle {
    sink_volume: Option<f32>,
    source_volume: Option<f32>,
    display_brightness: Option<PendingBrightnessWrite>,
    kbd_brightness: Option<PendingBrightnessWrite>,
    deadline: Option<Instant>,
}

impl SliderThrottle {
    fn has_pending(&self) -> bool {
        self.sink_volume.is_some()
            || self.source_volume.is_some()
            || self.display_brightness.is_some()
            || self.kbd_brightness.is_some()
    }

    fn arm_if_needed(&mut self, now: Instant) {
        if self.deadline.is_none() {
            self.deadline = Some(now + SLIDER_THROTTLE_INTERVAL);
        }
    }

    fn clear_deadline_if_empty(&mut self) {
        if !self.has_pending() {
            self.deadline = None;
        }
    }

    fn queue_sink_volume(&mut self, volume: f32, now: Instant) {
        self.sink_volume = Some(volume);
        self.arm_if_needed(now);
    }

    fn clear_sink_volume(&mut self) {
        self.sink_volume = None;
        self.clear_deadline_if_empty();
    }

    fn queue_source_volume(&mut self, volume: f32, now: Instant) {
        self.source_volume = Some(volume);
        self.arm_if_needed(now);
    }

    fn clear_source_volume(&mut self) {
        self.source_volume = None;
        self.clear_deadline_if_empty();
    }

    fn queue_display_brightness(&mut self, write: PendingBrightnessWrite, now: Instant) {
        self.display_brightness = Some(write);
        self.arm_if_needed(now);
    }

    fn clear_display_brightness(&mut self) {
        self.display_brightness = None;
        self.clear_deadline_if_empty();
    }

    fn queue_kbd_brightness(&mut self, write: PendingBrightnessWrite, now: Instant) {
        self.kbd_brightness = Some(write);
        self.arm_if_needed(now);
    }

    fn clear_kbd_brightness(&mut self) {
        self.kbd_brightness = None;
        self.clear_deadline_if_empty();
    }

    fn take_due(&mut self) -> PendingSliderFlush {
        self.deadline = None;
        PendingSliderFlush {
            sink_volume: self.sink_volume.take(),
            source_volume: self.source_volume.take(),
            display_brightness: self.display_brightness.take(),
            kbd_brightness: self.kbd_brightness.take(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum BrightnessKind {
    Display,
    Keyboard,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    if let Err(err) = run().await {
        log::error!("labbar exited with error: {err}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let theme = Theme::load();
    let now = Local::now();
    let mut app = AppState::new(theme, now);
    app.settings = Settings::load();
    app.battery = sysfs::read_battery();
    app.display_brightness = sysfs::read_display_brightness();
    app.kbd_brightness = sysfs::read_kbd_brightness();

    let conn = Connection::connect_to_env()?;
    let (globals, mut event_queue) = registry_queue_init::<WaylandState>(&conn)?;
    let qh = event_queue.handle();

    let mut wayland = WaylandState::new(&globals, &qh, app)?;
    event_queue.roundtrip(&mut wayland)?;
    wayland.mark_started();

    // SAFETY: `WaylandFd` owns a cloned `wayland_client::Connection` keeping the socket fd open
    // and stable for the entire lifetime of `async_fd`.
    let async_fd =
        unsafe { AsyncFd::register_with_interest(WaylandFd(conn.clone()), Interest::READABLE)? };
    let (backend_tx, mut backend_rx) = mpsc::unbounded_channel::<BackendEvent>();
    let mut sigusr1 = signal(SignalKind::user_defined1())?;

    let backends = Backends::init(backend_tx.clone()).await;

    // Initial async reads without blocking the first bar paint on external CLIs.
    spawn_audio_refresh(&backends.audio);
    spawn_dnd_query(backend_tx.clone());

    let mut clock_deadline = Instant::now() + duration_until_next_minute(&Local::now());
    let mut confirm_deadline: Option<Instant> = None;
    let mut slider_throttle = SliderThrottle::default();

    loop {
        event_queue.dispatch_pending(&mut wayland)?;
        wayland.finish_orphaned_drag();
        process_ui_actions(
            &mut wayland,
            &qh,
            &conn,
            &backends,
            &backend_tx,
            &mut confirm_deadline,
            &mut slider_throttle,
        );
        wayland.render_if_dirty(&qh);

        if let Err(err) = conn.flush() {
            if !is_would_block(&err) {
                return Err(err.into());
            }
        }

        if !wayland.pending_actions.is_empty() {
            continue;
        }

        let Some(read_guard) = event_queue.prepare_read() else {
            continue;
        };

        tokio::select! {
            readable = async_fd.readable() => {
                let mut ready = readable?;
                match read_guard.read() {
                    Ok(_) => {}
                    Err(ref err) if is_would_block(err) => {
                        ready.clear_ready();
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            Some(event) = backend_rx.recv() => {
                drop(read_guard);
                handle_backend_event(&mut wayland, &conn, event);
            }
            _ = tokio::time::sleep_until(clock_deadline) => {
                drop(read_guard);
                let now = Local::now();
                wayland.app.update_clock(now);
                clock_deadline = Instant::now() + duration_until_next_minute(&now);
                handle_backend_event(
                    &mut wayland,
                    &conn,
                    BackendEvent::BatteryUpdated(sysfs::read_battery()),
                );
            }
            _ = wait_optional_deadline(confirm_deadline) => {
                drop(read_guard);
                confirm_deadline = None;
                if wayland.app.armed_confirm.take().is_some() {
                    wayland.app.mark_popup_dirty_if_open(PopupKind::ControlCenter);
                }
            }
            _ = wait_optional_deadline(slider_throttle.deadline) => {
                drop(read_guard);
                flush_slider_writes(&mut slider_throttle, &backends, &backend_tx);
            }
            Some(()) = sigusr1.recv() => {
                drop(read_guard);
                wayland.pending_actions.push(UiAction::RefreshExternalState);
            }
        }

        // With input always waiting, `select!` returns without ever suspending. Yield so timers and
        // spawned backend tasks run during a drag too.
        tokio::task::yield_now().await;
    }
}

/// Whether a confirming click came long enough after the click that armed the action.
fn is_deliberate_confirm(confirm_deadline: Option<Instant>, now: Instant) -> bool {
    confirm_deadline.is_some_and(|deadline| now + CONFIRM_WINDOW >= deadline + CONFIRM_MIN_DELAY)
}

fn clamp_unit(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

fn step_brightness_raw(state: &BrightnessState, delta: f32) -> u32 {
    if state.max == 0 {
        return 0;
    }
    if !delta.is_finite() || delta == 0.0 {
        return state.current.min(state.max);
    }
    let target_percent = (state.percent() + delta).clamp(0.0, 1.0);
    state.raw_from_percent(target_percent).min(state.max)
}

fn spawn_dnd_query(backend_tx: mpsc::UnboundedSender<BackendEvent>) {
    tokio::spawn(async move {
        let dnd = scripts::query_dnd_state().await;
        let _ = backend_tx.send(BackendEvent::DndUpdated(dnd));
    });
}

fn spawn_notifications_query(backend_tx: mpsc::UnboundedSender<BackendEvent>) {
    tokio::spawn(async move {
        let items = notifications::recent()
            .await
            .inspect_err(|err| log::warn!("failed to read recent notifications: {err}"))
            .ok();
        let _ = backend_tx.send(BackendEvent::NotificationsUpdated(items));
    });
}

fn spawn_audio_refresh(audio: &Arc<dyn AudioBackend>) {
    let audio = Arc::clone(audio);
    tokio::spawn(async move {
        if let Err(err) = audio.refresh().await {
            log::warn!("failed to refresh audio state: {err}");
        }
    });
}

fn spawn_set_sink_volume(audio: &Arc<dyn AudioBackend>, volume: f32) {
    let audio = Arc::clone(audio);
    tokio::spawn(async move {
        if let Err(err) = audio.set_sink_volume(volume).await {
            log::warn!("failed to set sink volume to {volume:.2}: {err}");
        }
    });
}

fn spawn_set_source_volume(audio: &Arc<dyn AudioBackend>, volume: f32) {
    let audio = Arc::clone(audio);
    tokio::spawn(async move {
        if let Err(err) = audio.set_source_volume(volume).await {
            log::warn!("failed to set source volume to {volume:.2}: {err}");
        }
    });
}

fn spawn_set_brightness(
    power: Arc<dyn PowerBackend>,
    tx: mpsc::UnboundedSender<BackendEvent>,
    write: PendingBrightnessWrite,
    kind: BrightnessKind,
    reread_on_success: bool,
) {
    tokio::spawn(async move {
        let res = power
            .set_brightness(&write.subsystem, &write.device, write.value)
            .await;
        let should_reread = match &res {
            Ok(()) => reread_on_success,
            Err(err) => {
                log::warn!(
                    "failed to set {}/{} brightness to {}: {err}",
                    write.subsystem,
                    write.device,
                    write.value
                );
                true
            }
        };
        if should_reread {
            let event = match kind {
                BrightnessKind::Display => {
                    BackendEvent::DisplayBrightnessUpdated(sysfs::read_display_brightness())
                }
                BrightnessKind::Keyboard => {
                    BackendEvent::KbdBrightnessUpdated(sysfs::read_kbd_brightness())
                }
            };
            let _ = tx.send(event);
        }
    });
}

fn flush_slider_writes(
    throttle: &mut SliderThrottle,
    backends: &Backends,
    backend_tx: &mpsc::UnboundedSender<BackendEvent>,
) {
    let pending = throttle.take_due();
    if let Some(volume) = pending.sink_volume {
        spawn_set_sink_volume(&backends.audio, volume);
    }
    if let Some(volume) = pending.source_volume {
        spawn_set_source_volume(&backends.audio, volume);
    }
    if let Some(write) = pending.display_brightness {
        spawn_set_brightness(
            Arc::clone(&backends.power),
            backend_tx.clone(),
            write,
            BrightnessKind::Display,
            false,
        );
    }
    if let Some(write) = pending.kbd_brightness {
        spawn_set_brightness(
            Arc::clone(&backends.power),
            backend_tx.clone(),
            write,
            BrightnessKind::Keyboard,
            false,
        );
    }
}

async fn wait_optional_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(instant) => tokio::time::sleep_until(instant).await,
        None => std::future::pending::<()>().await,
    }
}

fn is_would_block(err: &WaylandError) -> bool {
    matches!(err, WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
}

fn process_ui_actions(
    wayland: &mut WaylandState,
    qh: &QueueHandle<WaylandState>,
    conn: &Connection,
    backends: &Backends,
    backend_tx: &mpsc::UnboundedSender<BackendEvent>,
    confirm_deadline: &mut Option<Instant>,
    slider_throttle: &mut SliderThrottle,
) {
    let actions: Vec<UiAction> = std::mem::take(&mut wayland.pending_actions);
    for action in actions {
        match action {
            UiAction::TogglePopup {
                kind,
                anchor_rect,
                serial,
            } => {
                wayland.toggle_popup(kind, anchor_rect, serial, qh);
            }
            UiAction::ClosePopup => {
                flush_slider_writes(slider_throttle, backends, backend_tx);
                wayland.close_popup();
                *confirm_deadline = None;
            }
            UiAction::SpawnLauncher => {
                wayland.close_popup();
                *confirm_deadline = None;
                let _ = conn.flush();
                scripts::spawn_detached(&wayland.app.theme.scripts.launcher, &[]);
            }
            UiAction::SpawnNotifications => {
                wayland.close_popup();
                *confirm_deadline = None;
                let _ = conn.flush();
                scripts::spawn_detached(&wayland.app.theme.scripts.notifications, &[]);
            }
            UiAction::SpawnScript {
                path,
                args,
                dismiss_popup,
            } => {
                if dismiss_popup {
                    wayland.close_popup();
                    *confirm_deadline = None;
                    let _ = conn.flush();
                }
                scripts::spawn_detached(&path, &args);
            }
            UiAction::ToggleDnd => {
                let tx = backend_tx.clone();
                tokio::spawn(async move {
                    let dnd = scripts::toggle_dnd().await;
                    let _ = tx.send(BackendEvent::DndUpdated(dnd));
                });
            }
            UiAction::RefreshNotifications => {
                spawn_notifications_query(backend_tx.clone());
            }
            UiAction::ActivateWorkspace(id) => {
                wayland.activate_workspace(id);
            }
            UiAction::ToggleToplevel(id) => {
                if let Some(seat) = wayland.primary_seat() {
                    wayland.toggle_toplevel(id, seat);
                } else {
                    log::debug!("cannot toggle toplevel {id}: no wl_seat bound yet");
                }
            }
            UiAction::CloseToplevel(id) => {
                wayland.close_toplevel(id);
            }
            UiAction::SetTaskbarView(view) => {
                if wayland.app.settings.taskbar_view != view {
                    wayland.app.settings.taskbar_view = view;
                    wayland.app.settings.save();
                    wayland.app.bar_dirty = true;
                    wayland
                        .app
                        .mark_popup_dirty_if_open(PopupKind::ControlCenter);
                }
            }
            UiAction::RefreshExternalState => {
                spawn_audio_refresh(&backends.audio);
                spawn_dnd_query(backend_tx.clone());
                handle_backend_event(
                    wayland,
                    conn,
                    BackendEvent::BatteryUpdated(sysfs::read_battery()),
                );
                handle_backend_event(
                    wayland,
                    conn,
                    BackendEvent::DisplayBrightnessUpdated(sysfs::read_display_brightness()),
                );
                handle_backend_event(
                    wayland,
                    conn,
                    BackendEvent::KbdBrightnessUpdated(sysfs::read_kbd_brightness()),
                );
            }
            UiAction::WifiSetPowered(powered) => {
                let wifi = Arc::clone(&backends.wifi);
                tokio::spawn(async move {
                    if let Err(err) = wifi.set_powered(powered).await {
                        log::warn!("failed to set Wi-Fi powered={powered}: {err}");
                    }
                });
            }
            UiAction::WifiScan => {
                let wifi = Arc::clone(&backends.wifi);
                tokio::spawn(async move {
                    if let Err(err) = wifi.scan().await {
                        log::warn!("failed to scan Wi-Fi networks: {err}");
                    }
                });
            }
            UiAction::WifiConnect {
                id,
                ssid,
                requires_password,
            } => {
                if requires_password {
                    flush_slider_writes(slider_throttle, backends, backend_tx);
                    wayland.close_popup();
                    *confirm_deadline = None;
                    let _ = conn.flush();
                }
                let wifi = Arc::clone(&backends.wifi);
                tokio::spawn(async move {
                    if let Err(err) = wifi.connect(&id).await {
                        log::warn!("failed to connect to Wi-Fi `{ssid}`: {err}");
                    }
                });
            }
            UiAction::WifiDisconnect => {
                let wifi = Arc::clone(&backends.wifi);
                tokio::spawn(async move {
                    if let Err(err) = wifi.disconnect().await {
                        log::warn!("failed to disconnect Wi-Fi: {err}");
                    }
                });
            }
            UiAction::BtSetPowered(powered) => {
                let bt = Arc::clone(&backends.bluetooth);
                tokio::spawn(async move {
                    if let Err(err) = bt.set_powered(powered).await {
                        log::warn!("failed to set Bluetooth powered={powered}: {err}");
                    }
                });
            }
            UiAction::BtSetDiscovery(enabled) => {
                let bt = Arc::clone(&backends.bluetooth);
                tokio::spawn(async move {
                    if let Err(err) = bt.set_discovery(enabled).await {
                        log::warn!("failed to set Bluetooth discovery={enabled}: {err}");
                    }
                });
            }
            UiAction::BtConnect(path) => {
                let bt = Arc::clone(&backends.bluetooth);
                tokio::spawn(async move {
                    if let Err(err) = bt.connect(&path).await {
                        log::warn!("failed to connect Bluetooth device {path}: {err}");
                    }
                });
            }
            UiAction::BtDisconnect(path) => {
                let bt = Arc::clone(&backends.bluetooth);
                tokio::spawn(async move {
                    if let Err(err) = bt.disconnect(&path).await {
                        log::warn!("failed to disconnect Bluetooth device {path}: {err}");
                    }
                });
            }
            UiAction::BtPairAndConnect(path) => {
                let bt = Arc::clone(&backends.bluetooth);
                tokio::spawn(async move {
                    if let Err(err) = bt.pair_and_connect(&path).await {
                        log::warn!("failed to pair/connect Bluetooth device {path}: {err}");
                    }
                });
            }
            UiAction::AudioRefresh => {
                spawn_audio_refresh(&backends.audio);
            }
            UiAction::AudioSetSinkVolume {
                volume,
                final_write,
            } => {
                let clamped = clamp_unit(volume);
                if (wayland.app.audio.sink_volume - clamped).abs() > f32::EPSILON {
                    wayland.app.audio.sink_volume = clamped;
                    wayland.app.bar_dirty = true;
                    wayland.app.mark_popup_dirty_if_open(PopupKind::Audio);
                }
                if final_write {
                    slider_throttle.clear_sink_volume();
                    spawn_set_sink_volume(&backends.audio, clamped);
                } else {
                    slider_throttle.queue_sink_volume(clamped, Instant::now());
                }
            }
            UiAction::AudioAdjustSinkVolume(delta) => {
                slider_throttle.clear_sink_volume();
                let audio = Arc::clone(&backends.audio);
                let osd_script = wayland.app.theme.scripts.osd.clone();
                tokio::spawn(async move {
                    match audio.adjust_sink_volume(delta).await {
                        Ok(()) => {
                            scripts::spawn_detached(&osd_script, &["volume".to_owned()]);
                        }
                        Err(err) => {
                            log::warn!("failed to adjust sink volume by {delta}: {err}");
                        }
                    }
                });
            }
            UiAction::AudioToggleSinkMute => {
                let audio = Arc::clone(&backends.audio);
                tokio::spawn(async move {
                    if let Err(err) = audio.toggle_sink_mute().await {
                        log::warn!("failed to toggle sink mute: {err}");
                    }
                });
            }
            UiAction::AudioSetDefaultSink(node_id) => {
                let audio = Arc::clone(&backends.audio);
                tokio::spawn(async move {
                    if let Err(err) = audio.set_default_sink(node_id).await {
                        log::warn!("failed to set default sink {node_id}: {err}");
                    }
                });
            }
            UiAction::AudioSetSourceVolume {
                volume,
                final_write,
            } => {
                let clamped = clamp_unit(volume);
                if (wayland.app.audio.source_volume - clamped).abs() > f32::EPSILON {
                    wayland.app.audio.source_volume = clamped;
                    wayland.app.mark_popup_dirty_if_open(PopupKind::Audio);
                }
                if final_write {
                    slider_throttle.clear_source_volume();
                    spawn_set_source_volume(&backends.audio, clamped);
                } else {
                    slider_throttle.queue_source_volume(clamped, Instant::now());
                }
            }
            UiAction::AudioToggleSourceMute => {
                let audio = Arc::clone(&backends.audio);
                tokio::spawn(async move {
                    if let Err(err) = audio.toggle_source_mute().await {
                        log::warn!("failed to toggle source mute: {err}");
                    }
                });
            }
            UiAction::AudioSetDefaultSource(node_id) => {
                let audio = Arc::clone(&backends.audio);
                tokio::spawn(async move {
                    if let Err(err) = audio.set_default_source(node_id).await {
                        log::warn!("failed to set default source {node_id}: {err}");
                    }
                });
            }
            UiAction::SetDisplayBrightness {
                percent,
                final_write,
            } => {
                let clamped = clamp_unit(percent);
                if let Some(bri) = wayland.app.display_brightness.as_mut() {
                    let raw = bri.raw_from_percent(clamped).min(bri.max);
                    let write = PendingBrightnessWrite {
                        subsystem: bri.subsystem.clone(),
                        device: bri.device.clone(),
                        value: raw,
                    };
                    if bri.current != raw {
                        bri.current = raw;
                        wayland
                            .app
                            .mark_popup_dirty_if_open(PopupKind::ControlCenter);
                    }
                    if final_write {
                        slider_throttle.clear_display_brightness();
                        spawn_set_brightness(
                            Arc::clone(&backends.power),
                            backend_tx.clone(),
                            write,
                            BrightnessKind::Display,
                            true,
                        );
                    } else {
                        slider_throttle.queue_display_brightness(write, Instant::now());
                    }
                }
            }
            UiAction::AdjustDisplayBrightness(delta) => {
                if let Some(bri) = wayland.app.display_brightness.as_mut() {
                    let target = step_brightness_raw(bri, delta);
                    let subsystem = bri.subsystem.clone();
                    let device = bri.device.clone();
                    if bri.current != target {
                        bri.current = target;
                        wayland
                            .app
                            .mark_popup_dirty_if_open(PopupKind::ControlCenter);
                    }
                    slider_throttle.clear_display_brightness();
                    let power = Arc::clone(&backends.power);
                    let tx = backend_tx.clone();
                    let osd_script = wayland.app.theme.scripts.osd.clone();
                    tokio::spawn(async move {
                        let res = power.set_brightness(&subsystem, &device, target).await;
                        if let Err(ref err) = res {
                            log::warn!("failed to set display brightness to {target}: {err}");
                        }
                        let _ = tx.send(BackendEvent::DisplayBrightnessUpdated(
                            sysfs::read_display_brightness(),
                        ));
                        if res.is_ok() {
                            scripts::spawn_detached(&osd_script, &["brightness".to_owned()]);
                        }
                    });
                }
            }
            UiAction::SetKbdBrightness {
                percent,
                final_write,
            } => {
                let clamped = clamp_unit(percent);
                if let Some(kbd) = wayland.app.kbd_brightness.as_mut() {
                    let raw = kbd.raw_from_percent(clamped).min(kbd.max);
                    let write = PendingBrightnessWrite {
                        subsystem: kbd.subsystem.clone(),
                        device: kbd.device.clone(),
                        value: raw,
                    };
                    if kbd.current != raw {
                        kbd.current = raw;
                        wayland
                            .app
                            .mark_popup_dirty_if_open(PopupKind::ControlCenter);
                    }
                    if final_write {
                        slider_throttle.clear_kbd_brightness();
                        spawn_set_brightness(
                            Arc::clone(&backends.power),
                            backend_tx.clone(),
                            write,
                            BrightnessKind::Keyboard,
                            true,
                        );
                    } else {
                        slider_throttle.queue_kbd_brightness(write, Instant::now());
                    }
                }
            }
            UiAction::ArmConfirm(target) => {
                wayland.app.armed_confirm = Some(target);
                *confirm_deadline = Some(Instant::now() + CONFIRM_WINDOW);
                wayland
                    .app
                    .mark_popup_dirty_if_open(PopupKind::ControlCenter);
            }
            UiAction::DisarmConfirm => {
                *confirm_deadline = None;
                if wayland.app.armed_confirm.take().is_some() {
                    wayland
                        .app
                        .mark_popup_dirty_if_open(PopupKind::ControlCenter);
                }
            }
            UiAction::PowerSuspend => {
                wayland.close_popup();
                *confirm_deadline = None;
                let _ = conn.flush();
                let power = Arc::clone(&backends.power);
                tokio::spawn(async move {
                    if let Err(err) = power.suspend().await {
                        log::warn!("failed to suspend system: {err}");
                    }
                });
            }
            UiAction::PowerReboot | UiAction::PowerOff
                if !is_deliberate_confirm(*confirm_deadline, Instant::now()) =>
            {
                log::debug!("ignoring {action:?}: confirmed too soon after arming");
            }
            UiAction::PowerReboot => {
                wayland.close_popup();
                *confirm_deadline = None;
                let _ = conn.flush();
                let power = Arc::clone(&backends.power);
                tokio::spawn(async move {
                    if let Err(err) = power.reboot().await {
                        log::warn!("failed to reboot system: {err}");
                    }
                });
            }
            UiAction::PowerOff => {
                wayland.close_popup();
                *confirm_deadline = None;
                let _ = conn.flush();
                let power = Arc::clone(&backends.power);
                tokio::spawn(async move {
                    if let Err(err) = power.power_off().await {
                        log::warn!("failed to power off system: {err}");
                    }
                });
            }
        }
    }
}

fn handle_backend_event(wayland: &mut WaylandState, conn: &Connection, event: BackendEvent) {
    match event {
        BackendEvent::WifiUpdated(wifi) => {
            if wayland.app.wifi != wifi {
                wayland.app.wifi = wifi;
                wayland.app.bar_dirty = true;
                wayland.app.mark_popup_dirty_if_open(PopupKind::Wifi);
            }
        }
        BackendEvent::WifiError(msg) => {
            wayland.app.wifi.last_error = Some(msg);
            wayland.app.mark_popup_dirty_if_open(PopupKind::Wifi);
        }
        BackendEvent::BluetoothUpdated(bt) => {
            if wayland.app.bluetooth != bt {
                wayland.app.bluetooth = bt;
                wayland.app.bar_dirty = true;
                wayland.app.mark_popup_dirty_if_open(PopupKind::Bluetooth);
            }
        }
        BackendEvent::BluetoothError(msg) => {
            wayland.app.bluetooth.last_error = Some(msg);
            wayland.app.mark_popup_dirty_if_open(PopupKind::Bluetooth);
        }
        BackendEvent::AudioUpdated(audio) => {
            if wayland.app.audio != audio {
                wayland.app.audio = audio;
                wayland.app.bar_dirty = true;
                wayland.app.mark_popup_dirty_if_open(PopupKind::Audio);
            }
        }
        BackendEvent::BatteryUpdated(battery) => {
            if wayland.app.battery != battery {
                wayland.app.battery = battery;
                wayland.app.bar_dirty = true;
                wayland
                    .app
                    .mark_popup_dirty_if_open(PopupKind::ControlCenter);
            }
        }
        BackendEvent::DisplayBrightnessUpdated(bri) => {
            if wayland.app.display_brightness != bri {
                wayland.app.display_brightness = bri;
                wayland
                    .app
                    .mark_popup_dirty_if_open(PopupKind::ControlCenter);
            }
        }
        BackendEvent::KbdBrightnessUpdated(kbd) => {
            if wayland.app.kbd_brightness != kbd {
                wayland.app.kbd_brightness = kbd;
                wayland
                    .app
                    .mark_popup_dirty_if_open(PopupKind::ControlCenter);
            }
        }
        BackendEvent::DndUpdated(dnd) => {
            if wayland.app.dnd_active != dnd {
                wayland.app.dnd_active = dnd;
                wayland.app.bar_dirty = true;
                wayland
                    .app
                    .mark_popup_dirty_if_open(PopupKind::ControlCenter);
            }
        }
        BackendEvent::NotificationsUpdated(items) => {
            if wayland.app.notifications != items {
                wayland.app.notifications = items;
                wayland.app.mark_popup_dirty_if_open(PopupKind::Calendar);
            }
        }
        BackendEvent::RequestFuzzelPassword { ssid, reply } => {
            // Dismiss active xdg_popup and flush before spawning fuzzel so grabs never collide.
            wayland.close_popup();
            let _ = conn.flush();
            tokio::spawn(async move {
                let prompt = format!("Password ({ssid}): ");
                let output = Command::new("fuzzel")
                    .args(["--dmenu", "--password", "--prompt", &prompt])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .output()
                    .await;
                let password = match output {
                    Ok(out) if out.status.success() => {
                        let text = String::from_utf8_lossy(&out.stdout)
                            .trim_end_matches(['\r', '\n'])
                            .to_owned();
                        if text.is_empty() { None } else { Some(text) }
                    }
                    _ => None,
                };
                let _ = reply.send(password);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backlight(current: u32, max: u32) -> BrightnessState {
        BrightnessState {
            subsystem: "backlight".into(),
            device: "apple-panel-bl".into(),
            current,
            max,
        }
    }

    #[test]
    fn step_brightness_raw_steps_and_clamps_bounds() {
        assert_eq!(step_brightness_raw(&backlight(50, 100), 0.05), 55);
        assert_eq!(step_brightness_raw(&backlight(50, 100), -0.05), 45);
        assert_eq!(step_brightness_raw(&backlight(98, 100), 0.05), 100);
        assert_eq!(step_brightness_raw(&backlight(100, 100), 0.05), 100);
        assert_eq!(step_brightness_raw(&backlight(2, 100), -0.05), 0);
        assert_eq!(step_brightness_raw(&backlight(0, 100), -0.05), 0);
        assert_eq!(step_brightness_raw(&backlight(256, 512), 0.05), 282);
        assert_eq!(step_brightness_raw(&backlight(256, 512), -0.05), 230);
        assert_eq!(step_brightness_raw(&backlight(0, 0), 0.05), 0);
        assert_eq!(step_brightness_raw(&backlight(50, 100), 0.0), 50);
        assert_eq!(step_brightness_raw(&backlight(50, 100), f32::NAN), 50);
        assert_eq!(step_brightness_raw(&backlight(120, 100), 0.0), 100);
    }

    #[test]
    fn slider_throttle_coalesces_and_preserves_deadline() {
        let mut throttle = SliderThrottle::default();
        assert_eq!(throttle.deadline, None);

        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(15);
        throttle.queue_sink_volume(0.3, t0);
        assert_eq!(throttle.deadline, Some(t0 + SLIDER_THROTTLE_INTERVAL));

        // Continuous drag events overwrite the value without starving the initial 50 ms deadline.
        throttle.queue_sink_volume(0.7, t1);
        assert_eq!(throttle.deadline, Some(t0 + SLIDER_THROTTLE_INTERVAL));

        throttle.queue_display_brightness(
            PendingBrightnessWrite {
                subsystem: "backlight".into(),
                device: "apple-panel-bl".into(),
                value: 300,
            },
            t1,
        );
        throttle.clear_sink_volume();
        assert!(throttle.deadline.is_some());

        let flushed = throttle.take_due();
        assert_eq!(throttle.deadline, None);
        assert_eq!(flushed.sink_volume, None);
        assert_eq!(
            flushed.display_brightness,
            Some(PendingBrightnessWrite {
                subsystem: "backlight".into(),
                device: "apple-panel-bl".into(),
                value: 300,
            })
        );
        assert_eq!(flushed.source_volume, None);
        assert_eq!(flushed.kbd_brightness, None);
    }

    #[test]
    fn slider_throttle_clears_deadline_when_last_slot_cleared() {
        let mut throttle = SliderThrottle::default();
        let t0 = Instant::now();
        throttle.queue_source_volume(0.4, t0);
        assert!(throttle.deadline.is_some());

        throttle.clear_source_volume();
        assert_eq!(throttle.deadline, None);
    }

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
}
