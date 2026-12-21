use smithay_client_toolkit::seat::pointer::BTN_LEFT;
use tiny_skia::PixmapMut;

use crate::backends::{WifiNetwork, WifiSecurity};
use crate::render::{fill_rounded_rect, stroke_rounded_rect, text::TextRenderer};
use crate::state::{AppState, Rect, UiAction};
use crate::ui::{PopupOutcome, PopupView, widgets};

/// Fixed logical width (px) for the Wi-Fi popover.
const POPUP_WIDTH: u32 = 300;
/// Maximum logical height (px) for the Wi-Fi popover before the network list scrolls.
const POPUP_MAX_HEIGHT: u32 = 400;
const HEADER_HEIGHT: f32 = 44.0;
const DIVIDER_HEIGHT: f32 = 1.0;
const BODY_TOP: f32 = HEADER_HEIGHT + DIVIDER_HEIGHT;
const BODY_PAD_TOP: f32 = 6.0;
const BODY_PAD_BOTTOM: f32 = 8.0;
const EMPTY_BODY_HEIGHT: f32 = 40.0;
const ERROR_BANNER_HEIGHT: f32 = 28.0;
const ERROR_BANNER_GAP: f32 = 6.0;
const ROW_HEIGHT: f32 = 34.0;
const ROW_VISUAL_INSET_Y: f32 = 1.0;
const ROW_VIEWPORT_MARGIN_X: f32 = 7.0;
const ROW_SCROLLBAR_GUTTER: f32 = 9.0;
const ROW_INNER_PAD_X: f32 = 11.0;
const ROW_RIGHT_PAD_X: f32 = 10.0;

const SCAN_BUTTON_SIZE: f32 = 28.0;
const HEADER_CONTROL_GAP: f32 = 8.0;

const SIGNAL_BAR_COUNT: usize = 4;
const SIGNAL_BAR_WIDTH: f32 = 3.0;
const SIGNAL_BAR_GAP: f32 = 1.5;
const SIGNAL_BAR_HEIGHTS: [f32; SIGNAL_BAR_COUNT] = [5.0, 8.0, 11.0, 14.0];
const SIGNAL_TOTAL_WIDTH: f32 =
    SIGNAL_BAR_COUNT as f32 * SIGNAL_BAR_WIDTH + (SIGNAL_BAR_COUNT - 1) as f32 * SIGNAL_BAR_GAP;
const SIGNAL_SSID_GAP: f32 = 10.0;

const LOCK_SLOT_WIDTH: f32 = 12.0;
const CHECK_SLOT_WIDTH: f32 = 14.0;
const BADGE_GAP: f32 = 6.0;

// Font Awesome 6 Free (Solid) glyph codepoints.
const ICON_SCAN: &str = "\u{f2f1}"; // fa-rotate
const ICON_LOCK: &str = "\u{f023}"; // fa-lock
const ICON_CHECK: &str = "\u{f00c}"; // fa-check

