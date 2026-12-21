use smithay_client_toolkit::seat::pointer::BTN_LEFT;
use tiny_skia::PixmapMut;

use crate::backends::{BluetoothDevice, BluetoothState};
use crate::render::text::TextRenderer;
use crate::render::{fill_circle, fill_rounded_rect, stroke_rounded_rect};
use crate::state::{AppState, Rect, UiAction};
use crate::theme::Theme;
use crate::ui::widgets::{
    self, MAX_POPUP_HEIGHT, POPUP_PADDING, ROW_RADIUS, ScrollState, TOGGLE_HEIGHT, TOGGLE_WIDTH,
};
use crate::ui::{PopupOutcome, PopupView};

const POPUP_WIDTH: u32 = 300;
const HEADER_HEIGHT: f32 = 44.0;
const BORDER_WIDTH: f32 = 1.0;
const SCAN_BUTTON_SIZE: f32 = 26.0;
const HEADER_CONTROL_GAP: f32 = 8.0;

const BODY_PAD_TOP: f32 = 8.0;
const BODY_PAD_BOTTOM: f32 = 10.0;
const ERROR_BANNER_HEIGHT: f32 = 30.0;
const ERROR_BANNER_GAP: f32 = 8.0;
const ERROR_BANNER_PAD_X: f32 = 8.0;
const SECTION_LABEL_HEIGHT: f32 = 22.0;
const SECTION_GAP: f32 = 10.0;
const EMPTY_MESSAGE_HEIGHT: f32 = 28.0;
const PAIRED_ROW_HEIGHT: f32 = 36.0;
const DISCOVERED_ROW_HEIGHT: f32 = 34.0;
const ROW_GAP: f32 = 2.0;
const ROW_PAD_X: f32 = 10.0;
const STATUS_DOT_RADIUS: f32 = 3.5;
const STATUS_DOT_OFFSET_X: f32 = 12.0;
const STATUS_DOT_GAP: f32 = 8.0;
const NAME_BADGE_GAP: f32 = 8.0;
const BADGE_HEIGHT: f32 = 20.0;
const BADGE_PAD_X: f32 = 7.0;
const BADGE_RADIUS: f32 = 6.0;

/// Font Awesome 6 Free (Solid) rotate/radar icon for discovery toggle.
const ICON_SCAN: &str = "\u{f2f1}";

#[derive(Debug, Clone, PartialEq, Eq)]
enum BtHitTarget {
    ScanButton,
    PowerToggle,
    PairedRow(String),
    DiscoveredRow(String),
}

