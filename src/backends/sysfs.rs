use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use rustix::io::Errno;
use rustix::net::netlink::{self, SocketAddrNetlink};
use rustix::net::{AddressFamily, RecvFlags, SocketFlags, SocketType, bind, recv, socket_with};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::sync::mpsc;

use super::{BackendEvent, BatteryState, BatteryStatus, BrightnessKind, BrightnessState};

const SYS_CLASS_DIR: &str = "/sys/class";
const UEVENT_GROUP_KERNEL: u32 = 1;
const UEVENT_BUF_LEN: usize = 8192;
const MIN_WATTS_FOR_ETA: f64 = 0.1;

/// Reads the first system battery under `/sys/class/power_supply`.
pub fn read_battery() -> Option<BatteryState> {
    read_battery_from(Path::new(SYS_CLASS_DIR))
}

/// Reads the first display backlight device under `/sys/class/backlight`.
pub fn read_display_brightness() -> Option<BrightnessState> {
    read_display_brightness_from(Path::new(SYS_CLASS_DIR))
}

/// Reads the first keyboard backlight device under `/sys/class/leds/*kbd_backlight*`.
pub fn read_kbd_brightness() -> Option<BrightnessState> {
    read_kbd_brightness_from(Path::new(SYS_CLASS_DIR))
}

/// Scans `sys_class/power_supply/*` for the first system battery (skipping HID `scope=Device`
/// entries) and computes percentage, wattage, and ETA for both x86 (`energy_now`/`power_now`)
/// and Apple Silicon `macsmc-battery` (`charge_now`/`current_now`/`voltage_now`) layouts.
fn read_battery_from(sys_class: &Path) -> Option<BatteryState> {
    let entries = sorted_entries(&sys_class.join("power_supply"));
    for entry in entries {
        if read_trimmed(&entry.join("type")).as_deref() != Some("Battery") {
            continue;
        }
        if read_trimmed(&entry.join("scope")).as_deref() == Some("Device") {
            continue;
        }
        return Some(parse_battery_dir(&entry));
    }
    None
}

/// Scans `sys_class/backlight/*` for the first entry with readable `brightness` and
/// `max_brightness > 0`.
fn read_display_brightness_from(sys_class: &Path) -> Option<BrightnessState> {
    let entries = sorted_entries(&sys_class.join(BrightnessKind::Display.subsystem()));
    entries
        .into_iter()
        .find_map(|entry| read_brightness_device(&entry, BrightnessKind::Display))
}

/// Scans `sys_class/leds/*` for the first entry whose name contains `"kbd_backlight"` with
/// readable `brightness` and `max_brightness > 0`.
fn read_kbd_brightness_from(sys_class: &Path) -> Option<BrightnessState> {
    let entries = sorted_entries(&sys_class.join(BrightnessKind::Keyboard.subsystem()));
    entries.into_iter().find_map(|entry| {
        let name = entry.file_name()?.to_string_lossy();
        if !name.contains("kbd_backlight") {
            return None;
        }
        read_brightness_device(&entry, BrightnessKind::Keyboard)
    })
}

