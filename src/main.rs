mod backends;
mod clipboard;
mod clock;
mod controller;
mod render;
mod scripts;
mod settings;
mod slider_throttle;
mod state;
mod theme;
mod ui;
mod wayland;

use std::os::fd::{AsFd, AsRawFd, RawFd};

use chrono::Local;
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio::time::Instant;
use wayland_client::{Connection, backend::WaylandError, globals::registry_queue_init};

use crate::backends::{BackendEvent, Failure, FailureArea, sysfs};
use crate::clock::MinuteTimer;
use crate::controller::Controller;
use crate::settings::Settings;
use crate::state::AppState;
use crate::theme::Theme;
use crate::wayland::WaylandState;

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
    // First of all, because until then the signal would end the process.
    let mut sigusr1 = signal(SignalKind::user_defined1())?;
    let (events, mut events_rx) = mpsc::unbounded_channel::<BackendEvent>();

    let (theme, problems) = Theme::load();
    if !problems.is_empty() {
        let reason = problems.join("\n");
        log::warn!("ignored parts of theme.toml:\n{reason}");
        events.send(BackendEvent::Failed(Failure {
            area: FailureArea::System,
            summary: "Some of labbar's theme.toml was ignored".into(),
            reason,
        }))?;
    }
    let mut app = AppState::new(theme, Local::now());
    app.settings = Settings::load();
    app.battery = sysfs::read_battery();
    app.display_brightness = sysfs::read_display_brightness();
    app.kbd_brightness = sysfs::read_kbd_brightness();

    let conn = Connection::connect_to_env()?;
    let (globals, mut event_queue) = registry_queue_init::<WaylandState>(&conn)?;
    let qh = event_queue.handle();

    let mut wayland = WaylandState::new(&globals, &qh, app, events.clone())?;
    event_queue.roundtrip(&mut wayland)?;
    wayland.mark_started();

    // SAFETY: `WaylandFd` owns a cloned `wayland_client::Connection` keeping the socket fd open
    // and stable for the entire lifetime of `async_fd`.
    let async_fd =
        unsafe { AsyncFd::register_with_interest(WaylandFd(conn.clone()), Interest::READABLE)? };
    let minutes = MinuteTimer::new()?;
    let mut controller = Controller::new(wayland, conn.clone(), qh.clone(), events);

    loop {
        event_queue.dispatch_pending(&mut controller.wayland)?;
        controller.wayland.finish_orphaned_drag();
        controller.run_actions();
        controller.wayland.render_if_dirty(&qh);

        if let Err(err) = conn.flush()
            && !is_would_block(&err)
        {
            return Err(err.into());
        }

        if !controller.wayland.pending_actions.is_empty() {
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
            Some(event) = events_rx.recv() => {
                drop(read_guard);
                controller.handle_event(event);
            }
            result = minutes.tick() => {
                drop(read_guard);
                result?;
                controller.on_minute();
            }
            () = sleep_until(controller.deadline()) => {
                drop(read_guard);
                controller.on_deadline();
            }
            Some(()) = sigusr1.recv() => {
                drop(read_guard);
                controller.refresh();
            }
        }

        // With input always waiting, `select!` returns without ever suspending. Yield so timers and
        // spawned backend tasks run during a drag too.
        tokio::task::yield_now().await;
    }
}

/// Sleeps until `deadline`, or forever if there is none.
async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

fn is_would_block(err: &WaylandError) -> bool {
    matches!(err, WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
}
