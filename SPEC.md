# `labbar` — Lightweight Rust Wayland Bar & Control Center

**Repository:** `github.com/gureetk/labbar`  
**Binary:** `labbar`  
**Config:** `~/.config/labbar/theme.toml`

`labbar` is a minimal, strictly CPU-rendered (`wl_shm`) Wayland top bar and integrated popover control center written in Rust for `labwc` (and compatible `wlroots` compositors). It is designed for ultra-low idle RAM (~10–20 MB on 16 KiB page Apple Silicon / Alpine Linux) and 0% idle CPU usage, replacing Waybar, Python/GTK3 quick-settings panels, and separate GUI applets with a single native binary.

---

## 1. Core Architectural Constraints

1. **Strictly CPU-Rendered (`wl_shm`):** Do **not** use `wgpu`, `egui`, `iced`, `slint` (wgpu), or `gtk4-rs`. Initializing an OpenGL/Vulkan context via Mesa/AGX on Apple Silicon pulls ~50–100+ MB of shader compiler libraries into RAM. All rendering must use `tiny-skia` + `cosmic-text` + `resvg` into `wl_shm` pixel buffers.
2. **Strict Dirty-Flag Rendering (Battery Rule):** `labbar` must be 100% event-driven and sleep at **0% CPU** on `epoll` when idle. Only call `render()` and `commit()` when visible state actually changes (Wayland event, D-Bus signal, pointer hover/drag, `SIGUSR1`, netlink power uevent, or clock minute boundary). Draw each surface at most once per compositor frame by requesting a single `wl_surface::frame` callback with each commit. **Never** run an unconditional 60 Hz `wl_surface::frame` loop, and wake for the clock strictly on the next minute boundary rather than polling every second. The timer follows the wall clock (`timerfd` with `CLOCK_REALTIME`), so it is also right after suspend or when the clock is set.
3. **Zero-Idle Popup Buffers:** When a popover (`xdg_popup`) closes, destroy the `xdg_popup` surface and drop its dedicated `wl_shm` pixel buffer immediately. Idle memory is limited to the thin top-bar buffer and a bounded icon cache (~10–20 MB total).
4. **No Custom Text-Input Widget (v1):** Build clickable rows, toggle pills, and drag sliders natively. For entering a new Wi-Fi password, dismiss the active popover first, then spawn `fuzzel --dmenu --password --prompt "Password (<ssid>): "` and pass the result to `iwd`. Close the prompt when `iwd` stops waiting for the answer or another prompt opens.
5. **Alpine-First with Removable Fedora Test Shim:** Target `iwd` (`net.connman.iwd`) and `org.freedesktop.login1` (`elogind` / `systemd-logind`) directly. Because `systemd-logind` and `elogind` share the exact same `org.freedesktop.login1` D-Bus API, **only** Wi-Fi differs during Fedora testing. Quarantine the temporary `NetworkManager` fallback in `src/backends/wifi_nm.rs` gated behind `#[cfg(feature = "fedora-test")]` so it can be cleanly deleted after Alpine migration.

6. **Failures Are Visible:** When something the user asked for fails, say why in plain words: in the popover it belongs to if that is open, otherwise as a desktop notification. Failures of things labbar does by itself, or many times a second during a drag, only go to the log. Backends never block the bar: their state arrives as events once it is known, and a service may start, stop or restart at any time.

---

## 2. Rust Stack & Build Profile

* **MSRV:** Rust `1.89+` (required by `zbus` `6.8` and `resvg` `0.51`).
* **`Cargo.toml` features & release profile:**

```toml
[features]
default = []
# Wi-Fi through NetworkManager instead of iwd, for testing on Fedora. Temporary: delete after the move to Alpine.
fedora-test = []

[profile.release]
opt-level = "z"
lto = true
codegen-units = 1
strip = true
panic = "abort"
```

