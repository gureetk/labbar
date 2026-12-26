# `labbar`

[![CI](https://github.com/gureetk/labbar/actions/workflows/ci.yml/badge.svg)](https://github.com/gureetk/labbar/actions/workflows/ci.yml)

A minimal, strictly CPU-rendered (`wl_shm`) Wayland top bar and integrated `xdg_popup` control center written in Rust for [`labwc`](https://labwc.github.io/) and compatible `wlroots` compositors.

`labbar` replaces Waybar, Python/GTK quick-settings panels, and separate tray applets with a single ~5.6 MB native binary engineered for **~10–20 MB idle RSS** (including 16 KiB page Apple Silicon / Alpine Linux systems) and **0% idle CPU**.

---

## Why `labbar`?

- **Strictly CPU-Rendered (`wl_shm`):** Uses `tiny-skia`, `cosmic-text`, and `resvg` — zero OpenGL/Vulkan/Mesa/AGX contexts, zero GTK/Cairo/Pango, zero `libxkbcommon`. The stripped release binary links only `libc`, `libm`, and `libgcc_s`.
- **0% Idle CPU:** Single-threaded `tokio` (`current_thread`) event loop sleeping on `epoll`. No 60 Hz `wl_surface::frame` loops, no 1-second clock polling (wakes strictly on minute boundaries, or when the clock is set), and strict hover/state diffing before every redraw.
- **Zero-Idle Popup RAM:** Every popover (`xdg_popup`) owns its own dedicated `wl_shm` `SlotPool` that is unmapped and destroyed the instant the popover closes.
- **Direct Hardware & System Integration:** Reads `/sys/class/power_supply/*` (x86 `energy_now`/`power_now` and Apple Silicon `macsmc-battery` `charge_now`/`current_now`/`voltage_now`) and backlights directly with `NETLINK_KOBJECT_UEVENT` plug/unplug events — zero `upower` dependency.

---

## Top Bar Layout & Interactions

Floating translucent dark pills (`#16161e` @ 92% opacity, `10px` radius) with coral (`#ff7f6b`) active highlights, HiDPI fractional scaling (`wp_fractional_scale_v1` + `wp_viewporter`), and full-color `.desktop` app icons (bounded LRU cache).

| Zone | Widget | Left-Click | Right-Click | Middle-Click | Scroll |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Left** | **Apps** pill | Launch `scripts.launcher` (`fuzzel`) | — | — | — |
| **Left** | **Workspaces** (`ext_workspace_v1`) | Switch workspace | — | — | — |
| **Left** | **Taskbar** (`wlr-foreign-toplevel`) *(grouped by workspace, or only the current one; collapses when empty; caps before clock with `+N`)* | Focus / minimize toggle | — | Close window | — |
| **Center** | **Clock** (`ddd MMM d  h:mm a`) | Open Calendar popover | Launch `scripts.notifications` | — | — |
| **Center** | **DND** pill *(visible only when active)* | Toggle Do Not Disturb (`makoctl`) | — | — | — |
| **Right** | **Clipboard** | Open Clipboard popover | — | — | — |
| **Right** | **Wi-Fi** | Open Wi-Fi popover | Toggle Wi-Fi power | — | — |
| **Right** | **Bluetooth** | Open Bluetooth popover | Toggle Bluetooth power | — | — |
| **Right** | **Volume** | Open Audio popover | Toggle mute | — | Volume ±5% + `osd.sh volume` |
| **Right** | **Battery** (5-level icon + `%`) | Open Control Center popover | — | — | Brightness ±5% + `osd.sh brightness` |
| **Right** | **Sliders** pill | Open Control Center popover | — | — | Brightness ±5% + `osd.sh brightness` |

---

## Integrated Popovers (`xdg_popup`)

All popovers anchor natively to the clicked bar widget, grab focus so clicking outside or pressing `Esc` closes them immediately, and resize dynamically up to `420px` logical height with clipped internal scrolling:

- **Wi-Fi (`net.connman.iwd`):** Power toggle pill, scan trigger, 4-tier signal bars, lock & connected indicators, and a `fuzzel --dmenu --password` prompt for new secured networks, which closes by itself if the Wi-Fi service stops waiting. Enterprise (802.1X) networks have to be set up outside `labbar` first. *(Temporary `NetworkManager` shim available behind `--features fedora-test`.)*
- **Bluetooth (`org.bluez`):** Power & scan toggles (scanning stops on close or after 30 seconds to prevent background radio drain), paired devices with live `Battery1` percentages, and one-click pair + connect for discovered devices (with built-in `NoInputNoOutput` `Agent1`, which rejects pairing requests you didn't start).
- **Audio (`wpctl`):** Smooth throttled coral drag sliders (<= 20 Hz + guaranteed final write on release), mute toggles, and selectable output sinks / input sources.
- **Control Center (`sysfs` + `org.freedesktop.login1`):** Display & keyboard brightness drag sliders (auto-hidden if hardware lacks a backlight; the display stays at 1% or more, because at 0 many panels turn black), direct-sysfs battery telemetry card (percentage, status badge, wattage, and ETA), a **Show apps** switch for the taskbar (**All desktops** or **This desktop**), and a 2×4 quick-action grid (**Do Not Disturb**, **Screenshot**, **Display Scale**, **Keybinds**, **Lock**, immediate **Suspend**, and two-step 3-second `"Confirm?"` guards on **Reboot** and **Power Off**).
- **Calendar (`mako`):** Month view with today highlighted and buttons to browse months, above the recent notifications (newest first, including ones hidden by Do Not Disturb). The list is read from mako each time the popover opens. mako keeps 5 past notifications by default; set `max-history=20` in `~/.config/mako/config` for more.
- **Clipboard:** The last 20 things you copied, newest first. Click one to put it on the clipboard again and paste it with `Ctrl+V`. **×** forgets one item, and **Clear** forgets everything. See [Clipboard](#clipboard) for how it works.

When something you asked for does not work, such as joining a network or pairing a device, the open popover says why. If it is closed, you get a desktop notification instead.

---

## Requirements

- **Build:** Rust `1.89+` (`cargo`)
- **Compositor:** `labwc` (or another `wlroots` compositor supporting `zwlr_layer_shell_v1`, `ext_workspace_v1`, `zwlr_foreign_toplevel_manager_v1`, and `ext_data_control_v1`)
- **Fonts:** `Font Awesome 6 Free` (Solid) and `Font Awesome 6 Brands` for monochrome bar/popover icons (another installed major version, such as 7 on Alpine, is used if 6 is missing)
- **System Services (all optional — missing daemons degrade gracefully):**
  - `iwd` (default Wi-Fi backend) or `NetworkManager` (when built with `--features fedora-test`)
  - `bluez` (Bluetooth)
  - `wireplumber` / `wpctl` (Audio)
  - `elogind` or `systemd-logind` (backlight writes & power actions)
  - `fuzzel` (app launcher & Wi-Fi passphrase prompt) and `mako` with `makoctl` (recent notifications, Do Not Disturb state, and `labbar`'s own error messages)

---

## Building & Installing

### Native Build (Alpine Linux / `iwd` — Default)

```bash
cargo build --release
install -Dm755 target/release/labbar ~/.local/bin/labbar
```

### Fedora Testing Build (Temporary `NetworkManager` Wi-Fi Shim)

```bash
cargo build --release --features fedora-test
install -Dm755 target/release/labbar ~/.local/bin/labbar
```

---

## Configuration

**No config file is required** — `labbar` ships with compiled-in defaults matching [`config/theme.toml`](config/theme.toml).

To override any color, bar dimension, font family, or script path without recompiling, copy `config/theme.toml` to `~/.config/labbar/theme.toml` (partial configs are supported; omitted keys fall back to defaults). A key that does not exist or a value that makes no sense is skipped, and a notification at startup lists what was skipped:

```bash
mkdir -p ~/.config/labbar
cp config/theme.toml ~/.config/labbar/theme.toml
```

### Taskbar Grouping

**Show apps** in the Control Center switches the taskbar between two views:

- **All desktops** (default): every window, grouped by workspace, with the workspace name in front of each group.
- **This desktop**: only windows on the current workspace.

The choice is saved in `~/.local/state/labbar/settings.toml` (or under `$XDG_STATE_HOME`).

`labwc` does not tell other programs which workspace a window is on, so `labbar` works it out: a window opens on the current workspace, and a focused window is on the current workspace. This goes wrong in a few cases, until the window is focused again:

- **Open before `labbar` started:** the workspace is unknown. These windows sit after the last divider, in both views.
- **Moved without following it** (`SendToDesktop` with `follow="no"`, also in a window rule): still listed under the old workspace.
- **Shown on all workspaces** (`ToggleOmnipresent`): listed under the workspace where it last had focus.
- **Focused when you switch workspace with the launcher open:** listed under the workspace you switched to.

### Clipboard

On Wayland, what you copy stays in the program you copied it from, and is gone when you close that program. `labbar` keeps it, so you can still paste it. No other clipboard program is needed.

- **What is kept:** text, formatted text, images, and files copied or cut in a file manager. Formats that only one program understands, such as layers in an image editor, are still lost when it closes.
- **How much:** 20 items, and at most 8 MB together. The newest item is always kept, up to 32 MB.
- **Privacy:** items are only in memory, never on disk, and are gone when `labbar` stops. Passwords are left out if the program marks them as passwords, as KeePassXC does. Other passwords are listed like any text until you remove them.

The button is hidden if the compositor does not support `ext_data_control_v1`. `labwc` 0.9 and later do.

### External Scripts & `SIGUSR1`

External scripts default to `~/.config/labwc/scripts/` (all paths support `~` expansion and can be overridden under `[scripts]` in `theme.toml`):

- `launcher` (default `fuzzel`), `notifications.sh`, `osd.sh` (invoked with `"volume"` or `"brightness"`), `screenshot.sh`, `scale.sh`, `keybinds.sh`, `lock.sh`.

Send `SIGUSR1` from hardware volume/brightness/DND keybinds to refresh `wpctl`, `makoctl`, and `sysfs` state immediately at 0% idle CPU:

```bash
pkill -USR1 labbar
```

### `labwc` Autostart

Add to `~/.config/labwc/autostart`:

```sh
labbar >/dev/null 2>&1 &
```

---

## Profiling & Resource Verification

Verify dynamic dependencies, idle RSS, zero-idle popup `memfd` teardown, and 0% idle CPU on a running `labwc` session:

```bash
# 1. Strictly CPU-only dynamic libraries (zero Mesa/GTK/xkbcommon/libpipewire)
ldd target/release/labbar

# 2. Idle RSS (target ~10–20 MB on Alpine, < 25 MB on Fedora)
PID=$(pidof labbar)
grep -E '^(Rss|Pss|Private_Dirty):' /proc/$PID/smaps_rollup

# 3. Zero-idle popup shm teardown (open all 6 popovers, close them, then check)
ls -l /proc/$PID/fd | grep memfd
grep -E '^(Rss|Pss):' /proc/$PID/smaps_rollup

# 4. 0% idle CPU (zero epoll_wait wakeups between minute boundaries)
strace -e trace=epoll_wait -p $PID
```

---

## Architecture

See [SPEC.md](SPEC.md) for full protocol contracts, visual palette tokens, and CI dependency guardrails.

---

## License

[MIT](LICENSE)
