# `labbar`

Minimal, strictly CPU-rendered (`wl_shm`) Wayland top bar and integrated `xdg_popup` control center written in Rust for `labwc` and compatible `wlroots` compositors.

Designed for **~10–20 MB idle RSS** (including 16 KiB page Apple Silicon / Alpine Linux systems) and **0% idle CPU**, `labbar` replaces Waybar, Python/GTK quick-settings panels, and separate tray applets with a single ~5.6 MB native binary linking only `libc`, `libm`, and `libgcc_s`.

## Features

- **Top Bar (`zwlr_layer_surface_v1`):**
  - **Left:** `Apps` launcher pill, clickable `ext_workspace_v1` workspaces (coral active pill, red urgent), and full-color `zwlr_foreign_toplevel_manager_v1` app-icon taskbar (collapses when empty; caps cleanly before the center clock with a `+N` overflow badge when many windows are open).
  - **Center:** Minute-aligned clock pill (`ddd MMM d  h:mm a` — wakes once per minute, never polls every second) + conditional amber Do Not Disturb pill (`makoctl`).
  - **Right:** Unified status cluster (Wi-Fi, Bluetooth, Volume with scroll + OSD, Brightness with scroll + OSD, 5-level Battery + percentage) and Control Center sliders pill.
- **Native Integrated Popovers (`xdg_popup`, zero idle RAM):**
  - **Wi-Fi:** `net.connman.iwd` over system D-Bus (default), scan trigger, 4-tier signal bars, scrollable list, and `fuzzel --dmenu --password` passphrase handoff (dismissing the popup grab before spawning `fuzzel`). Temporary `NetworkManager` shim available behind `--features fedora-test`.
  - **Bluetooth:** `org.bluez` over system D-Bus (`Adapter1`, `Device1`, `Battery1`, `Agent1`), paired battery percentages, one-click pair + connect, and automatic `StopDiscovery` on close.
  - **Audio:** `wpctl` CLI wrapper with smooth throttled coral drag sliders (<= 20 Hz + final write on release), mute toggles, and output sink / input source switching.
  - **Control Center:** Direct `/sys/class` display & keyboard brightness sliders (`org.freedesktop.login1.Session.SetBrightness`), direct `sysfs` battery telemetry card (x86 `energy_now`/`power_now` + Apple Silicon `macsmc-battery` `charge_now`/`current_now`/`voltage_now` + instant `NETLINK_KOBJECT_UEVENT` plug/unplug), and a 2×4 quick-action grid with two-step 3-second inline `"Confirm?"` guards on Reboot and Power Off.

## Building

Requires **Rust 1.86+** and `Font Awesome 6 Free` / `Font Awesome 6 Brands` installed for bar & popover icons.

### Native Build (Alpine Linux / `iwd` — Default)

```bash
cargo build --release
```

### Fedora Testing Build (Temporary `NetworkManager` Wi-Fi Shim)

```bash
cargo build --release --features fedora-test
```

The stripped release binary is written to `target/release/labbar`.

## Configuration & `labwc` Integration

`labbar` runs out of the box with compiled-in defaults. To customize colors, geometry, fonts, or external script paths, copy `config/theme.toml` to `~/.config/labbar/theme.toml` (any omitted key falls back to defaults):

```bash
mkdir -p ~/.config/labbar
cp config/theme.toml ~/.config/labbar/theme.toml
```

### External Scripts & `SIGUSR1`

External scripts default to `~/.config/labwc/scripts/` (overridable under `[scripts]` in `theme.toml`):

- `launcher` (default `fuzzel`), `notifications.sh`, `osd.sh` (invoked with `"volume"` or `"brightness"`), `screenshot.sh`, `scale.sh`, `keybinds.sh`, `lock.sh`.

Send `SIGUSR1` after hardware media/brightness/DND keybinds to refresh `wpctl`, `makoctl`, and `sysfs` state immediately without polling:

```bash
pkill -USR1 labbar
```

Example `~/.config/labwc/autostart` entry:

```sh
labbar >/dev/null 2>&1 &
```

## Live Verification & Profiling Checklist

Run these checks on your `labwc` session to verify resource budgets and compositor behavior:

```bash
# 1. Confirm strictly CPU-only dynamic library dependencies (zero Mesa/GTK/xkbcommon)
ldd target/release/labbar

# 2. Check idle RSS (target < 25 MB on Fedora, ~10–20 MB on Alpine)
PID=$(pidof labbar)
grep -E '^(Rss|Pss|Private_Dirty):' /proc/$PID/smaps_rollup

# 3. Verify zero-idle popup shm teardown: open all 4 popovers, close them, then compare memfd count & RSS
ls -l /proc/$PID/fd | grep memfd
grep -E '^(Rss|Pss):' /proc/$PID/smaps_rollup

# 4. Confirm 0% idle CPU (zero epoll_wait wakeups between minute boundaries)
strace -e trace=epoll_wait -p $PID
```

## Architecture & Guardrails

See [SPEC.md](SPEC.md) for the complete architecture specification, Wayland protocol contracts, and CI guardrails.
