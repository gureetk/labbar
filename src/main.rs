use std::os::fd::{AsFd, AsRawFd, RawFd};
use std::process::Stdio;
use std::time::Duration;

use chrono::Local;
use labbar::backends::BackendEvent;
use labbar::scripts;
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

/// Keeps a cloned Wayland `Connection` alive for `tokio::io::unix::AsyncFd`.
struct WaylandFd(Connection);

impl AsRawFd for WaylandFd {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_fd().as_raw_fd()
    }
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
    let app = AppState::new(theme, now);

    let conn = Connection::connect_to_env()?;
    let (globals, mut event_queue) = registry_queue_init::<WaylandState>(&conn)?;
    let qh = event_queue.handle();

    let mut wayland = WaylandState::new(&globals, &qh, app)?;
    event_queue.roundtrip(&mut wayland)?;

    // SAFETY: `WaylandFd` owns a cloned `wayland_client::Connection` keeping the socket fd open
    // and stable for the entire lifetime of `async_fd`.
    let async_fd =
        unsafe { AsyncFd::register_with_interest(WaylandFd(conn.clone()), Interest::READABLE)? };
    let (backend_tx, mut backend_rx) = mpsc::unbounded_channel::<BackendEvent>();
    let mut sigusr1 = signal(SignalKind::user_defined1())?;

    // Query initial `makoctl` Do Not Disturb state without blocking first bar paint.
    spawn_dnd_query(backend_tx.clone());

    let mut clock_deadline = Instant::now() + duration_until_next_minute(&Local::now());
    let mut confirm_deadline: Option<Instant> = None;

    loop {
        event_queue.dispatch_pending(&mut wayland)?;
        process_ui_actions(&mut wayland, &qh, &conn, &backend_tx, &mut confirm_deadline);
        wayland.render_if_dirty();

        if let Err(err) = conn.flush() {
            if !is_would_block(&err) {
                return Err(err.into());
            }
        }

        if wayland.should_exit {
            break;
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
                // M2 (PR-2.6): refresh sysfs battery state here on the existing minute tick.
            }
            _ = wait_optional_deadline(confirm_deadline) => {
                drop(read_guard);
                confirm_deadline = None;
                if wayland.app.armed_confirm.take().is_some() {
                    wayland.app.mark_popup_dirty_if_open(PopupKind::ControlCenter);
                }
            }
            Some(()) = sigusr1.recv() => {
                drop(read_guard);
                wayland.pending_actions.push(UiAction::RefreshExternalState);
            }
        }
    }

    Ok(())
}

fn spawn_dnd_query(backend_tx: mpsc::UnboundedSender<BackendEvent>) {
    tokio::spawn(async move {
        let dnd = scripts::query_dnd_state().await;
        let _ = backend_tx.send(BackendEvent::DndUpdated(dnd));
    });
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
    backend_tx: &mpsc::UnboundedSender<BackendEvent>,
    confirm_deadline: &mut Option<Instant>,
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
                wayland.close_popup();
                *confirm_deadline = None;
            }
            UiAction::SpawnLauncher => {
                wayland.close_popup();
                let _ = conn.flush();
                scripts::spawn_detached(&wayland.app.theme.scripts.launcher, &[]);
            }
            UiAction::SpawnNotifications => {
                wayland.close_popup();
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
            UiAction::RefreshExternalState => {
                spawn_dnd_query(backend_tx.clone());
            }
            UiAction::ArmConfirm(target) => {
                wayland.app.armed_confirm = Some(target);
                *confirm_deadline = Some(Instant::now() + Duration::from_secs(3));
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
            other => {
                log::debug!("unwired milestone action (M2/M3): {other:?}");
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
                wayland.app.bar_dirty = true;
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