#[derive(Debug, Clone, Copy)]
enum BodyItem {
    ErrorBanner(Rect),
    StatusMessage { rect: Rect, text: &'static str },
    SectionLabel { rect: Rect, text: &'static str },
    PairedRow { rect: Rect, index: usize },
    DiscoveredRow { rect: Rect, index: usize },
}

struct BtLayout {
    popup_height: u32,
    scan_rect: Rect,
    toggle_rect: Rect,
    viewport: Rect,
    content_height: f32,
    items: Vec<BodyItem>,
}

fn compute_layout(bt: &BluetoothState) -> BtLayout {
    let popup_w = POPUP_WIDTH as f32;
    let content_w = popup_w - POPUP_PADDING * 2.0;

    let toggle_rect = Rect::new(
        popup_w - POPUP_PADDING - TOGGLE_WIDTH,
        (HEADER_HEIGHT - TOGGLE_HEIGHT) * 0.5,
        TOGGLE_WIDTH,
        TOGGLE_HEIGHT,
    );
    let scan_rect = Rect::new(
        toggle_rect.x - HEADER_CONTROL_GAP - SCAN_BUTTON_SIZE,
        (HEADER_HEIGHT - SCAN_BUTTON_SIZE) * 0.5,
        SCAN_BUTTON_SIZE,
        SCAN_BUTTON_SIZE,
    );

    let mut items = Vec::new();
    let mut y = BODY_PAD_TOP;

    if bt.last_error.is_some() {
        items.push(BodyItem::ErrorBanner(Rect::new(
            POPUP_PADDING,
            y,
            content_w,
            ERROR_BANNER_HEIGHT,
        )));
        y += ERROR_BANNER_HEIGHT + ERROR_BANNER_GAP;
    }

    if !bt.available {
        items.push(BodyItem::StatusMessage {
            rect: Rect::new(POPUP_PADDING, y, content_w, EMPTY_MESSAGE_HEIGHT),
            text: "Bluetooth unavailable",
        });
        y += EMPTY_MESSAGE_HEIGHT;
    } else if !bt.powered {
        items.push(BodyItem::StatusMessage {
            rect: Rect::new(POPUP_PADDING, y, content_w, EMPTY_MESSAGE_HEIGHT),
            text: "Bluetooth is turned off",
        });
        y += EMPTY_MESSAGE_HEIGHT;
    } else {
        items.push(BodyItem::SectionLabel {
            rect: Rect::new(POPUP_PADDING, y, content_w, SECTION_LABEL_HEIGHT),
            text: "Paired",
        });
        y += SECTION_LABEL_HEIGHT;

        if bt.paired.is_empty() {
            items.push(BodyItem::StatusMessage {
                rect: Rect::new(POPUP_PADDING, y, content_w, EMPTY_MESSAGE_HEIGHT),
                text: "No paired devices",
            });
            y += EMPTY_MESSAGE_HEIGHT;
        } else {
            for idx in 0..bt.paired.len() {
                if idx > 0 {
                    y += ROW_GAP;
                }
                items.push(BodyItem::PairedRow {
                    rect: Rect::new(POPUP_PADDING, y, content_w, PAIRED_ROW_HEIGHT),
                    index: idx,
                });
                y += PAIRED_ROW_HEIGHT;
            }
        }

        if bt.discovering || !bt.discovered.is_empty() {
            y += SECTION_GAP;
            let section_text = if bt.discovering && bt.discovered.is_empty() {
                "Scanning..."
            } else {
                "Available"
            };
            items.push(BodyItem::SectionLabel {
                rect: Rect::new(POPUP_PADDING, y, content_w, SECTION_LABEL_HEIGHT),
                text: section_text,
            });
            y += SECTION_LABEL_HEIGHT;

            for idx in 0..bt.discovered.len() {
                if idx > 0 {
                    y += ROW_GAP;
                }
                items.push(BodyItem::DiscoveredRow {
                    rect: Rect::new(POPUP_PADDING, y, content_w, DISCOVERED_ROW_HEIGHT),
                    index: idx,
                });
                y += DISCOVERED_ROW_HEIGHT;
            }
        }
    }

    y += BODY_PAD_BOTTOM;
    let content_height = y;
    let raw_height = (HEADER_HEIGHT + content_height + BORDER_WIDTH).ceil() as u32;
    let popup_height = raw_height.clamp(HEADER_HEIGHT as u32 + 1, MAX_POPUP_HEIGHT);
    let viewport_h = (popup_height as f32 - HEADER_HEIGHT - BORDER_WIDTH).max(0.0);
    let viewport = Rect::new(
        BORDER_WIDTH,
        HEADER_HEIGHT,
        popup_w - BORDER_WIDTH * 2.0,
        viewport_h,
    );

    BtLayout {
        popup_height,
        scan_rect,
        toggle_rect,
        viewport,
        content_height,
        items,
    }
}

/// Native CPU-rendered Bluetooth popover with discovery toggle, paired battery badges,
/// one-click pair + connect, and automatic `StopDiscovery` cleanup on close.
pub struct BluetoothPopup {
    scroll: ScrollState,
    hovered: Option<BtHitTarget>,
    discovery_active: bool,
    last_seen_discovering: Option<bool>,
}

impl BluetoothPopup {
    pub fn new() -> Self {
        Self {
            scroll: ScrollState::new(0.0),
            hovered: None,
            discovery_active: false,
            last_seen_discovering: None,
        }
    }

    /// Synchronizes internal discovery tracking from backend state without clobbering an
    /// optimistic click update until `state.bluetooth.discovering` actually changes.
    fn sync_discovery(&mut self, state: &AppState) {
        let discovering = state.bluetooth.discovering;
        if self.last_seen_discovering != Some(discovering) {
            self.last_seen_discovering = Some(discovering);
            self.discovery_active = discovering;
        }
    }

    fn hit_test(
        &self,
        layout: &BtLayout,
        bt: &BluetoothState,
        x: f32,
        y: f32,
    ) -> Option<BtHitTarget> {
        if bt.available && layout.toggle_rect.contains(x, y) {
            return Some(BtHitTarget::PowerToggle);
        }
        if bt.available && bt.powered && layout.scan_rect.contains(x, y) {
            return Some(BtHitTarget::ScanButton);
        }
        if !layout.viewport.contains(x, y) {
            return None;
        }

        let content_y = (y - layout.viewport.y) + self.scroll.offset_y;
        for item in &layout.items {
            match *item {
                BodyItem::PairedRow { rect, index } if rect.contains(x, content_y) => {
                    return bt
                        .paired
                        .get(index)
                        .map(|dev| BtHitTarget::PairedRow(dev.path.clone()));
                }
                BodyItem::DiscoveredRow { rect, index } if rect.contains(x, content_y) => {
                    return bt
                        .discovered
                        .get(index)
                        .map(|dev| BtHitTarget::DiscoveredRow(dev.path.clone()));
                }
                _ => {}
            }
        }
        None
    }

    fn draw_header(
        &self,
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        layout: &BtLayout,
        bt: &BluetoothState,
        theme: &Theme,
        scale: f32,
    ) {
        let colors = &theme.colors;
        let font = &theme.font;

        let title_max_w = (layout.scan_rect.x - POPUP_PADDING - HEADER_CONTROL_GAP).max(0.0);
        let title_size = font.size + 1.0;
        let (_, title_h) = text.measure_line("Bluetooth", &font.family, title_size, true, scale);
        let title_y = ((HEADER_HEIGHT - title_h) * 0.5).max(0.0);
        text.draw_text(
            pixmap,
            "Bluetooth",
            POPUP_PADDING,
            title_y,
            Some(title_max_w),
            &font.family,
            title_size,
            true,
            colors.fg_color(),
            scale,
        );

        let scan_enabled = bt.available && bt.powered;
        let scan_hovered = scan_enabled && self.hovered == Some(BtHitTarget::ScanButton);
        if bt.discovering {
            let bg_alpha = if scan_hovered { 0.28 } else { 0.18 };
            fill_rounded_rect(
                pixmap,
                layout.scan_rect,
                ROW_RADIUS,
                colors.accent_color().with_alpha(bg_alpha),
                scale,
            );
            stroke_rounded_rect(
                pixmap,
                layout.scan_rect,
                ROW_RADIUS,
                1.0,
                colors.accent_color().with_alpha(0.55),
                scale,
            );
        } else if scan_hovered {
            fill_rounded_rect(
                pixmap,
                layout.scan_rect,
                ROW_RADIUS,
                colors.hover_color(),
                scale,
            );
        }
        let scan_icon_color = if !scan_enabled {
            colors.muted_color().with_alpha(0.45)
        } else if bt.discovering {
            colors.accent_color()
        } else if scan_hovered {
            colors.fg_color()
        } else {
            colors.muted_color()
        };
        text.draw_text_centered(
            pixmap,
            ICON_SCAN,
            layout.scan_rect,
            &font.icon_family,
            font.size,
            true,
            scan_icon_color,
            scale,
        );

        let toggle_hovered = bt.available && self.hovered == Some(BtHitTarget::PowerToggle);
        widgets::draw_toggle_pill(
            pixmap,
            layout.toggle_rect,
            bt.available && bt.powered,
            toggle_hovered,
            theme,
            scale,
        );

        widgets::draw_divider(
            pixmap,
            BORDER_WIDTH,
            HEADER_HEIGHT - 1.0,
            POPUP_WIDTH as f32 - BORDER_WIDTH * 2.0,
            theme,
            scale,
        );
    }

    fn draw_paired_row(
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        draw_rect: Rect,
        dev: &BluetoothDevice,
        hovered: bool,
        theme: &Theme,
        scale: f32,
    ) {
        let colors = &theme.colors;
        let font = &theme.font;

        widgets::draw_list_row(pixmap, draw_rect, hovered, dev.connected, theme, scale);

        let dot_cx = draw_rect.x + STATUS_DOT_OFFSET_X;
        let dot_cy = draw_rect.y + draw_rect.height * 0.5;
        let dot_color = if dev.connected {
            colors.green_color()
        } else {
            colors.muted_color()
        };
        fill_circle(pixmap, dot_cx, dot_cy, STATUS_DOT_RADIUS, dot_color, scale);

        let right_edge = draw_rect.x + draw_rect.width - ROW_PAD_X;
        let name_right = if dev.connecting {
            let label = "Connecting...";
            let size = font.size - 1.5;
            let (bw, bh) = text.measure_line(label, &font.family, size, false, scale);
            let bx = right_edge - bw;
            let by = draw_rect.y + ((draw_rect.height - bh) * 0.5).max(0.0);
            text.draw_text(
                pixmap,
                label,
                bx,
                by,
                Some(bw.max(0.0)),
                &font.family,
                size,
                false,
                colors.accent_color(),
                scale,
            );
            bx - NAME_BADGE_GAP
        } else if let Some(pct) = dev.battery_percent {
            let pct = pct.min(100);
            let label = format!("{pct}%");
            let size = font.size - 2.0;
            let (tw, _) = text.measure_line(&label, &font.family, size, false, scale);
            let badge_w = tw + BADGE_PAD_X * 2.0;
            let badge_rect = Rect::new(
                right_edge - badge_w,
                draw_rect.y + (draw_rect.height - BADGE_HEIGHT) * 0.5,
                badge_w,
                BADGE_HEIGHT,
            );
            fill_rounded_rect(
                pixmap,
                badge_rect,
                BADGE_RADIUS,
                colors.border_color().with_alpha(0.75),
                scale,
            );
            let badge_fg = if pct <= 10 {
                colors.red_color()
            } else if pct <= 20 {
                colors.amber_color()
            } else {
                colors.muted_color()
            };
            text.draw_text_centered(
                pixmap,
                &label,
                badge_rect,
                &font.family,
                size,
                false,
                badge_fg,
                scale,
            );
            badge_rect.x - NAME_BADGE_GAP
        } else {
            right_edge
        };

        let name = device_display_name(dev);
        let name_x = dot_cx + STATUS_DOT_RADIUS + STATUS_DOT_GAP;
        let max_name_w = name_right - name_x;
        if max_name_w > 0.0 {
            let (_, nh) = text.measure_line(name, &font.family, font.size, dev.connected, scale);
            let name_y = draw_rect.y + ((draw_rect.height - nh) * 0.5).max(0.0);
            text.draw_text(
                pixmap,
                name,
                name_x,
                name_y,
                Some(max_name_w),
                &font.family,
                font.size,
                dev.connected,
                colors.fg_color(),
                scale,
            );
        }
    }

    fn draw_discovered_row(
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        draw_rect: Rect,
        dev: &BluetoothDevice,
        hovered: bool,
        theme: &Theme,
        scale: f32,
    ) {
        let colors = &theme.colors;
        let font = &theme.font;

        widgets::draw_list_row(pixmap, draw_rect, hovered, false, theme, scale);

        let badge_label = "Pair";
        let badge_size = font.size - 2.0;
        let (tw, _) = text.measure_line(badge_label, &font.family, badge_size, true, scale);
        let badge_w = tw + BADGE_PAD_X * 2.0;
        let badge_rect = Rect::new(
            draw_rect.x + draw_rect.width - ROW_PAD_X - badge_w,
            draw_rect.y + (draw_rect.height - BADGE_HEIGHT) * 0.5,
            badge_w,
            BADGE_HEIGHT,
        );
        let badge_bg_alpha = if hovered { 0.24 } else { 0.14 };
        fill_rounded_rect(
            pixmap,
            badge_rect,
            BADGE_RADIUS,
            colors.accent_color().with_alpha(badge_bg_alpha),
            scale,
        );
        if hovered {
            stroke_rounded_rect(
                pixmap,
                badge_rect,
                BADGE_RADIUS,
                1.0,
                colors.accent_color().with_alpha(0.4),
                scale,
            );
        }
        text.draw_text_centered(
            pixmap,
            badge_label,
            badge_rect,
            &font.family,
            badge_size,
            true,
            colors.accent_color(),
            scale,
        );

        let name = device_display_name(dev);
        let name_x = draw_rect.x + ROW_PAD_X;
        let max_name_w = badge_rect.x - NAME_BADGE_GAP - name_x;
        if max_name_w > 0.0 {
            let (_, nh) = text.measure_line(name, &font.family, font.size, false, scale);
            let name_y = draw_rect.y + ((draw_rect.height - nh) * 0.5).max(0.0);
            text.draw_text(
                pixmap,
                name,
                name_x,
                name_y,
                Some(max_name_w),
                &font.family,
                font.size,
                false,
                colors.fg_color(),
                scale,
            );
        }
    }
}

impl Default for BluetoothPopup {
    fn default() -> Self {
        Self::new()
    }
}

fn device_display_name(dev: &BluetoothDevice) -> &str {
    if dev.name.is_empty() {
        &dev.address
    } else {
        &dev.name
    }
}

fn to_viewport_rect(rect: Rect, viewport_x: f32, scroll_offset: f32) -> Rect {
    Rect::new(
        rect.x - viewport_x,
        rect.y - scroll_offset,
        rect.width,
        rect.height,
    )
}

fn is_visible(rect: Rect, viewport_height: f32) -> bool {
    rect.y + rect.height > 0.0 && rect.y < viewport_height
}

impl PopupView for BluetoothPopup {
    fn desired_size(&self, state: &AppState) -> (u32, u32) {
        let layout = compute_layout(&state.bluetooth);
        (POPUP_WIDTH, layout.popup_height)
    }

    fn render(
        &mut self,
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        state: &AppState,
        scale: f32,
    ) {
        let scale = if scale.is_finite() {
            scale.max(0.5)
        } else {
            1.0
        };
        self.sync_discovery(state);

        let bt = &state.bluetooth;
        let theme = &state.theme;
        let colors = &theme.colors;
        let font = &theme.font;
        let layout = compute_layout(bt);
        self.scroll
            .set_heights(layout.content_height, layout.viewport.height);

        widgets::draw_popover_frame(pixmap, POPUP_WIDTH, layout.popup_height, theme, scale);
        self.draw_header(pixmap, text, &layout, bt, theme, scale);

        let offset_y = self.scroll.offset_y;
        let viewport_x = layout.viewport.x;
        let viewport_h = layout.viewport.height;

        widgets::render_scrolled_viewport(
            pixmap,
            layout.viewport,
            &self.scroll,
            theme,
            scale,
            |sub| {
                for item in &layout.items {
                    match *item {
                        BodyItem::ErrorBanner(rect) => {
                            let draw_rect = to_viewport_rect(rect, viewport_x, offset_y);
                            if !is_visible(draw_rect, viewport_h) {
                                continue;
                            }
                            if let Some(err) = bt.last_error.as_deref() {
                                fill_rounded_rect(
                                    sub,
                                    draw_rect,
                                    ROW_RADIUS,
                                    colors.red_color().with_alpha(0.14),
                                    scale,
                                );
                                stroke_rounded_rect(
                                    sub,
                                    draw_rect,
                                    ROW_RADIUS,
                                    1.0,
                                    colors.red_color().with_alpha(0.45),
                                    scale,
                                );
                                let size = font.size - 1.5;
                                let (_, th) =
                                    text.measure_line(err, &font.family, size, false, scale);
                                let text_y = draw_rect.y + ((draw_rect.height - th) * 0.5).max(0.0);
                                let max_w = (draw_rect.width - ERROR_BANNER_PAD_X * 2.0).max(0.0);
                                if max_w > 0.0 {
                                    text.draw_text(
                                        sub,
                                        err,
                                        draw_rect.x + ERROR_BANNER_PAD_X,
                                        text_y,
                                        Some(max_w),
                                        &font.family,
                                        size,
                                        false,
                                        colors.red_color(),
                                        scale,
                                    );
                                }
                            }
                        }
                        BodyItem::StatusMessage { rect, text: msg } => {
                            let draw_rect = to_viewport_rect(rect, viewport_x, offset_y);
                            if !is_visible(draw_rect, viewport_h) {
                                continue;
                            }
                            let size = font.size - 0.5;
                            let (_, th) = text.measure_line(msg, &font.family, size, false, scale);
                            let text_y = draw_rect.y + ((draw_rect.height - th) * 0.5).max(0.0);
                            text.draw_text(
                                sub,
                                msg,
                                draw_rect.x + 4.0,
                                text_y,
                                Some((draw_rect.width - 8.0).max(0.0)),
                                &font.family,
                                size,
                                false,
                                colors.muted_color(),
                                scale,
                            );
                        }
                        BodyItem::SectionLabel { rect, text: label } => {
                            let draw_rect = to_viewport_rect(rect, viewport_x, offset_y);
                            if !is_visible(draw_rect, viewport_h) {
                                continue;
                            }
                            let size = font.size - 1.5;
                            let (_, th) = text.measure_line(label, &font.family, size, true, scale);
                            let text_y = draw_rect.y + ((draw_rect.height - th) * 0.5).max(0.0);
                            text.draw_text(
                                sub,
                                label,
                                draw_rect.x + 4.0,
                                text_y,
                                Some((draw_rect.width - 8.0).max(0.0)),
                                &font.family,
                                size,
                                true,
                                colors.muted_color(),
                                scale,
                            );
                        }
                        BodyItem::PairedRow { rect, index } => {
                            let draw_rect = to_viewport_rect(rect, viewport_x, offset_y);
                            if !is_visible(draw_rect, viewport_h) {
                                continue;
                            }
                            if let Some(dev) = bt.paired.get(index) {
                                let hovered = matches!(
                                    self.hovered.as_ref(),
                                    Some(BtHitTarget::PairedRow(path)) if path == &dev.path
                                );
                                Self::draw_paired_row(
                                    sub, text, draw_rect, dev, hovered, theme, scale,
                                );
                            }
                        }
                        BodyItem::DiscoveredRow { rect, index } => {
                            let draw_rect = to_viewport_rect(rect, viewport_x, offset_y);
                            if !is_visible(draw_rect, viewport_h) {
                                continue;
                            }
                            if let Some(dev) = bt.discovered.get(index) {
                                let hovered = matches!(
                                    self.hovered.as_ref(),
                                    Some(BtHitTarget::DiscoveredRow(path)) if path == &dev.path
                                );
                                Self::draw_discovered_row(
                                    sub, text, draw_rect, dev, hovered, theme, scale,
                                );
                            }
                        }
                    }
                }
            },
        );
    }

    fn on_pointer_move(&mut self, x: f32, y: f32, state: &AppState) -> PopupOutcome {
        self.sync_discovery(state);
        let layout = compute_layout(&state.bluetooth);
        let scroll_dirty = self
            .scroll
            .set_heights(layout.content_height, layout.viewport.height);
        let next = self.hit_test(&layout, &state.bluetooth, x, y);
        let hover_dirty = next != self.hovered;
        self.hovered = next;
        PopupOutcome {
            dirty: scroll_dirty || hover_dirty,
            actions: Vec::new(),
        }
    }

    fn on_pointer_down(&mut self, x: f32, y: f32, button: u32, state: &AppState) -> PopupOutcome {
        self.sync_discovery(state);
        if button != BTN_LEFT {
            return PopupOutcome::default();
        }
        let bt = &state.bluetooth;
        let layout = compute_layout(bt);
        let scroll_dirty = self
            .scroll
            .set_heights(layout.content_height, layout.viewport.height);

        let actions = match self.hit_test(&layout, bt, x, y) {
            Some(BtHitTarget::PowerToggle) if bt.available => {
                let next = !bt.powered;
                if !next {
                    self.discovery_active = false;
                }
                vec![UiAction::BtSetPowered(next)]
            }
            Some(BtHitTarget::ScanButton) if bt.available && bt.powered => {
                let next = !bt.discovering;
                self.discovery_active = next;
                vec![UiAction::BtSetDiscovery(next)]
            }
            Some(BtHitTarget::PairedRow(path)) => {
                match bt.paired.iter().find(|dev| dev.path == path) {
                    Some(dev) if dev.connecting => Vec::new(),
                    Some(dev) if dev.connected => vec![UiAction::BtDisconnect(dev.path.clone())],
                    Some(dev) => vec![UiAction::BtConnect(dev.path.clone())],
                    None => Vec::new(),
                }
            }
            Some(BtHitTarget::DiscoveredRow(path)) => vec![UiAction::BtPairAndConnect(path)],
            _ => Vec::new(),
        };

        PopupOutcome {
            dirty: scroll_dirty,
            actions,
        }
    }

    fn on_pointer_up(&mut self, _x: f32, _y: f32, _button: u32, state: &AppState) -> PopupOutcome {
        self.sync_discovery(state);
        PopupOutcome::default()
    }

    fn on_scroll(&mut self, dy: f32, state: &AppState) -> PopupOutcome {
        self.sync_discovery(state);
        let layout = compute_layout(&state.bluetooth);
        let clamped_changed = self
            .scroll
            .set_heights(layout.content_height, layout.viewport.height);
        let scrolled = self.scroll.scroll_by(dy);
        PopupOutcome {
            dirty: clamped_changed || scrolled,
            actions: Vec::new(),
        }
    }

    fn on_pointer_leave(&mut self) -> PopupOutcome {
        let dirty = self.hovered.take().is_some();
        PopupOutcome {
            dirty,
            actions: Vec::new(),
        }
    }

    fn on_open(&mut self, state: &AppState) -> Vec<UiAction> {
        self.hovered = None;
        self.scroll.offset_y = 0.0;
        let layout = compute_layout(&state.bluetooth);
        self.scroll
            .set_heights(layout.content_height, layout.viewport.height);
        self.last_seen_discovering = Some(state.bluetooth.discovering);
        self.discovery_active = state.bluetooth.discovering;
        Vec::new()
    }

    fn on_close(&mut self) -> Vec<UiAction> {
        self.hovered = None;
        let was_active = std::mem::take(&mut self.discovery_active);
        self.last_seen_discovering = None;
        if was_active {
            vec![UiAction::BtSetDiscovery(false)]
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::Local;
    use smithay_client_toolkit::seat::pointer::BTN_RIGHT;
    use tiny_skia::{Color, Pixmap};

    use super::*;

    fn device(
        path: &str,
        name: &str,
        paired: bool,
        connected: bool,
        connecting: bool,
        battery_percent: Option<u8>,
    ) -> BluetoothDevice {
        BluetoothDevice {
            path: path.to_owned(),
            address: "AA:BB:CC:DD:EE:FF".to_owned(),
            name: name.to_owned(),
            icon: None,
            paired,
            connected,
            connecting,
            battery_percent,
            rssi: Some(-55),
        }
    }

    fn base_state() -> AppState {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.bluetooth.available = true;
        state.bluetooth.powered = true;
        state
    }

    fn rect_center(rect: Rect) -> (f32, f32) {
        (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
    }

    fn popup_coords(layout: &BtLayout, item_rect: Rect, scroll_offset: f32) -> (f32, f32) {
        let (cx, cy) = rect_center(item_rect);
        (cx, layout.viewport.y + cy - scroll_offset)
    }

    fn find_paired_rect(layout: &BtLayout, index: usize) -> Rect {
        layout
            .items
            .iter()
            .find_map(|item| match *item {
                BodyItem::PairedRow { rect, index: i } if i == index => Some(rect),
                _ => None,
            })
            .expect("paired row rect should exist")
    }

    fn find_discovered_rect(layout: &BtLayout, index: usize) -> Rect {
        layout
            .items
            .iter()
            .find_map(|item| match *item {
                BodyItem::DiscoveredRow { rect, index: i } if i == index => Some(rect),
                _ => None,
            })
            .expect("discovered row rect should exist")
    }

    #[test]
    fn on_close_emits_stop_discovery_only_when_discovery_active() {
        let mut state = base_state();
        let mut popup = BluetoothPopup::new();

        assert!(popup.on_open(&state).is_empty());
        assert!(popup.on_close().is_empty());

        state.bluetooth.discovering = true;
        assert!(popup.on_open(&state).is_empty());
        assert_eq!(popup.on_close(), vec![UiAction::BtSetDiscovery(false)]);
        // Calling on_close() again must not re-emit because flag was cleared.
        assert!(popup.on_close().is_empty());

        // External transition false -> true observed via pointer move.
        state.bluetooth.discovering = false;
        popup.on_open(&state);
        state.bluetooth.discovering = true;
        popup.on_pointer_move(10.0, 10.0, &state);
        assert_eq!(popup.on_close(), vec![UiAction::BtSetDiscovery(false)]);

        // Optimistic start discovery survives pointer motion before backend replies.
        state.bluetooth.discovering = false;
        popup.on_open(&state);
        let layout = compute_layout(&state.bluetooth);
        let (sx, sy) = rect_center(layout.scan_rect);
        let outcome = popup.on_pointer_down(sx, sy, BTN_LEFT, &state);
        assert_eq!(outcome.actions, vec![UiAction::BtSetDiscovery(true)]);
        popup.on_pointer_move(10.0, 10.0, &state);
        assert_eq!(popup.on_close(), vec![UiAction::BtSetDiscovery(false)]);

        // Optimistic power off clears discovery_active.
        state.bluetooth.discovering = true;
        popup.on_open(&state);
        let (tx, ty) = rect_center(layout.toggle_rect);
        let outcome = popup.on_pointer_down(tx, ty, BTN_LEFT, &state);
        assert_eq!(outcome.actions, vec![UiAction::BtSetPowered(false)]);
        assert!(popup.on_close().is_empty());
    }

    #[test]
    fn clicking_rows_dispatches_expected_bluetooth_actions() {
        let mut state = base_state();
        state.bluetooth.paired = vec![
            device("/dev/connected", "Headphones", true, true, false, Some(85)),
            device("/dev/disconnected", "Keyboard", true, false, false, None),
            device("/dev/connecting", "Earbuds", true, false, true, None),
        ];
        state.bluetooth.discovered = vec![device(
            "/dev/new_speaker",
            "Mini Speaker",
            false,
            false,
            false,
            None,
        )];

        let mut popup = BluetoothPopup::new();
        popup.on_open(&state);
        let layout = compute_layout(&state.bluetooth);

        let (x, y) = popup_coords(&layout, find_paired_rect(&layout, 0), 0.0);
        assert_eq!(
            popup.on_pointer_down(x, y, BTN_LEFT, &state).actions,
            vec![UiAction::BtDisconnect("/dev/connected".into())]
        );
        // Right-click must be ignored.
        assert!(
            popup
                .on_pointer_down(x, y, BTN_RIGHT, &state)
                .actions
                .is_empty()
        );

        let (x, y) = popup_coords(&layout, find_paired_rect(&layout, 1), 0.0);
        assert_eq!(
            popup.on_pointer_down(x, y, BTN_LEFT, &state).actions,
            vec![UiAction::BtConnect("/dev/disconnected".into())]
        );

        let (x, y) = popup_coords(&layout, find_paired_rect(&layout, 2), 0.0);
        assert!(
            popup
                .on_pointer_down(x, y, BTN_LEFT, &state)
                .actions
                .is_empty()
        );

        let (x, y) = popup_coords(&layout, find_discovered_rect(&layout, 0), 0.0);
        assert_eq!(
            popup.on_pointer_down(x, y, BTN_LEFT, &state).actions,
            vec![UiAction::BtPairAndConnect("/dev/new_speaker".into())]
        );
    }

    #[test]
    fn clicking_header_controls_emits_discovery_and_power_actions() {
        let mut state = base_state();
        let mut popup = BluetoothPopup::new();
        let layout = compute_layout(&state.bluetooth);
        let (sx, sy) = rect_center(layout.scan_rect);
        let (tx, ty) = rect_center(layout.toggle_rect);

        assert_eq!(
            popup.on_pointer_down(sx, sy, BTN_LEFT, &state).actions,
            vec![UiAction::BtSetDiscovery(true)]
        );
        assert_eq!(
            popup.on_pointer_down(tx, ty, BTN_LEFT, &state).actions,
            vec![UiAction::BtSetPowered(false)]
        );

        state.bluetooth.discovering = true;
        assert_eq!(
            popup.on_pointer_down(sx, sy, BTN_LEFT, &state).actions,
            vec![UiAction::BtSetDiscovery(false)]
        );

        // When powered off, toggle still works while scan button is inert.
        state.bluetooth.powered = false;
        state.bluetooth.discovering = false;
        assert!(
            popup
                .on_pointer_down(sx, sy, BTN_LEFT, &state)
                .actions
                .is_empty()
        );
        assert_eq!(
            popup.on_pointer_down(tx, ty, BTN_LEFT, &state).actions,
            vec![UiAction::BtSetPowered(true)]
        );

        // When unavailable, both controls are inert.
        state.bluetooth.available = false;
        assert!(
            popup
                .on_pointer_down(sx, sy, BTN_LEFT, &state)
                .actions
                .is_empty()
        );
        assert!(
            popup
                .on_pointer_down(tx, ty, BTN_LEFT, &state)
                .actions
                .is_empty()
        );
    }

    #[test]
    fn hover_and_scroll_suppress_redundant_dirty_flags() {
        let mut state = base_state();
        state.bluetooth.paired = vec![
            device("/dev/1", "One", true, true, false, Some(90)),
            device("/dev/2", "Two", true, false, false, None),
        ];

        let mut popup = BluetoothPopup::new();
        popup.on_open(&state);
        let layout = compute_layout(&state.bluetooth);
        let row0 = find_paired_rect(&layout, 0);
        let row1 = find_paired_rect(&layout, 1);

        let (x0, y0) = popup_coords(&layout, row0, 0.0);
        assert!(popup.on_pointer_move(x0, y0, &state).dirty);
        // Moving within the same row must NOT dirty the popup.
        assert!(!popup.on_pointer_move(x0 + 8.0, y0 + 2.0, &state).dirty);

        // Moving to another row dirties once.
        let (x1, y1) = popup_coords(&layout, row1, 0.0);
        assert!(popup.on_pointer_move(x1, y1, &state).dirty);
        assert!(!popup.on_pointer_move(x1 - 5.0, y1 - 1.0, &state).dirty);

        // Leaving clears hover once.
        assert!(popup.on_pointer_leave().dirty);
        assert!(!popup.on_pointer_leave().dirty);

        // Non-overflowing content ignores scroll.
        assert!(!popup.on_scroll(24.0, &state).dirty);
        assert!(!popup.on_scroll(-24.0, &state).dirty);
    }

    #[test]
    fn smoke_render_covers_all_states_and_scrolling() {
        let mut text = TextRenderer::new();
        let mut popup = BluetoothPopup::new();

        // 1. Unavailable
        let mut state = AppState::new(Theme::default(), Local::now());
        state.bluetooth.available = false;
        let (w, h) = popup.desired_size(&state);
        assert_eq!(w, 300);
        assert!(h <= MAX_POPUP_HEIGHT);
        let mut pixmap = Pixmap::new(w, h).unwrap();
        pixmap.fill(Color::TRANSPARENT);
        popup.render(&mut pixmap.as_mut(), &mut text, &state, 1.0);
        assert!(pixmap.pixel(w / 2, h / 2).unwrap().alpha() > 0);

        // 2. Turned off with error banner
        state.bluetooth.available = true;
        state.bluetooth.powered = false;
        state.bluetooth.last_error = Some("org.bluez.Error.Failed: Adapter blocked".into());
        let (w, h) = popup.desired_size(&state);
        let mut pixmap = Pixmap::new(w, h).unwrap();
        pixmap.fill(Color::TRANSPARENT);
        popup.render(&mut pixmap.as_mut(), &mut text, &state, 1.0);

        // 3. Paired (battery %, connecting) + many discovered rows causing scrolling
        state.bluetooth.powered = true;
        state.bluetooth.discovering = true;
        state.bluetooth.paired = vec![
            device(
                "/dev/p1",
                "Sony WH-1000XM5 Extra Long Device Name For Clipping",
                true,
                true,
                false,
                Some(85),
            ),
            device("/dev/p2", "Keychron K3", true, false, true, None),
            device("/dev/p3", "Magic Mouse", true, false, false, Some(15)),
        ];
        state.bluetooth.discovered = (0..12)
            .map(|i| {
                device(
                    &format!("/dev/d{i}"),
                    &format!("Nearby Device {i}"),
                    false,
                    false,
                    false,
                    None,
                )
            })
            .collect();

        let (w, h) = popup.desired_size(&state);
        assert_eq!(w, 300);
        assert_eq!(h, MAX_POPUP_HEIGHT);
        assert!(popup.on_scroll(60.0, &state).dirty);
        assert!(popup.scroll.offset_y > 0.0);

        // Verify clicking after scroll dispatches the expected shifted discovered row.
        let layout = compute_layout(&state.bluetooth);
        let d2 = find_discovered_rect(&layout, 2);
        let (dx, dy) = popup_coords(&layout, d2, popup.scroll.offset_y);
        assert!(layout.viewport.contains(dx, dy));
        assert_eq!(
            popup.on_pointer_down(dx, dy, BTN_LEFT, &state).actions,
            vec![UiAction::BtPairAndConnect("/dev/d2".into())]
        );

        let mut pixmap = Pixmap::new(w * 2, h * 2).unwrap();
        pixmap.fill(Color::TRANSPARENT);
        popup.render(&mut pixmap.as_mut(), &mut text, &state, 2.0);
        assert!(pixmap.pixel(w, h).unwrap().alpha() > 0);
        // Closing after rendering with discovering=true must emit BtSetDiscovery(false).
        assert_eq!(popup.on_close(), vec![UiAction::BtSetDiscovery(false)]);
    }
}