* **Wayland Client:** `smithay-client-toolkit` (`0.21.1`, without `calloop`) + `wayland-client` + `wayland-protocols` (`ext_workspace_v1`, `ext_data_control_v1`, `wp_fractional_scale_v1`, `wp_viewporter`) + `wayland-protocols-wlr` (`zwlr_foreign_toplevel_manager_v1`, `zwlr_layer_shell_v1`). Driven on the single-threaded `tokio` `current_thread` runtime via `AsyncFd`.
* **2D Rendering & Icons:** `tiny-skia` (rounded rects, pills, sliders, alpha compositing), `cosmic-text` (HiDPI text + Font Awesome / Nerd Font glyphs), `resvg` + `image` (PNG-only; SVG/PNG `.desktop` app icons), `freedesktop-icons` (icon theme lookup with bounded in-memory cache).
* **System Backends:** `zbus` (`default-features = false, features = ["tokio"]` for `iwd`, `bluez`, `org.freedesktop.login1`), `tokio` (single-threaded `current_thread` runtime to minimize thread stack overhead on 16 KiB pages), `wpctl` CLI wrapper for v1 audio, `toml` + `serde` (`theme.toml` loader).

---

## 3. Wayland Protocol Contracts

1. **Top Bar (`zwlr_layer_surface_v1`):**
   * Single bar on compositor's default output (`output = None`).
   * Layer: `Top`, Anchor: `Top | Left | Right`, Exclusive zone: `36px` logical (`30px` pill height + `6px` top margin, scaled by `wp_fractional_scale_v1` + `wp_viewporter` or `wl_surface::set_buffer_scale` fallback).
2. **Workspaces (`ext_workspace_v1`):**
   * Bind `ext_workspace_manager_v1`, track workspace names (`1`, `2`, `3`, `4`) and active/urgent states. Stage updates and publish on `done`.
   * Left-click on a workspace pill calls `workspace.activate()` + `manager.commit()`.
3. **Clickable App-Icon Taskbar (`zwlr_foreign_toplevel_manager_v1`):**
   * Track open toplevels (`app_id`, `state` including `activated`/`minimized`). Stage updates and publish on `done`.
   * Resolve `app_id` → `.desktop` icon path once and cache the rasterized `tiny-skia::Pixmap` at `18×18` logical px (scaled to buffer scale, bounded LRU cache).
   * **Workspace of a window:** No protocol reports it, so it is inferred. A window opens on the current workspace, and the focused window is on the current workspace. The pair is read only after a `wl_display.sync` round trip, because the workspace and window reports can arrive separately, and never while a popover holds the keyboard. Windows already open at startup have no workspace until they are focused.
   * **Left-click:** Toggle focus/minimize (`set_minimized` if already active, else `unset_minimized` + `activate`).
   * **Middle-click:** `close()`.
4. **Native Integrated Popovers (`xdg_popup`):**
   * Spawn via `zwlr_layer_surface_v1::get_popup(xdg_popup, positioner)`.
   * Anchor `xdg_positioner` to the clicked bar widget's bounding rectangle (`Gravity::Bottom`, `Anchor::BottomRight` for right-side widgets, `Anchor::Bottom` for the centered clock).
   * Set the bar's keyboard interactivity to `Exclusive` just before opening the popup and back to `None` on close, so `Esc` reaches `labbar` and closes the popup. The popup grab alone does not move keyboard focus.
   * Call `xdg_popup::grab(seat, serial)` so clicking anywhere outside the popup triggers `popup_done`, which destroys the popup and drops its dedicated `wl_shm` `SlotPool`.
5. **Clipboard (`ext_data_control_v1`):**
   * Read everything that is put on the clipboard once, at most one text, HTML, file list and image format each, and leave the program that owns it in charge. It can offer more formats than labbar keeps.
   * When the clipboard has been empty for 250 ms because that program closed, put the kept item on it. Filling it at once would lose the next copy from programs that empty it between two copies, such as Chromium. labbar's own offers carry the type `application/x-labbar-clipboard`, so that it does not read them back.
   * Never read anything offered with `x-kde-passwordManagerHint`, and do not replace it when it goes away. Ignore the primary selection.
   * Keep at most 20 items and 8 MB, except that the newest item stays up to 32 MB per format. Never write items to disk or to the log.

---

## 4. Visual Design & `theme.toml`

`labbar` renders a **floating, translucent dark pill bar** with a **coral** accent color across active indicators, sliders, and toggles.