/// Spawns a 0%-idle-CPU `NETLINK_KOBJECT_UEVENT` listener task that emits
/// [`BackendEvent::BatteryUpdated`] whenever a `power_supply` uevent arrives.
///
/// If creating, binding, or registering the netlink socket fails (for example inside a
/// restricted container), logs a warning and exits the task cleanly.
pub fn spawn_power_uevent_watcher(tx: mpsc::UnboundedSender<BackendEvent>) {
    tokio::spawn(async move {
        let fd = match socket_with(
            AddressFamily::NETLINK,
            SocketType::DGRAM,
            SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
            Some(netlink::KOBJECT_UEVENT),
        ) {
            Ok(fd) => fd,
            Err(err) => {
                log::warn!("failed to open NETLINK_KOBJECT_UEVENT socket: {err}");
                return;
            }
        };

        let addr = SocketAddrNetlink::new(0, UEVENT_GROUP_KERNEL);
        if let Err(err) = bind(&fd, &addr) {
            log::warn!("failed to bind NETLINK_KOBJECT_UEVENT socket: {err}");
            return;
        }

        // SAFETY: `fd` is an `OwnedFd` moved into `AsyncFd`, keeping the descriptor open and
        // valid for the entire lifetime of `async_fd`.
        let async_fd = match unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) } {
            Ok(async_fd) => async_fd,
            Err(err) => {
                log::warn!("failed to register netlink uevent socket with epoll: {err}");
                return;
            }
        };

        // Heap-allocate the receive buffer so the async task state stays compact.
        let mut buf = vec![0u8; UEVENT_BUF_LEN];
        loop {
            let mut ready = tokio::select! {
                _ = tx.closed() => return,
                readable = async_fd.readable() => match readable {
                    Ok(guard) => guard,
                    Err(err) => {
                        log::warn!("netlink uevent socket readiness error: {err}");
                        return;
                    }
                },
            };

            loop {
                match recv(async_fd.get_ref(), &mut buf[..], RecvFlags::empty()) {
                    Ok((_, len)) => {
                        let datagram = &buf[..len.min(buf.len())];
                        if is_power_supply_uevent(datagram)
                            && tx
                                .send(BackendEvent::BatteryUpdated(read_battery()))
                                .is_err()
                        {
                            return;
                        }
                    }
                    Err(Errno::INTR) => {}
                    Err(Errno::NOBUFS) => {
                        // Too many events at once, as when docking. Some were lost, and any of
                        // them could have been about the battery.
                        let _ = tx.send(BackendEvent::BatteryUpdated(read_battery()));
                    }
                    Err(err) if std::io::Error::from(err).kind() == ErrorKind::WouldBlock => {
                        ready.clear_ready();
                        break;
                    }
                    Err(err) => {
                        log::warn!("netlink uevent recv error: {err}");
                        return;
                    }
                }
            }
        }
    });
}

fn parse_battery_dir(entry: &Path) -> BatteryState {
    let status = read_trimmed(&entry.join("status"))
        .map(|s| parse_battery_status(&s))
        .unwrap_or(BatteryStatus::Unknown);

    // Path A: x86 / ACPI style (µWh / µW).
    let energy_now = read_u64(&entry.join("energy_now")).map(|v| v as f64);
    let energy_full = read_u64(&entry.join("energy_full")).map(|v| v as f64);
    let power_now = read_i64(&entry.join("power_now")).map(|v| v.unsigned_abs() as f64);

    // Path B: Apple Silicon `macsmc-battery` style (µAh / signed µA / µV).
    let charge_now = read_u64(&entry.join("charge_now")).map(|v| v as f64);
    let charge_full = read_u64(&entry.join("charge_full")).map(|v| v as f64);
    let current_now = read_i64(&entry.join("current_now")).map(|v| v.unsigned_abs() as f64);
    let voltage_now = read_u64(&entry.join("voltage_now")).map(|v| v as f64);

    let percent = read_u64(&entry.join("capacity"))
        .map(|c| c.min(100) as u8)
        .or_else(|| percent_from_pair(energy_now, energy_full))
        .or_else(|| percent_from_pair(charge_now, charge_full))
        .unwrap_or(0);

    let watts_f64 = power_now
        .map(|p| p / 1e6)
        .or(match (current_now, voltage_now) {
            (Some(i), Some(v)) => Some((i * v) / 1e12),
            _ => None,
        });

    let (energy_now_uwh, energy_full_uwh) = match (energy_now, energy_full) {
        (Some(en), Some(ef)) => (Some(en), Some(ef)),
        _ => match (charge_now, charge_full, voltage_now) {
            (Some(cn), Some(cf), Some(v)) => (Some((cn * v) / 1e6), Some((cf * v) / 1e6)),
            _ => (None, None),
        },
    };

    let time_remaining_mins = match (status, watts_f64, energy_now_uwh, energy_full_uwh) {
        (BatteryStatus::Discharging, Some(w), Some(en), _) if w >= MIN_WATTS_FOR_ETA => {
            Some((((en / 1e6) / w) * 60.0).round() as u32)
        }
        (BatteryStatus::Charging, Some(w), Some(en), Some(ef))
            if w >= MIN_WATTS_FOR_ETA && ef > en =>
        {
            Some(((((ef - en) / 1e6) / w) * 60.0).round() as u32)
        }
        _ => None,
    };

    BatteryState {
        percent,
        status,
        watts: watts_f64.map(|w| w as f32),
        time_remaining_mins,
    }
}

fn percent_from_pair(now: Option<f64>, full: Option<f64>) -> Option<u8> {
    match (now, full) {
        (Some(n), Some(f)) if f > 0.0 => Some(((n / f) * 100.0).round().clamp(0.0, 100.0) as u8),
        _ => None,
    }
}