/// Maps normalized Wi-Fi signal strength (`0..=100`) to a 4-tier bar index (`0..=3`).
pub fn signal_tier(signal: u8) -> u8 {
    match signal {
        0..=24 => 0,
        25..=49 => 1,
        50..=74 => 2,
        _ => 3,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WifiHitTarget {
    Scan,
    Toggle,
    Network(usize),
}

#[derive(Debug, Clone, Copy)]
struct WifiLayout {
    width: u32,
    height: u32,
    toggle_rect: Rect,
    scan_rect: Rect,
    error_rect: Option<Rect>,
    viewport: Rect,
    content_height: f32,
    has_list: bool,
}

fn compute_layout(state: &AppState) -> WifiLayout {
    let w = POPUP_WIDTH as f32;
    let toggle_x = w - widgets::POPUP_PADDING - widgets::TOGGLE_WIDTH;
    let toggle_y = (HEADER_HEIGHT - widgets::TOGGLE_HEIGHT) * 0.5;
    let toggle_rect = Rect::new(
        toggle_x,
        toggle_y,
        widgets::TOGGLE_WIDTH,
        widgets::TOGGLE_HEIGHT,
    );

    let scan_x = toggle_x - HEADER_CONTROL_GAP - SCAN_BUTTON_SIZE;
    let scan_y = (HEADER_HEIGHT - SCAN_BUTTON_SIZE) * 0.5;
    let scan_rect = Rect::new(scan_x, scan_y, SCAN_BUTTON_SIZE, SCAN_BUTTON_SIZE);

    let content_w = (w - widgets::POPUP_PADDING * 2.0).max(0.0);

    if !state.wifi.available || !state.wifi.powered {
        let height = (BODY_TOP + BODY_PAD_TOP + EMPTY_BODY_HEIGHT + BODY_PAD_BOTTOM).ceil() as u32;
        return WifiLayout {
            width: POPUP_WIDTH,
            height: height.min(POPUP_MAX_HEIGHT),
            toggle_rect,
            scan_rect,
            error_rect: None,
            viewport: Rect::new(
                1.0,
                BODY_TOP + BODY_PAD_TOP,
                (w - 2.0).max(0.0),
                EMPTY_BODY_HEIGHT,
            ),
            content_height: 0.0,
            has_list: false,
        };
    }

    let mut body_y = BODY_TOP + BODY_PAD_TOP;
    let error_rect = state
        .wifi
        .last_error
        .as_deref()
        .filter(|msg| !msg.is_empty())
        .map(|_| {
            let rect = Rect::new(
                widgets::POPUP_PADDING,
                body_y,
                content_w,
                ERROR_BANNER_HEIGHT,
            );
            body_y += ERROR_BANNER_HEIGHT + ERROR_BANNER_GAP;
            rect
        });

    if state.wifi.networks.is_empty() {
        let height = (body_y + EMPTY_BODY_HEIGHT + BODY_PAD_BOTTOM).ceil() as u32;
        return WifiLayout {
            width: POPUP_WIDTH,
            height: height.min(POPUP_MAX_HEIGHT),
            toggle_rect,
            scan_rect,
            error_rect,
            viewport: Rect::new(1.0, body_y, (w - 2.0).max(0.0), EMPTY_BODY_HEIGHT),
            content_height: 0.0,
            has_list: false,
        };
    }

    let content_height = (state.wifi.networks.len() as f32) * ROW_HEIGHT;
    let overhead_h = body_y + BODY_PAD_BOTTOM;
    let total_height = ((overhead_h + content_height).ceil() as u32).min(POPUP_MAX_HEIGHT);
    let viewport_h = (total_height as f32 - overhead_h).max(0.0);

    WifiLayout {
        width: POPUP_WIDTH,
        height: total_height,
        toggle_rect,
        scan_rect,
        error_rect,
        viewport: Rect::new(1.0, body_y, (w - 2.0).max(0.0), viewport_h),
        content_height,
        has_list: true,
    }
}

/// Native CPU-rendered Wi-Fi popover with scan trigger, power toggle, and scrollable AP list.
pub struct WifiPopup {
    scroll: widgets::ScrollState,
    hovered: Option<WifiHitTarget>,
    last_pointer: Option<(f32, f32)>,
}

impl WifiPopup {
    pub fn new() -> Self {
        Self {
            scroll: widgets::ScrollState::new(0.0),
            hovered: None,
            last_pointer: None,
        }
    }

    fn hit_test(
        &self,
        layout: &WifiLayout,
        x: f32,
        y: f32,
        state: &AppState,
    ) -> Option<WifiHitTarget> {
        if !state.wifi.available {
            return None;
        }
        if layout.toggle_rect.contains(x, y) {
            return Some(WifiHitTarget::Toggle);
        }
        if !state.wifi.powered {
            return None;
        }
        if layout.scan_rect.contains(x, y) {
            return Some(WifiHitTarget::Scan);
        }
        if layout.has_list && layout.viewport.contains(x, y) {
            let row_left = layout.viewport.x + ROW_VIEWPORT_MARGIN_X;
            let row_right = layout.viewport.x + layout.viewport.width - ROW_SCROLLBAR_GUTTER;
            if x < row_left || x >= row_right {
                return None;
            }
            let content_y = y - layout.viewport.y + self.scroll.offset_y;
            if content_y >= 0.0 && content_y < layout.content_height {
                let idx = (content_y / ROW_HEIGHT) as usize;
                if idx < state.wifi.networks.len() {
                    return Some(WifiHitTarget::Network(idx));
                }
            }
        }
        None
    }

    fn render_header(
        &self,
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        state: &AppState,
        layout: &WifiLayout,
        scale: f32,
    ) {
        let colors = &state.theme.colors;
        let font = &state.theme.font;

        let title = "Wi-Fi";
        let title_size = font.size + 1.0;
        let (_, title_h) = text.measure_line(title, &font.family, title_size, true, scale);
        let title_y = (HEADER_HEIGHT - title_h) * 0.5;
        let title_max_w =
            (layout.scan_rect.x - widgets::POPUP_PADDING - HEADER_CONTROL_GAP).max(0.0);
        text.draw_text(
            pixmap,
            title,
            widgets::POPUP_PADDING,
            title_y,
            Some(title_max_w),
            &font.family,
            title_size,
            true,
            colors.fg_color(),
            scale,
        );

        let scan_enabled = state.wifi.available && state.wifi.powered;
        let scan_hovered = scan_enabled && self.hovered == Some(WifiHitTarget::Scan);
        if state.wifi.scanning && scan_enabled {
            let tint = if scan_hovered { 0.24 } else { 0.16 };
            fill_rounded_rect(
                pixmap,
                layout.scan_rect,
                widgets::ROW_RADIUS,
                colors.accent_color().with_alpha(tint),
                scale,
            );
        } else if scan_hovered {
            fill_rounded_rect(
                pixmap,
                layout.scan_rect,
                widgets::ROW_RADIUS,
                colors.hover_color(),
                scale,
            );
        }
        let scan_color = if state.wifi.scanning && scan_enabled {
            colors.accent_color()
        } else if scan_enabled {
            colors.fg_color()
        } else {
            colors.muted_color().with_alpha(0.5)
        };
        text.draw_text_centered(
            pixmap,
            ICON_SCAN,
            layout.scan_rect,
            &font.icon_family,
            font.size,
            true,
            scan_color,
            scale,
        );

        let toggle_hovered = state.wifi.available && self.hovered == Some(WifiHitTarget::Toggle);
        widgets::draw_toggle_pill(
            pixmap,
            layout.toggle_rect,
            state.wifi.powered,
            toggle_hovered,
            &state.theme,
            scale,
        );

        let divider_w = (layout.width as f32 - widgets::POPUP_PADDING * 2.0).max(0.0);
        widgets::draw_divider(
            pixmap,
            widgets::POPUP_PADDING,
            HEADER_HEIGHT,
            divider_w,
            &state.theme,
            scale,
        );
    }

    fn render_network_row(
        sub: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        net: &WifiNetwork,
        row_rect: Rect,
        hovered: bool,
        state: &AppState,
        scale: f32,
    ) {
        let colors = &state.theme.colors;
        let font = &state.theme.font;

        widgets::draw_list_row(sub, row_rect, hovered, net.connected, &state.theme, scale);

        // 4-tier ascending signal strength indicator.
        let tier = signal_tier(net.signal);
        let signal_x = row_rect.x + ROW_INNER_PAD_X;
        let max_bar_h = SIGNAL_BAR_HEIGHTS[SIGNAL_BAR_COUNT - 1];
        let baseline_y = row_rect.y + (row_rect.height + max_bar_h) * 0.5;
        let lit_color = if net.connected {
            colors.accent_color()
        } else {
            colors.fg_color()
        };
        let unlit_color = colors.muted_color().with_alpha(0.30);

        for (i, &bar_h) in SIGNAL_BAR_HEIGHTS.iter().enumerate() {
            let bx = signal_x + (i as f32) * (SIGNAL_BAR_WIDTH + SIGNAL_BAR_GAP);
            let by = baseline_y - bar_h;
            let color = if i as u8 <= tier {
                lit_color
            } else {
                unlit_color
            };
            fill_rounded_rect(
                sub,
                Rect::new(bx, by, SIGNAL_BAR_WIDTH, bar_h),
                1.0,
                color,
                scale,
            );
        }

        // Right-side badges (laid out right-to-left so SSID clips cleanly before them).
        let mut right_x = row_rect.x + row_rect.width - ROW_RIGHT_PAD_X;
        if net.connected {
            let check_rect = Rect::new(
                right_x - CHECK_SLOT_WIDTH,
                row_rect.y,
                CHECK_SLOT_WIDTH,
                row_rect.height,
            );
            text.draw_text_centered(
                sub,
                ICON_CHECK,
                check_rect,
                &font.icon_family,
                font.size - 1.0,
                true,
                colors.green_color(),
                scale,
            );
            right_x -= CHECK_SLOT_WIDTH + BADGE_GAP;
        }
        if net.security != WifiSecurity::Open {
            let lock_rect = Rect::new(
                right_x - LOCK_SLOT_WIDTH,
                row_rect.y,
                LOCK_SLOT_WIDTH,
                row_rect.height,
            );
            text.draw_text_centered(
                sub,
                ICON_LOCK,
                lock_rect,
                &font.icon_family,
                font.size - 2.0,
                true,
                colors.muted_color(),
                scale,
            );
            right_x -= LOCK_SLOT_WIDTH + BADGE_GAP;
        }

        let ssid_x = signal_x + SIGNAL_TOTAL_WIDTH + SIGNAL_SSID_GAP;
        let ssid_max_w = (right_x - ssid_x).max(0.0);
        if ssid_max_w > 4.0 {
            let (_, text_h) =
                text.measure_line(&net.ssid, &font.family, font.size, net.connected, scale);
            let text_y = row_rect.y + (row_rect.height - text_h) * 0.5;
            text.draw_text(
                sub,
                &net.ssid,
                ssid_x,
                text_y,
                Some(ssid_max_w),
                &font.family,
                font.size,
                net.connected,
                colors.fg_color(),
                scale,
            );
        }
    }
}

impl Default for WifiPopup {
    fn default() -> Self {
        Self::new()
    }
}

impl PopupView for WifiPopup {
    fn desired_size(&self, state: &AppState) -> (u32, u32) {
        let layout = compute_layout(state);
        (layout.width, layout.height)
    }

    fn on_open(&mut self, state: &AppState) -> Vec<UiAction> {
        if state.wifi.available && state.wifi.powered && !state.wifi.scanning {
            vec![UiAction::WifiScan]
        } else {
            Vec::new()
        }
    }

    fn render(
        &mut self,
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        state: &AppState,
        scale: f32,
    ) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let layout = compute_layout(state);
        self.scroll
            .set_heights(layout.content_height, layout.viewport.height);

        widgets::draw_popover_frame(pixmap, layout.width, layout.height, &state.theme, scale);
        self.render_header(pixmap, text, state, &layout, scale);

        let colors = &state.theme.colors;
        let font = &state.theme.font;

        if !state.wifi.available {
            text.draw_text_centered(
                pixmap,
                "Wi-Fi backend unavailable",
                layout.viewport,
                &font.family,
                font.size - 0.5,
                false,
                colors.muted_color(),
                scale,
            );
            return;
        }

        if !state.wifi.powered {
            text.draw_text_centered(
                pixmap,
                "Wi-Fi is turned off",
                layout.viewport,
                &font.family,
                font.size - 0.5,
                false,
                colors.muted_color(),
                scale,
            );
            return;
        }

        if let (Some(banner_rect), Some(err_msg)) = (
            layout.error_rect,
            state
                .wifi
                .last_error
                .as_deref()
                .filter(|msg| !msg.is_empty()),
        ) {
            fill_rounded_rect(
                pixmap,
                banner_rect,
                widgets::ROW_RADIUS,
                colors.red_color().with_alpha(0.14),
                scale,
            );
            stroke_rounded_rect(
                pixmap,
                banner_rect,
                widgets::ROW_RADIUS,
                1.0,
                colors.red_color().with_alpha(0.45),
                scale,
            );
            let err_size = font.size - 1.5;
            let (_, err_h) = text.measure_line(err_msg, &font.family, err_size, false, scale);
            let err_y = banner_rect.y + (banner_rect.height - err_h) * 0.5;
            text.draw_text(
                pixmap,
                err_msg,
                banner_rect.x + 8.0,
                err_y,
                Some((banner_rect.width - 16.0).max(0.0)),
                &font.family,
                err_size,
                false,
                colors.red_color(),
                scale,
            );
        }

        if state.wifi.networks.is_empty() {
            let msg = if state.wifi.scanning {
                "Scanning..."
            } else {
                "No networks found"
            };
            text.draw_text_centered(
                pixmap,
                msg,
                layout.viewport,
                &font.family,
                font.size - 0.5,
                false,
                colors.muted_color(),
                scale,
            );
            return;
        }

        let scroll_offset = self.scroll.offset_y;
        let hovered = self.hovered;
        let row_w = (layout.viewport.width - ROW_VIEWPORT_MARGIN_X - ROW_SCROLLBAR_GUTTER).max(0.0);
        let viewport_h = layout.viewport.height;
        widgets::render_scrolled_viewport(
            pixmap,
            layout.viewport,
            &self.scroll,
            &state.theme,
            scale,
            |sub| {
                for (idx, net) in state.wifi.networks.iter().enumerate() {
                    let row_top = (idx as f32) * ROW_HEIGHT - scroll_offset;
                    if row_top + ROW_HEIGHT <= 0.0 || row_top >= viewport_h {
                        continue;
                    }
                    let row_rect = Rect::new(
                        ROW_VIEWPORT_MARGIN_X,
                        row_top + ROW_VISUAL_INSET_Y,
                        row_w,
                        (ROW_HEIGHT - ROW_VISUAL_INSET_Y * 2.0).max(1.0),
                    );
                    let is_hovered = hovered == Some(WifiHitTarget::Network(idx));
                    Self::render_network_row(sub, text, net, row_rect, is_hovered, state, scale);
                }
            },
        );
    }

    fn on_pointer_move(&mut self, x: f32, y: f32, state: &AppState) -> PopupOutcome {
        self.last_pointer = Some((x, y));
        let layout = compute_layout(state);
        self.scroll
            .set_heights(layout.content_height, layout.viewport.height);

        let next = self.hit_test(&layout, x, y, state);
        let dirty = next != self.hovered;
        self.hovered = next;
        PopupOutcome {
            dirty,
            actions: Vec::new(),
        }
    }

    fn on_pointer_down(&mut self, x: f32, y: f32, button: u32, state: &AppState) -> PopupOutcome {
        if button != BTN_LEFT {
            return PopupOutcome::default();
        }
        let layout = compute_layout(state);
        self.scroll
            .set_heights(layout.content_height, layout.viewport.height);

        let actions = match self.hit_test(&layout, x, y, state) {
            Some(WifiHitTarget::Toggle) => {
                vec![UiAction::WifiSetPowered(!state.wifi.powered)]
            }
            Some(WifiHitTarget::Scan) => vec![UiAction::WifiScan],
            Some(WifiHitTarget::Network(idx)) => match state.wifi.networks.get(idx) {
                Some(net) if net.connected => vec![UiAction::WifiDisconnect],
                Some(net) => vec![UiAction::WifiConnect {
                    id: net.id.clone(),
                    ssid: net.ssid.clone(),
                    requires_password: !net.known && net.security != WifiSecurity::Open,
                }],
                None => Vec::new(),
            },
            None => Vec::new(),
        };

        PopupOutcome {
            dirty: false,
            actions,
        }
    }

    fn on_scroll(&mut self, dy: f32, state: &AppState) -> PopupOutcome {
        let layout = compute_layout(state);
        self.scroll
            .set_heights(layout.content_height, layout.viewport.height);

        let scrolled = self.scroll.scroll_by(dy);
        if scrolled {
            if let Some((px, py)) = self.last_pointer {
                self.hovered = self.hit_test(&layout, px, py, state);
            }
        }
        PopupOutcome {
            dirty: scrolled,
            actions: Vec::new(),
        }
    }

    fn on_pointer_leave(&mut self) -> PopupOutcome {
        self.last_pointer = None;
        let dirty = self.hovered.take().is_some();
        PopupOutcome {
            dirty,
            actions: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::Local;
    use smithay_client_toolkit::seat::pointer::BTN_RIGHT;
    use tiny_skia::{Color, Pixmap};

    use super::*;
    use crate::theme::Theme;

    fn sample_network(
        id: &str,
        ssid: &str,
        security: WifiSecurity,
        signal: u8,
        connected: bool,
        known: bool,
    ) -> WifiNetwork {
        WifiNetwork {
            id: id.to_owned(),
            ssid: ssid.to_owned(),
            security,
            signal,
            connected,
            known,
        }
    }

    fn base_wifi_state() -> AppState {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.wifi.available = true;
        state.wifi.powered = true;
        state
    }

    fn populated_state(count: usize) -> AppState {
        let mut state = base_wifi_state();
        state.wifi.networks = (0..count)
            .map(|i| {
                sample_network(
                    &format!("/net/{i}"),
                    &format!("Network-{i}"),
                    if i % 2 == 0 {
                        WifiSecurity::Psk
                    } else {
                        WifiSecurity::Open
                    },
                    ((i * 17) % 101) as u8,
                    i == 0,
                    i < 2,
                )
            })
            .collect();
        state
    }

    fn center(rect: Rect) -> (f32, f32) {
        (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
    }

    #[test]
    fn signal_tier_maps_boundary_values() {
        assert_eq!(signal_tier(0), 0);
        assert_eq!(signal_tier(24), 0);
        assert_eq!(signal_tier(25), 1);
        assert_eq!(signal_tier(49), 1);
        assert_eq!(signal_tier(50), 2);
        assert_eq!(signal_tier(74), 2);
        assert_eq!(signal_tier(75), 3);
        assert_eq!(signal_tier(100), 3);
    }

    #[test]
    fn on_open_emits_scan_only_when_available_powered_and_idle() {
        let mut popup = WifiPopup::new();
        let mut state = base_wifi_state();
        assert_eq!(popup.on_open(&state), vec![UiAction::WifiScan]);

        state.wifi.scanning = true;
        assert!(popup.on_open(&state).is_empty());

        state.wifi.scanning = false;
        state.wifi.powered = false;
        assert!(popup.on_open(&state).is_empty());

        state.wifi.powered = true;
        state.wifi.available = false;
        assert!(popup.on_open(&state).is_empty());
    }

    #[test]
    fn hit_testing_toggle_scan_and_scrolled_rows() {
        let state = populated_state(15);
        let layout = compute_layout(&state);
        assert_eq!(layout.width, 300);
        assert_eq!(layout.height, 400);

        let mut popup = WifiPopup::new();

        // Header toggle pill emits WifiSetPowered(!powered).
        let (tx, ty) = center(layout.toggle_rect);
        let out = popup.on_pointer_down(tx, ty, BTN_LEFT, &state);
        assert_eq!(out.actions, vec![UiAction::WifiSetPowered(false)]);

        // Right-click is ignored everywhere.
        let right = popup.on_pointer_down(tx, ty, BTN_RIGHT, &state);
        assert!(right.actions.is_empty());
        assert!(!right.dirty);

        // Header scan button emits WifiScan.
        let (sx, sy) = center(layout.scan_rect);
        let out = popup.on_pointer_down(sx, sy, BTN_LEFT, &state);
        assert_eq!(out.actions, vec![UiAction::WifiScan]);

        // Scroll down by 2 rows (68px) and click the first visible row -> Network-2.
        let scroll_out = popup.on_scroll(ROW_HEIGHT * 2.0, &state);
        assert!(scroll_out.dirty);
        assert_eq!(popup.scroll.offset_y, ROW_HEIGHT * 2.0);

        let row_x = layout.viewport.x + 40.0;
        let row_y = layout.viewport.y + ROW_HEIGHT * 0.5;
        let out = popup.on_pointer_down(row_x, row_y, BTN_LEFT, &state);
        assert_eq!(
            out.actions,
            vec![UiAction::WifiConnect {
                id: "/net/2".to_owned(),
                ssid: "Network-2".to_owned(),
                requires_password: true,
            }]
        );

        // Unavailable backend suppresses toggle and scan clicks.
        let mut unavail = state.clone();
        unavail.wifi.available = false;
        assert!(
            popup
                .on_pointer_down(tx, ty, BTN_LEFT, &unavail)
                .actions
                .is_empty()
        );
        assert!(
            popup
                .on_pointer_down(sx, sy, BTN_LEFT, &unavail)
                .actions
                .is_empty()
        );

        // Powered-off state still allows toggle click, blocks scan click.
        let mut off = state.clone();
        off.wifi.powered = false;
        assert_eq!(
            popup.on_pointer_down(tx, ty, BTN_LEFT, &off).actions,
            vec![UiAction::WifiSetPowered(true)]
        );
        assert!(
            popup
                .on_pointer_down(sx, sy, BTN_LEFT, &off)
                .actions
                .is_empty()
        );
    }

    #[test]
    fn clicking_networks_emits_expected_connect_and_disconnect_actions() {
        let mut state = base_wifi_state();
        state.wifi.networks = vec![
            sample_network("/conn", "ConnectedAP", WifiSecurity::Psk, 90, true, true),
            sample_network("/unk_psk", "SecretAP", WifiSecurity::Psk, 70, false, false),
            sample_network("/known_psk", "HomeAP", WifiSecurity::Psk, 60, false, true),
            sample_network("/open", "CafeWiFi", WifiSecurity::Open, 40, false, false),
            sample_network(
                "/ent",
                "CorpNet",
                WifiSecurity::Enterprise,
                55,
                false,
                false,
            ),
        ];
        let layout = compute_layout(&state);
        let mut popup = WifiPopup::new();
        let x = layout.viewport.x + 50.0;

        let click_row = |popup: &mut WifiPopup, idx: usize| {
            let y = layout.viewport.y + (idx as f32 + 0.5) * ROW_HEIGHT;
            popup.on_pointer_down(x, y, BTN_LEFT, &state).actions
        };

        assert_eq!(click_row(&mut popup, 0), vec![UiAction::WifiDisconnect]);
        assert_eq!(
            click_row(&mut popup, 1),
            vec![UiAction::WifiConnect {
                id: "/unk_psk".to_owned(),
                ssid: "SecretAP".to_owned(),
                requires_password: true,
            }]
        );
        assert_eq!(
            click_row(&mut popup, 2),
            vec![UiAction::WifiConnect {
                id: "/known_psk".to_owned(),
                ssid: "HomeAP".to_owned(),
                requires_password: false,
            }]
        );
        assert_eq!(
            click_row(&mut popup, 3),
            vec![UiAction::WifiConnect {
                id: "/open".to_owned(),
                ssid: "CafeWiFi".to_owned(),
                requires_password: false,
            }]
        );
        assert_eq!(
            click_row(&mut popup, 4),
            vec![UiAction::WifiConnect {
                id: "/ent".to_owned(),
                ssid: "CorpNet".to_owned(),
                requires_password: true,
            }]
        );
    }

    #[test]
    fn hover_and_scroll_suppress_redundant_dirty_flags() {
        let state = populated_state(15);
        let layout = compute_layout(&state);
        let mut popup = WifiPopup::new();

        // Moving onto row 0 dirties once; moving inside row 0 does not.
        let x = layout.viewport.x + 30.0;
        let y0 = layout.viewport.y + 8.0;
        assert!(popup.on_pointer_move(x, y0, &state).dirty);
        assert!(!popup.on_pointer_move(x + 20.0, y0 + 12.0, &state).dirty);

        // Moving to row 1 dirties again.
        let y1 = layout.viewport.y + ROW_HEIGHT + 8.0;
        assert!(popup.on_pointer_move(x, y1, &state).dirty);

        // Leaving clears hover (dirty once); leaving again is clean.
        assert!(popup.on_pointer_leave().dirty);
        assert!(!popup.on_pointer_leave().dirty);

        // Scrolling upward at top offset is a no-op.
        assert!(!popup.on_scroll(-20.0, &state).dirty);
        // Scrolling down moves and dirties; scrolling past bottom clamps and then stops dirtying.
        assert!(popup.on_scroll(50.0, &state).dirty);
        assert!(popup.on_scroll(5000.0, &state).dirty);
        assert!(!popup.on_scroll(20.0, &state).dirty);

        // Short list cannot scroll.
        let short = populated_state(2);
        let mut short_popup = WifiPopup::new();
        assert!(!short_popup.on_scroll(30.0, &short).dirty);
    }

    #[test]
    fn smoke_render_all_states_and_respects_max_height() {
        let mut text = TextRenderer::new();

        // 1. Unavailable
        let mut unavail = AppState::new(Theme::default(), Local::now());
        unavail.wifi.available = false;

        // 2. Powered off
        let mut off = AppState::new(Theme::default(), Local::now());
        off.wifi.available = true;
        off.wifi.powered = false;

        // 3. Scanning (empty)
        let mut scanning = base_wifi_state();
        scanning.wifi.scanning = true;

        // 4. Error banner (empty networks)
        let mut error_empty = base_wifi_state();
        error_empty.wifi.last_error = Some("Association failed: invalid passphrase".to_owned());

        // 5. Populated scrollable list with error banner and hovered row
        let mut populated = populated_state(16);
        populated.wifi.scanning = true;
        populated.wifi.last_error = Some("Scan throttled".to_owned());
        populated.wifi.networks[3].ssid =
            "VeryLongNetworkNameThatMustClipBeforeLockAndCheckBadges".to_owned();
        populated.wifi.networks[3].security = WifiSecurity::Enterprise;

        for (label, state) in [
            ("unavailable", &unavail),
            ("off", &off),
            ("scanning", &scanning),
            ("error_empty", &error_empty),
            ("populated", &populated),
        ] {
            let mut popup = WifiPopup::new();
            let (w, h) = popup.desired_size(state);
            assert_eq!(w, 300, "{label}: width must be 300px");
            assert!(h > 44 && h <= 400, "{label}: invalid height {h}");

            if label == "populated" {
                assert_eq!(h, 400);
                let layout = compute_layout(state);
                popup.on_scroll(ROW_HEIGHT * 3.0, state);
                popup.on_pointer_move(layout.viewport.x + 40.0, layout.viewport.y + 16.0, state);
            }

            let mut pixmap = Pixmap::new(w, h).expect("allocate pixmap");
            pixmap.fill(Color::TRANSPARENT);
            popup.render(&mut pixmap.as_mut(), &mut text, state, 1.0);
            assert!(
                pixmap.pixel(w / 2, h / 2).unwrap().alpha() > 0,
                "{label}: expected rendered popover body pixels"
            );
        }
    }
}