### Default Geometry & Typography
* **Bar strip:** Transparent full-width top strip, `30px` pill height, `6px` top margin, `8px` left/right margins, `6px` gap between floating pills.
* **Pills:** `10px` border radius, `11px` horizontal padding (`3px` for the compact workspace pill; `7px` per item inside the unified right status cluster), `#16161e` at `92%` opacity.
* **Fonts:** `sans-serif` at `13px` logical for text; `"Font Awesome 6 Free"` / `"Font Awesome 6 Brands"` for monochrome bar/popover icons, drawn at the closest installed weight (`900` Solid, `400` Brands). If version 6 is missing, the newest installed Font Awesome is used.

### Default Color Palette (Dark + Coral)
* `bg`: `#16161e` (bar pills at `0.92` alpha; solid popovers)
* `hover` / `border`: `#2a2c3a` (hover states, slider tracks, `1px` popover borders)
* `fg`: `#e6e6ef` (primary text & active icons)
* `muted`: `#8a8ca0` (inactive workspaces, disconnected/muted/off icons)
* `accent`: **`#ff7f6b`** (**coral** — active workspace pill, `2px` active taskbar underline, active toggle switches, slider fills, active row highlights)
* `green`: `#9ece6a` (charging/plugged battery, connected status dot)
* `amber`: `#e0af68` (warning battery, Do Not Disturb bell)
* `red`: `#f7768e` (critical battery, urgent workspaces, destructive power actions)

### Module State Highlights
* **Workspaces:** Inactive numbers are `muted` on transparent; active workspace is a solid **coral (`#ff7f6b`)** pill (`7px` radius) with `#16161e` text.
* **Taskbar:** Collapses/hides completely when there are no windows to show. Groups are separated by a thin divider and start with the workspace name (**coral** for the current one, otherwise `muted`). When space runs out, the focused window and the current workspace are kept first. Open windows show `18×18` full-color icons; active window gets a `#2a2c3a` pill + `2px` bottom **coral (`#ff7f6b`)** underline; minimized windows render at `50%` opacity.
* **Popovers:** Solid `#16161e` background, `1px solid #2a2c3a` border, `10px` corner radius, `#2a2c3a` row hover, **coral (`#ff7f6b`)** slider fills and active toggle pills.

### Optional `~/.config/labbar/theme.toml`
Loaded on startup (falling back to compiled-in defaults above) so colors, bar height, margins, radius, font size, and `[scripts]` paths can be tweaked without recompiling. Settings apply one by one, so a mistake only affects itself. Unknown keys and invalid values are listed in a notification.

---

## 5. Bar Layout, Scripts & Integrated Popovers

### External Scripts & External Sync
* All external scripts default to `~/.config/labwc/scripts/` and are overridable via `[scripts]` in `~/.config/labbar/theme.toml` (with `~` expansion).
* `osd.sh` is invoked with `"volume"` on volume adjustments and `"brightness"` on brightness adjustments.
* Sending `SIGUSR1` (`pkill -USR1 labbar`) triggers an immediate refresh of `wpctl` audio, `makoctl` DND, and `sysfs` battery/backlight state at 0% idle CPU.

### Top Bar Zones
* **Left:**
  * `Apps` pill → spawns `fuzzel` (`scripts.launcher`)
  * Workspaces pill (`1 2 3 4`) → clickable `ext-workspace-v1` pills (coral active highlight)
  * Taskbar pill → full-color app icons (`wlr-foreign-toplevel-management`, hidden when empty), either all windows grouped by workspace (default) or only those on the current workspace
* **Center:**
  * Clock pill (`ddd MMM d  h:mm a`, waking strictly on minute boundaries) → left-click opens **Calendar Popover**; right-click spawns `scripts.notifications` (`~/.config/labwc/scripts/notifications.sh`)
  * DND pill (only visible when `makoctl mode` contains `do-not-disturb`, amber bell icon) → left-click toggles DND