fn parse_battery_status(raw: &str) -> BatteryStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "charging" => BatteryStatus::Charging,
        "discharging" => BatteryStatus::Discharging,
        "full" => BatteryStatus::Full,
        "not charging" => BatteryStatus::NotCharging,
        _ => BatteryStatus::Unknown,
    }
}

fn read_brightness_device(entry: &Path, kind: BrightnessKind) -> Option<BrightnessState> {
    let max = read_u32(&entry.join("max_brightness"))?;
    if max == 0 {
        return None;
    }
    let current = read_u32(&entry.join("brightness"))?;
    let device = entry.file_name()?.to_string_lossy().into_owned();
    Some(BrightnessState {
        kind,
        device,
        current,
        max,
    })
}

fn is_power_supply_uevent(datagram: &[u8]) -> bool {
    datagram
        .split(|&b| b == 0)
        .any(|field| field == b"SUBSYSTEM=power_supply")
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = read_dir
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    paths.sort();
    paths
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn read_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse().ok()
}

fn read_i64(path: &Path) -> Option<i64> {
    read_trimmed(path)?.parse().ok()
}

fn read_u32(path: &Path) -> Option<u32> {
    read_trimmed(path)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct TempSysClass {
        root: PathBuf,
    }

    impl TempSysClass {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "labbar-sysfs-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).expect("create temp sys_class dir");
            Self { root }
        }

        fn path(&self) -> &Path {
            &self.root
        }

        fn write(&self, rel: &str, contents: &str) {
            let full = self.root.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).expect("create fixture parent dir");
            }
            fs::write(full, contents).expect("write fixture file");
        }
    }

    impl Drop for TempSysClass {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn x86_discharging_and_charging_eta() {
        let sys = TempSysClass::new("x86");
        sys.write("power_supply/BAT0/type", "Battery\n");
        sys.write("power_supply/BAT0/status", "Discharging\n");
        sys.write("power_supply/BAT0/capacity", "50\n");
        sys.write("power_supply/BAT0/energy_now", "25000000\n");
        sys.write("power_supply/BAT0/energy_full", "50000000\n");
        sys.write("power_supply/BAT0/power_now", "10000000\n");

        let bat = read_battery_from(sys.path()).expect("should find BAT0");
        assert_eq!(bat.percent, 50);
        assert_eq!(bat.status, BatteryStatus::Discharging);
        assert!((bat.watts.expect("watts") - 10.0).abs() < 1e-4);
        assert_eq!(bat.time_remaining_mins, Some(150));

        // Switch to charging with missing capacity file to also verify energy_now/energy_full fallback.
        fs::remove_file(sys.path().join("power_supply/BAT0/capacity")).unwrap();
        sys.write("power_supply/BAT0/status", "Charging\n");
        sys.write("power_supply/BAT0/energy_now", "30000000\n");
        sys.write("power_supply/BAT0/power_now", "20000000\n");

        let bat = read_battery_from(sys.path()).expect("should find BAT0 charging");
        assert_eq!(bat.percent, 60);
        assert_eq!(bat.status, BatteryStatus::Charging);
        assert!((bat.watts.expect("watts") - 20.0).abs() < 1e-4);
        assert_eq!(bat.time_remaining_mins, Some(60));
    }

    #[test]
    fn apple_silicon_macsmc_negative_current_and_voltage() {
        let sys = TempSysClass::new("macsmc");
        sys.write("power_supply/macsmc-battery/type", "Battery\n");
        sys.write("power_supply/macsmc-battery/scope", "System\n");
        sys.write("power_supply/macsmc-battery/status", "Discharging\n");
        sys.write("power_supply/macsmc-battery/charge_now", "2000000\n"); // 2 Ah
        sys.write("power_supply/macsmc-battery/charge_full", "4000000\n"); // 4 Ah
        sys.write("power_supply/macsmc-battery/current_now", "-1000000\n"); // -1 A
        sys.write("power_supply/macsmc-battery/voltage_now", "12000000\n"); // 12 V

        let bat = read_battery_from(sys.path()).expect("should find macsmc-battery");
        // 1 A * 12 V = 12 W; 2 Ah * 12 V = 24 Wh -> 2 hours = 120 mins; capacity fallback = 50%.
        assert_eq!(bat.percent, 50);
        assert_eq!(bat.status, BatteryStatus::Discharging);
        assert!((bat.watts.expect("watts") - 12.0).abs() < 1e-4);
        assert_eq!(bat.time_remaining_mins, Some(120));
    }

    #[test]
    fn not_charging_full_and_low_power_return_none_eta() {
        let sys = TempSysClass::new("no-eta");
        sys.write("power_supply/BAT0/type", "Battery\n");
        sys.write("power_supply/BAT0/status", "Not charging\n");
        sys.write("power_supply/BAT0/capacity", "80\n");
        sys.write("power_supply/BAT0/energy_now", "40000000\n");
        sys.write("power_supply/BAT0/energy_full", "50000000\n");
        sys.write("power_supply/BAT0/power_now", "5000000\n");

        let bat = read_battery_from(sys.path()).expect("should find BAT0");
        assert_eq!(bat.status, BatteryStatus::NotCharging);
        assert_eq!(bat.time_remaining_mins, None);

        sys.write("power_supply/BAT0/status", "Full\n");
        let bat = read_battery_from(sys.path()).expect("should find BAT0");
        assert_eq!(bat.status, BatteryStatus::Full);
        assert_eq!(bat.time_remaining_mins, None);

        sys.write("power_supply/BAT0/status", "Discharging\n");
        sys.write("power_supply/BAT0/power_now", "50000\n"); // 0.05 W < 0.1 W
        let bat = read_battery_from(sys.path()).expect("should find BAT0");
        assert_eq!(bat.time_remaining_mins, None);
    }

    #[test]
    fn skips_hid_device_scope_battery() {
        let sys = TempSysClass::new("hid-skip");
        // Named alphabetically before BAT1 so it would be picked first if scope weren't checked.
        sys.write("power_supply/00-hid-mouse/type", "Battery\n");
        sys.write("power_supply/00-hid-mouse/scope", "Device\n");
        sys.write("power_supply/00-hid-mouse/capacity", "17\n");
        sys.write("power_supply/00-hid-mouse/status", "Discharging\n");

        // Also ensure AC adapters are skipped.
        sys.write("power_supply/AC/type", "Mains\n");

        // Only HID battery present -> None.
        assert_eq!(read_battery_from(sys.path()), None);

        sys.write("power_supply/BAT1/type", "Battery\n");
        sys.write("power_supply/BAT1/capacity", "92\n");
        sys.write("power_supply/BAT1/status", "Full\n");

        let bat = read_battery_from(sys.path()).expect("should pick BAT1");
        assert_eq!(bat.percent, 92);
        assert_eq!(bat.status, BatteryStatus::Full);
    }

    #[test]
    fn discovers_display_and_keyboard_backlights() {
        let sys = TempSysClass::new("backlights");

        // Missing keyboard backlight returns None cleanly.
        sys.write("leds/capslock/brightness", "0\n");
        sys.write("leds/capslock/max_brightness", "1\n");
        assert_eq!(read_kbd_brightness_from(sys.path()), None);

        // Skip invalid backlight with max_brightness == 0.
        sys.write("backlight/00-broken/brightness", "10\n");
        sys.write("backlight/00-broken/max_brightness", "0\n");
        sys.write("backlight/apple-panel-bl/brightness", "256\n");
        sys.write("backlight/apple-panel-bl/max_brightness", "512\n");

        assert_eq!(
            read_display_brightness_from(sys.path()),
            Some(BrightnessState {
                kind: BrightnessKind::Display,
                device: "apple-panel-bl".to_owned(),
                current: 256,
                max: 512,
            })
        );

        sys.write("leds/kbd_backlight/brightness", "128\n");
        sys.write("leds/kbd_backlight/max_brightness", "255\n");

        assert_eq!(
            read_kbd_brightness_from(sys.path()),
            Some(BrightnessState {
                kind: BrightnessKind::Keyboard,
                device: "kbd_backlight".to_owned(),
                current: 128,
                max: 255,
            })
        );
    }

    #[test]
    fn detects_power_supply_uevent_field() {
        assert!(is_power_supply_uevent(
            b"change@/devices/platform/macsmc-battery\0ACTION=change\0SUBSYSTEM=power_supply\0"
        ));
        assert!(!is_power_supply_uevent(
            b"change@/devices/virtual/backlight/apple-panel-bl\0SUBSYSTEM=backlight\0"
        ));
        assert!(!is_power_supply_uevent(
            b"change@/devices/foo\0SUBSYSTEM=power_supply_extra\0"
        ));
    }
}