* **Right:**
  * **Unified Status Cluster pill** (`7px` padding per item):
    * **Clipboard** → left-click opens **Clipboard Popover** (hidden if the compositor lacks `ext_data_control_v1`)
    * **Wi-Fi** → left-click opens **Wi-Fi Popover**; right-click toggles Wi-Fi power
    * **Bluetooth** → left-click opens **Bluetooth Popover**; right-click toggles BT power
    * **Volume** → left-click opens **Audio Popover**; right-click toggles mute; scroll adjusts volume + triggers `osd.sh volume`
    * **Battery** → left-click opens **Control Center Popover**; scroll adjusts brightness + triggers `osd.sh brightness`
  * **Sliders pill** → left-click opens **Control Center Popover**; scroll adjusts brightness like Battery

### Popover Specifications
1. **Wi-Fi Popover:**
   * **Backend:** `net.connman.iwd` over system D-Bus (default). Temporary `#[cfg(feature = "fedora-test")]` `NetworkManager` backend for testing on Fedora.
   * **UI:** Header with coral Wi-Fi toggle pill + Scan button; scrollable network list (SSID, lock icon, signal bars, connected checkmark). New networks with a password dismiss the popup, spawn `fuzzel --dmenu --password`, and pass the passphrase to `iwd` Agent. The agent is only registered while labbar connects. Enterprise (802.1X) networks need a profile made outside labbar.
2. **Bluetooth Popover:**
   * **Backend:** `org.bluez` over system D-Bus (`Adapter1`, `Device1`, `Battery1`). The built-in `Agent1` approves only the device the user is pairing or connecting, plus services of trusted devices, and rejects everything else.
   * **UI:** Header with coral Bluetooth toggle pill + Scan toggle (stops discovery automatically on close and after 30 seconds); paired devices list (name, connected state, battery % if exposed); discovered devices section for one-click pair + connect.
3. **Audio Popover:**
   * **Backend:** `wpctl` CLI wrapper (refreshes on startup, bar scroll/mute, popover open/actions, or `SIGUSR1`).
   * **UI:** Coral output volume drag slider + mute toggle; selectable output sinks list; input mic drag slider + mute toggle + source selector.
4. **Control Center Popover:**
   * **Display & Keyboard Brightness:** Coral drag sliders reading `/sys/class/backlight/*` and `/sys/class/leds/*kbd_backlight*`, writing via `org.freedesktop.login1.Session.SetBrightness` (no root/polkit required). The display never goes below 1%.
   * **Battery Card:** Reads `/sys/class/power_supply/*` directly (`capacity`, `status`, `energy_now`/`power_now` or `charge_now`/`current_now` + `voltage_now`) for percentage, wattage, and time remaining—zero `upower` dependency. Instant plug/unplug via `NETLINK_KOBJECT_UEVENT` + refresh on minute boundary.
   * **Show apps:** Two-segment switch between the taskbar views **All desktops** and **This desktop**, saved in `~/.local/state/labbar/settings.toml`. Hidden if the compositor has no workspaces.
   * **Quick Action Grid:** Do Not Disturb toggle (`makoctl`), Screenshot (`screenshot.sh`), Display Scale (`scale.sh`), Keybinds (`keybinds.sh`), Lock (`lock.sh`), Suspend (immediate), Reboot & Power Off (two-step `"Confirm?"` 3-second inline confirm via `org.freedesktop.login1.Manager`).
5. **Calendar Popover:**
   * **Calendar:** Six-week month grid starting on Sunday, with today in coral, previous/next month buttons, and a **Today** button while another month is shown.
   * **Notifications:** `fr.emersion.Mako` `ListNotifications` + `ListHistory` over the session D-Bus, newest first, one line each for summary and body. Read once each time the popover opens over a connection that is closed again right away, so nothing listens while idle. Never auto-starts mako. Volume and brightness pop-ups from `osd.sh` (app name `osd`) are left out.
6. **Clipboard Popover:**
   * **UI:** Header with a **Clear** button; scrollable list of copied items, newest first, one line each with an icon for text, image or files. The item on the clipboard now has the coral row highlight.
   * **Actions:** Clicking an item puts it back on the clipboard, moves it to the top and closes the popover. A **×** on the hovered row removes the item. Removing the item that is on the clipboard, or **Clear**, also empties the clipboard.
