use smithay_client_toolkit::seat::pointer::BTN_LEFT;
use tiny_skia::PixmapMut;

use crate::backends::AudioNode;
use crate::render::{fill_rounded_rect, text::TextRenderer};
use crate::state::{AppState, Rect, UiAction};
use crate::theme::{ColorPalette, Theme};
use crate::ui::widgets::{
    self, MAX_POPUP_HEIGHT, POPUP_PADDING, ROW_RADIUS, SLIDER_HEIGHT, ScrollState,
};
use crate::ui::{PopupOutcome, PopupView};

/// Fixed logical width (px) of the Audio popover.
pub const AUDIO_POPUP_WIDTH: u32 = 310;

const BORDER_INSET: f32 = 1.0;
const HEADER_HEIGHT: f32 = 20.0;
const HEADER_CONTROLS_GAP: f32 = 6.0;
const CONTROLS_HEIGHT: f32 = 28.0;
const MUTE_BUTTON_WIDTH: f32 = 28.0;
/// Horizontal clearance (>= 10px) between the mute button edge and `slider_rect`
/// so the 14px slider handle and hover halo never overlap adjacent controls.
const MUTE_SLIDER_GAP: f32 = 14.0;
/// Right-side clearance so the slider handle hover halo stays strictly inside content bounds.
const SLIDER_END_PAD: f32 = 11.0;
/// Small horizontal hit extension around the slider track (stays clear of mute button).
const SLIDER_HIT_PAD_X: f32 = 6.0;
const CONTROLS_LIST_GAP: f32 = 8.0;
const ROW_HEIGHT: f32 = 30.0;
const ROW_GAP: f32 = 2.0;
const EMPTY_ROW_HEIGHT: f32 = 24.0;
const DIVIDER_MARGIN_Y: f32 = 10.0;
const DIVIDER_HEIGHT: f32 = 1.0;

const ROW_TEXT_INSET_LEFT: f32 = 12.0;
const ROW_TEXT_PAD_RIGHT: f32 = 10.0;
const ROW_CHECK_WIDTH: f32 = 18.0;
const ROW_CHECK_GAP: f32 = 6.0;

const UNAVAILABLE_HEADER_HEIGHT: f32 = 20.0;
const UNAVAILABLE_GAP: f32 = 6.0;
const UNAVAILABLE_MSG_HEIGHT: f32 = 18.0;

// Font Awesome 6 Free (Solid) glyph codepoints.
const ICON_VOLUME_MUTE: &str = "\u{f6a9}"; // fa-volume-xmark
const ICON_VOLUME_LOW: &str = "\u{f027}"; // fa-volume-low
const ICON_VOLUME_HIGH: &str = "\u{f028}"; // fa-volume-high
const ICON_MIC_MUTE: &str = "\u{f131}"; // fa-microphone-slash
const ICON_MIC_ACTIVE: &str = "\u{f130}"; // fa-microphone
const ICON_CHECK: &str = "\u{f00c}"; // fa-check

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveSlider {
    Output,
    Input,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HoverTarget {
    SinkMute,
    SinkSlider,
    SinkRow(u32),
    SourceMute,
    SourceSlider,
    SourceRow(u32),
}

struct AudioLayout {
    popup_height: u32,
    viewport: Rect,
    content_x: f32,
    content_width: f32,
    content_height: f32,
    sink_header: Rect,
    sink_mute: Rect,
    sink_slider: Rect,
    sink_slider_hit: Rect,
    sink_rows: Vec<(Rect, u32)>,
    sink_empty_row: Option<Rect>,
    divider_y: f32,
    source_header: Rect,
    source_mute: Rect,
    source_slider: Rect,
    source_slider_hit: Rect,
    source_rows: Vec<(Rect, u32)>,
    source_empty_row: Option<Rect>,
}

impl AudioLayout {
    /// Computes content rects in viewport-local logical coordinates (`y` starts at `0.0`).
    fn compute(state: &AppState) -> Self {
        let popup_w = AUDIO_POPUP_WIDTH as f32;
        let viewport_w = (popup_w - BORDER_INSET * 2.0).max(1.0);
        let content_x = POPUP_PADDING - BORDER_INSET;
        let content_width = (popup_w - POPUP_PADDING * 2.0).max(1.0);
        let slider_x = content_x + MUTE_BUTTON_WIDTH + MUTE_SLIDER_GAP;
        let slider_w =
            (content_width - MUTE_BUTTON_WIDTH - MUTE_SLIDER_GAP - SLIDER_END_PAD).max(1.0);
        let slider_offset_y = (CONTROLS_HEIGHT - SLIDER_HEIGHT) * 0.5;

        let mut y = 0.0;

        // Output section
        let sink_header = Rect::new(content_x, y, content_width, HEADER_HEIGHT);
        y += HEADER_HEIGHT + HEADER_CONTROLS_GAP;

        let sink_mute = Rect::new(content_x, y, MUTE_BUTTON_WIDTH, CONTROLS_HEIGHT);
        let sink_slider = Rect::new(slider_x, y + slider_offset_y, slider_w, SLIDER_HEIGHT);
        let sink_slider_hit = Rect::new(
            slider_x - SLIDER_HIT_PAD_X,
            y,
            slider_w + SLIDER_HIT_PAD_X * 2.0,
            CONTROLS_HEIGHT,
        );
        y += CONTROLS_HEIGHT + CONTROLS_LIST_GAP;

        let mut sink_rows = Vec::with_capacity(state.audio.sinks.len());
        let sink_empty_row = if state.audio.sinks.is_empty() {
            let r = Rect::new(content_x, y, content_width, EMPTY_ROW_HEIGHT);
            y += EMPTY_ROW_HEIGHT;
            Some(r)
        } else {
            for (idx, node) in state.audio.sinks.iter().enumerate() {
                if idx > 0 {
                    y += ROW_GAP;
                }
                sink_rows.push((Rect::new(content_x, y, content_width, ROW_HEIGHT), node.id));
                y += ROW_HEIGHT;
            }
            None
        };

        // Divider between Output and Input sections
        y += DIVIDER_MARGIN_Y;
        let divider_y = y;
        y += DIVIDER_HEIGHT + DIVIDER_MARGIN_Y;

        // Input section
        let source_header = Rect::new(content_x, y, content_width, HEADER_HEIGHT);
        y += HEADER_HEIGHT + HEADER_CONTROLS_GAP;

        let source_mute = Rect::new(content_x, y, MUTE_BUTTON_WIDTH, CONTROLS_HEIGHT);
        let source_slider = Rect::new(slider_x, y + slider_offset_y, slider_w, SLIDER_HEIGHT);
        let source_slider_hit = Rect::new(
            slider_x - SLIDER_HIT_PAD_X,
            y,
            slider_w + SLIDER_HIT_PAD_X * 2.0,
            CONTROLS_HEIGHT,
        );
        y += CONTROLS_HEIGHT + CONTROLS_LIST_GAP;

        let mut source_rows = Vec::with_capacity(state.audio.sources.len());
        let source_empty_row = if state.audio.sources.is_empty() {
            let r = Rect::new(content_x, y, content_width, EMPTY_ROW_HEIGHT);
            y += EMPTY_ROW_HEIGHT;
            Some(r)
        } else {
            for (idx, node) in state.audio.sources.iter().enumerate() {
                if idx > 0 {
                    y += ROW_GAP;
                }
                source_rows.push((Rect::new(content_x, y, content_width, ROW_HEIGHT), node.id));
                y += ROW_HEIGHT;
            }
            None
        };

        let content_height = y;
        let raw_popup_height = (content_height + POPUP_PADDING * 2.0).ceil().max(1.0) as u32;
        let popup_height = raw_popup_height.min(MAX_POPUP_HEIGHT);
        let viewport_height = (popup_height as f32 - POPUP_PADDING * 2.0).max(1.0);
        let viewport = Rect::new(BORDER_INSET, POPUP_PADDING, viewport_w, viewport_height);

        Self {
            popup_height,
            viewport,
            content_x,
            content_width,
            content_height,
            sink_header,
            sink_mute,
            sink_slider,
            sink_slider_hit,
            sink_rows,
            sink_empty_row,
            divider_y,
            source_header,
            source_mute,
            source_slider,
            source_slider_hit,
            source_rows,
            source_empty_row,
        }
    }

    fn slider_rect_in_popup(&self, slider: ActiveSlider) -> Rect {
        let local = match slider {
            ActiveSlider::Output => self.sink_slider,
            ActiveSlider::Input => self.source_slider,
        };
        Rect::new(
            self.viewport.x + local.x,
            self.viewport.y + local.y,
            local.width,
            local.height,
        )
    }

    fn hit_test(&self, x: f32, y: f32, scroll_offset: f32) -> Option<HoverTarget> {
        if !self.viewport.contains(x, y) {
            return None;
        }
        let lx = x - self.viewport.x;
        let ly = y - self.viewport.y + scroll_offset;

        if self.sink_mute.contains(lx, ly) {
            return Some(HoverTarget::SinkMute);
        }
        if self.sink_slider_hit.contains(lx, ly) {
            return Some(HoverTarget::SinkSlider);
        }
        for &(rect, id) in &self.sink_rows {
            if rect.contains(lx, ly) {
                return Some(HoverTarget::SinkRow(id));
            }
        }
        if self.source_mute.contains(lx, ly) {
            return Some(HoverTarget::SourceMute);
        }
        if self.source_slider_hit.contains(lx, ly) {
            return Some(HoverTarget::SourceSlider);
        }
        for &(rect, id) in &self.source_rows {
            if rect.contains(lx, ly) {
                return Some(HoverTarget::SourceRow(id));
            }
        }
        None
    }
}

/// Native CPU-rendered Audio popover with smooth coral sliders, mute toggles, and device lists.
pub struct AudioPopup {
    hovered: Option<HoverTarget>,
    dragging: Option<ActiveSlider>,
    drag_value: f32,
    scroll: ScrollState,
    last_pointer: Option<(f32, f32)>,
}

impl AudioPopup {
    pub fn new() -> Self {
        Self {
            hovered: None,
            dragging: None,
            drag_value: 0.0,
            scroll: ScrollState::default(),
            last_pointer: None,
        }
    }

    fn unavailable_height() -> u32 {
        (POPUP_PADDING * 2.0 + UNAVAILABLE_HEADER_HEIGHT + UNAVAILABLE_GAP + UNAVAILABLE_MSG_HEIGHT)
            .ceil()
            .clamp(1.0, MAX_POPUP_HEIGHT as f32) as u32
    }

    fn effective_sink_volume(&self, state: &AppState) -> f32 {
        if self.dragging == Some(ActiveSlider::Output) {
            clamp_unit(self.drag_value)
        } else {
            clamp_unit(state.audio.sink_volume)
        }
    }

    fn effective_source_volume(&self, state: &AppState) -> f32 {
        if self.dragging == Some(ActiveSlider::Input) {
            clamp_unit(self.drag_value)
        } else {
            clamp_unit(state.audio.source_volume)
        }
    }

    fn render_unavailable(
        &self,
        pixmap: &mut PixmapMut<'_>,
        text: &mut TextRenderer,
        state: &AppState,
        scale: f32,
    ) {
        let w = AUDIO_POPUP_WIDTH;
        let h = Self::unavailable_height();
        let colors = &state.theme.colors;
        let font = &state.theme.font;

        widgets::draw_popover_frame(pixmap, w, h, &state.theme, scale);

        let content_w = (w as f32 - POPUP_PADDING * 2.0).max(1.0);
        let (_, title_h) = text.measure_line("Audio", &font.family, font.size + 1.0, true, scale);
        let title_y = POPUP_PADDING + ((UNAVAILABLE_HEADER_HEIGHT - title_h) * 0.5).max(0.0);
        text.draw_text(
            pixmap,
            "Audio",
            POPUP_PADDING,
            title_y,
            Some(content_w),
            &font.family,
            font.size + 1.0,
            true,
            colors.fg_color(),
            scale,
        );

        let msg = "Audio backend unavailable";
        let (_, msg_h) = text.measure_line(msg, &font.family, font.size - 1.0, false, scale);
        let msg_y = POPUP_PADDING
            + UNAVAILABLE_HEADER_HEIGHT
            + UNAVAILABLE_GAP
            + ((UNAVAILABLE_MSG_HEIGHT - msg_h) * 0.5).max(0.0);
        text.draw_text(
            pixmap,
            msg,
            POPUP_PADDING,
            msg_y,
            Some(content_w),
            &font.family,
            font.size - 1.0,
            false,
            colors.muted_color(),
            scale,
        );
    }
}

impl Default for AudioPopup {
    fn default() -> Self {
        Self::new()
    }
}

impl PopupView for AudioPopup {
    fn desired_size(&self, state: &AppState) -> (u32, u32) {
        if !state.audio.available {
            return (AUDIO_POPUP_WIDTH, Self::unavailable_height());
        }
        let layout = AudioLayout::compute(state);
        (AUDIO_POPUP_WIDTH, layout.popup_height)
    }

    fn on_open(&mut self, _state: &AppState) -> Vec<UiAction> {
        vec![UiAction::AudioRefresh]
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

        if !state.audio.available {
            self.scroll.set_heights(0.0, 0.0);
            self.render_unavailable(pixmap, text, state, scale);
            return;
        }

        let layout = AudioLayout::compute(state);
        self.scroll
            .set_heights(layout.content_height, layout.viewport.height);
        let scroll_y = self.scroll.offset_y;

        widgets::draw_popover_frame(
            pixmap,
            AUDIO_POPUP_WIDTH,
            layout.popup_height,
            &state.theme,
            scale,
        );

        let sink_vol = self.effective_sink_volume(state);
        let sink_muted = state.audio.sink_muted;
        let source_vol = self.effective_source_volume(state);
        let source_muted = state.audio.source_muted;

        let hovered = self.hovered;
        let sink_slider_active =
            hovered == Some(HoverTarget::SinkSlider) || self.dragging == Some(ActiveSlider::Output);
        let source_slider_active = hovered == Some(HoverTarget::SourceSlider)
            || self.dragging == Some(ActiveSlider::Input);

        widgets::render_scrolled_viewport(
            pixmap,
            layout.viewport,
            &self.scroll,
            &state.theme,
            scale,
            |sub| {
                // Output header
                draw_section_header(
                    sub,
                    text,
                    shifted(layout.sink_header, scroll_y),
                    "Output",
                    sink_vol,
                    sink_muted,
                    &state.theme,
                    scale,
                );

                // Output mute toggle + slider
                draw_mute_button(
                    sub,
                    text,
                    shifted(layout.sink_mute, scroll_y),
                    sink_icon(sink_vol, sink_muted),
                    sink_muted || sink_vol <= 0.005,
                    hovered == Some(HoverTarget::SinkMute),
                    &state.theme,
                    scale,
                );
                widgets::draw_slider(
                    sub,
                    shifted(layout.sink_slider, scroll_y),
                    sink_vol,
                    sink_slider_active,
                    &state.theme,
                    scale,
                );

                // Output sinks list
                if let Some(empty_rect) = layout.sink_empty_row {
                    draw_empty_row(
                        sub,
                        text,
                        shifted(empty_rect, scroll_y),
                        "No output devices",
                        &state.theme,
                        scale,
                    );
                } else {
                    for (&(row_rect, _), node) in
                        layout.sink_rows.iter().zip(state.audio.sinks.iter())
                    {
                        draw_node_row(
                            sub,
                            text,
                            shifted(row_rect, scroll_y),
                            node,
                            hovered == Some(HoverTarget::SinkRow(node.id)),
                            &state.theme,
                            scale,
                        );
                    }
                }

                // Divider between Output and Input sections
                widgets::draw_divider(
                    sub,
                    layout.content_x,
                    layout.divider_y - scroll_y,
                    layout.content_width,
                    &state.theme,
                    scale,
                );

                // Input header
                draw_section_header(
                    sub,
                    text,
                    shifted(layout.source_header, scroll_y),
                    "Input",
                    source_vol,
                    source_muted,
                    &state.theme,
                    scale,
                );

                // Input mute toggle + slider
                draw_mute_button(
                    sub,
                    text,
                    shifted(layout.source_mute, scroll_y),
                    mic_icon(source_muted),
                    source_muted,
                    hovered == Some(HoverTarget::SourceMute),
                    &state.theme,
                    scale,
                );
                widgets::draw_slider(
                    sub,
                    shifted(layout.source_slider, scroll_y),
                    source_vol,
                    source_slider_active,
                    &state.theme,
                    scale,
                );

                // Input sources list
                if let Some(empty_rect) = layout.source_empty_row {
                    draw_empty_row(
                        sub,
                        text,
                        shifted(empty_rect, scroll_y),
                        "No input devices",
                        &state.theme,
                        scale,
                    );
                } else {
                    for (&(row_rect, _), node) in
                        layout.source_rows.iter().zip(state.audio.sources.iter())
                    {
                        draw_node_row(
                            sub,
                            text,
                            shifted(row_rect, scroll_y),
                            node,
                            hovered == Some(HoverTarget::SourceRow(node.id)),
                            &state.theme,
                            scale,
                        );
                    }
                }
            },
        );
    }

    fn on_pointer_move(&mut self, x: f32, y: f32, state: &AppState) -> PopupOutcome {
        self.last_pointer = Some((x, y));

        if !state.audio.available {
            self.scroll.set_heights(0.0, 0.0);
            if self.dragging.is_some() {
                return PopupOutcome::default();
            }
            let dirty = self.hovered.take().is_some();
            return PopupOutcome {
                dirty,
                actions: Vec::new(),
            };
        }

        let layout = AudioLayout::compute(state);
        let scroll_clamped = self
            .scroll
            .set_heights(layout.content_height, layout.viewport.height);

        if let Some(active) = self.dragging {
            let slider_rect = layout.slider_rect_in_popup(active);
            let next_value = widgets::slider_value_at_x(slider_rect, x);
            let changed = (next_value - self.drag_value).abs() >= 0.002
                || volume_percent(next_value) != volume_percent(self.drag_value);
            if changed {
                self.drag_value = next_value;
                return PopupOutcome {
                    dirty: true,
                    actions: vec![set_volume_action(active, next_value, false)],
                };
            }
            return PopupOutcome {
                dirty: scroll_clamped,
                actions: Vec::new(),
            };
        }

        let next_hover = layout.hit_test(x, y, self.scroll.offset_y);
        let hover_changed = next_hover != self.hovered;
        if hover_changed {
            self.hovered = next_hover;
        }
        PopupOutcome {
            dirty: scroll_clamped || hover_changed,
            actions: Vec::new(),
        }
    }

    fn on_pointer_down(&mut self, x: f32, y: f32, button: u32, state: &AppState) -> PopupOutcome {
        self.last_pointer = Some((x, y));

        if button != BTN_LEFT || !state.audio.available {
            return PopupOutcome::default();
        }

        let layout = AudioLayout::compute(state);
        let scroll_clamped = self
            .scroll
            .set_heights(layout.content_height, layout.viewport.height);

        match layout.hit_test(x, y, self.scroll.offset_y) {
            Some(HoverTarget::SinkSlider) => {
                let v = widgets::slider_value_at_x(
                    layout.slider_rect_in_popup(ActiveSlider::Output),
                    x,
                );
                self.dragging = Some(ActiveSlider::Output);
                self.drag_value = v;
                self.hovered = Some(HoverTarget::SinkSlider);
                PopupOutcome {
                    dirty: true,
                    actions: vec![set_volume_action(ActiveSlider::Output, v, false)],
                }
            }
            Some(HoverTarget::SourceSlider) => {
                let v =
                    widgets::slider_value_at_x(layout.slider_rect_in_popup(ActiveSlider::Input), x);
                self.dragging = Some(ActiveSlider::Input);
                self.drag_value = v;
                self.hovered = Some(HoverTarget::SourceSlider);
                PopupOutcome {
                    dirty: true,
                    actions: vec![set_volume_action(ActiveSlider::Input, v, false)],
                }
            }
            Some(HoverTarget::SinkMute) => PopupOutcome {
                dirty: scroll_clamped,
                actions: vec![UiAction::AudioToggleSinkMute],
            },
            Some(HoverTarget::SourceMute) => PopupOutcome {
                dirty: scroll_clamped,
                actions: vec![UiAction::AudioToggleSourceMute],
            },
            Some(HoverTarget::SinkRow(node_id)) => {
                let actions = state
                    .audio
                    .sinks
                    .iter()
                    .find(|n| n.id == node_id && !n.is_default)
                    .map(|n| vec![UiAction::AudioSetDefaultSink(n.id)])
                    .unwrap_or_default();
                PopupOutcome {
                    dirty: scroll_clamped,
                    actions,
                }
            }
            Some(HoverTarget::SourceRow(node_id)) => {
                let actions = state
                    .audio
                    .sources
                    .iter()
                    .find(|n| n.id == node_id && !n.is_default)
                    .map(|n| vec![UiAction::AudioSetDefaultSource(n.id)])
                    .unwrap_or_default();
                PopupOutcome {
                    dirty: scroll_clamped,
                    actions,
                }
            }
            None => PopupOutcome {
                dirty: scroll_clamped,
                actions: Vec::new(),
            },
        }
    }

    fn on_pointer_up(&mut self, x: f32, y: f32, button: u32, state: &AppState) -> PopupOutcome {
        self.last_pointer = Some((x, y));

        if button != BTN_LEFT {
            return PopupOutcome::default();
        }

        let Some(active) = self.dragging.take() else {
            return PopupOutcome::default();
        };

        if !state.audio.available {
            self.hovered = None;
            return PopupOutcome {
                dirty: true,
                actions: Vec::new(),
            };
        }

        let layout = AudioLayout::compute(state);
        self.scroll
            .set_heights(layout.content_height, layout.viewport.height);
        let final_value = widgets::slider_value_at_x(layout.slider_rect_in_popup(active), x);
        self.drag_value = final_value;
        self.hovered = layout.hit_test(x, y, self.scroll.offset_y);

        PopupOutcome {
            dirty: true,
            actions: vec![set_volume_action(active, final_value, true)],
        }
    }

    fn on_scroll(&mut self, dy: f32, state: &AppState) -> PopupOutcome {
        if !state.audio.available {
            return PopupOutcome::default();
        }
        let layout = AudioLayout::compute(state);
        let clamped_changed = self
            .scroll
            .set_heights(layout.content_height, layout.viewport.height);
        let scrolled = self.scroll.scroll_by(dy);

        let mut hover_changed = false;
        if self.dragging.is_none() {
            if let Some((px, py)) = self.last_pointer {
                let next_hover = layout.hit_test(px, py, self.scroll.offset_y);
                if next_hover != self.hovered {
                    self.hovered = next_hover;
                    hover_changed = true;
                }
            }
        }

        PopupOutcome {
            dirty: clamped_changed || scrolled || hover_changed,
            actions: Vec::new(),
        }
    }

    fn is_dragging(&self) -> bool {
        self.dragging.is_some()
    }

    fn on_pointer_leave(&mut self) -> PopupOutcome {
        self.last_pointer = None;
        if self.dragging.is_some() {
            return PopupOutcome::default();
        }
        PopupOutcome {
            dirty: self.hovered.take().is_some(),
            actions: Vec::new(),
        }
    }
}

#[inline]
fn shifted(rect: Rect, scroll_y: f32) -> Rect {
    Rect::new(rect.x, rect.y - scroll_y, rect.width, rect.height)
}

#[inline]
fn clamp_unit(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn volume_percent(value: f32) -> u32 {
    (clamp_unit(value) * 100.0).round() as u32
}

fn set_volume_action(slider: ActiveSlider, volume: f32, final_write: bool) -> UiAction {
    let volume = clamp_unit(volume);
    match slider {
        ActiveSlider::Output => UiAction::AudioSetSinkVolume {
            volume,
            final_write,
        },
        ActiveSlider::Input => UiAction::AudioSetSourceVolume {
            volume,
            final_write,
        },
    }
}

fn sink_icon(volume: f32, muted: bool) -> &'static str {
    if muted || !volume.is_finite() || volume <= 0.005 {
        ICON_VOLUME_MUTE
    } else if volume < 0.5 {
        ICON_VOLUME_LOW
    } else {
        ICON_VOLUME_HIGH
    }
}

fn mic_icon(muted: bool) -> &'static str {
    if muted {
        ICON_MIC_MUTE
    } else {
        ICON_MIC_ACTIVE
    }
}

fn readout_visual(
    volume: f32,
    muted: bool,
    colors: &ColorPalette,
) -> (String, crate::theme::RgbaColor) {
    if muted {
        ("Muted".to_owned(), colors.muted_color())
    } else {
        (format!("{}%", volume_percent(volume)), colors.fg_color())
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_section_header(
    pixmap: &mut PixmapMut<'_>,
    text: &mut TextRenderer,
    rect: Rect,
    title: &str,
    volume: f32,
    muted: bool,
    theme: &Theme,
    scale: f32,
) {
    let colors = &theme.colors;
    let font = &theme.font;

    let (readout, readout_color) = readout_visual(volume, muted, colors);
    let (rw, rh) = text.measure_line(&readout, &font.family, font.size - 0.5, false, scale);
    let readout_x = rect.x + (rect.width - rw).max(0.0);
    let readout_y = rect.y + ((rect.height - rh) * 0.5).max(0.0);

    let (_, th) = text.measure_line(title, &font.family, font.size, true, scale);
    let title_y = rect.y + ((rect.height - th) * 0.5).max(0.0);
    let title_max_w = (rect.width - rw - 8.0).max(1.0);

    text.draw_text(
        pixmap,
        title,
        rect.x,
        title_y,
        Some(title_max_w),
        &font.family,
        font.size,
        true,
        colors.fg_color(),
        scale,
    );
    text.draw_text(
        pixmap,
        &readout,
        readout_x,
        readout_y,
        Some(rw.max(1.0)),
        &font.family,
        font.size - 0.5,
        false,
        readout_color,
        scale,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_mute_button(
    pixmap: &mut PixmapMut<'_>,
    text: &mut TextRenderer,
    rect: Rect,
    glyph: &str,
    dimmed: bool,
    hovered: bool,
    theme: &Theme,
    scale: f32,
) {
    let colors = &theme.colors;
    let font = &theme.font;
    if hovered {
        fill_rounded_rect(pixmap, rect, ROW_RADIUS, colors.hover_color(), scale);
    }
    let icon_color = if dimmed {
        colors.muted_color()
    } else {
        colors.fg_color()
    };
    text.draw_text_centered(
        pixmap,
        glyph,
        rect,
        &font.icon_family,
        font.size,
        true,
        icon_color,
        scale,
    );
}

fn draw_empty_row(
    pixmap: &mut PixmapMut<'_>,
    text: &mut TextRenderer,
    rect: Rect,
    message: &str,
    theme: &Theme,
    scale: f32,
) {
    let colors = &theme.colors;
    let font = &theme.font;
    let (_, th) = text.measure_line(message, &font.family, font.size - 1.0, false, scale);
    let y = rect.y + ((rect.height - th) * 0.5).max(0.0);
    text.draw_text(
        pixmap,
        message,
        rect.x + ROW_TEXT_INSET_LEFT,
        y,
        Some((rect.width - ROW_TEXT_INSET_LEFT - ROW_TEXT_PAD_RIGHT).max(1.0)),
        &font.family,
        font.size - 1.0,
        false,
        colors.muted_color(),
        scale,
    );
}

fn draw_node_row(
    pixmap: &mut PixmapMut<'_>,
    text: &mut TextRenderer,
    rect: Rect,
    node: &AudioNode,
    hovered: bool,
    theme: &Theme,
    scale: f32,
) {
    let colors = &theme.colors;
    let font = &theme.font;

    widgets::draw_list_row(pixmap, rect, hovered, node.is_default, theme, scale);

    let reserve_right = if node.is_default {
        ROW_TEXT_PAD_RIGHT + ROW_CHECK_WIDTH + ROW_CHECK_GAP
    } else {
        ROW_TEXT_PAD_RIGHT
    };
    let text_max_w = (rect.width - ROW_TEXT_INSET_LEFT - reserve_right).max(1.0);
    let font_size = font.size - 0.5;
    let (_, th) = text.measure_line(&node.name, &font.family, font_size, node.is_default, scale);
    let text_y = rect.y + ((rect.height - th) * 0.5).max(0.0);

    text.draw_text(
        pixmap,
        &node.name,
        rect.x + ROW_TEXT_INSET_LEFT,
        text_y,
        Some(text_max_w),
        &font.family,
        font_size,
        node.is_default,
        colors.fg_color(),
        scale,
    );

    if node.is_default {
        let check_rect = Rect::new(
            rect.x + rect.width - ROW_TEXT_PAD_RIGHT - ROW_CHECK_WIDTH,
            rect.y,
            ROW_CHECK_WIDTH,
            rect.height,
        );
        text.draw_text_centered(
            pixmap,
            ICON_CHECK,
            check_rect,
            &font.icon_family,
            font.size - 1.0,
            true,
            colors.accent_color(),
            scale,
        );
    }
}

#[cfg(test)]
mod tests {
    use chrono::Local;
    use smithay_client_toolkit::seat::pointer::BTN_RIGHT;
    use tiny_skia::{Color, Pixmap};

    use super::*;
    use crate::backends::AudioState;
    use crate::state::PopupKind;
    use crate::ui::create_popup_view;

    fn sample_audio_state() -> AudioState {
        AudioState {
            available: true,
            sink_volume: 0.40,
            sink_muted: false,
            sinks: vec![
                AudioNode {
                    id: 41,
                    name: "MacBook Pro Speakers".to_owned(),
                    is_default: true,
                },
                AudioNode {
                    id: 52,
                    name: "Studio Display Audio".to_owned(),
                    is_default: false,
                },
            ],
            source_volume: 0.30,
            source_muted: false,
            sources: vec![
                AudioNode {
                    id: 61,
                    name: "Built-in Microphone".to_owned(),
                    is_default: true,
                },
                AudioNode {
                    id: 72,
                    name: "USB Podcast Mic".to_owned(),
                    is_default: false,
                },
            ],
        }
    }

    fn make_state(audio: AudioState) -> AppState {
        let mut state = AppState::new(Theme::default(), Local::now());
        state.audio = audio;
        state
    }

    fn rect_center_in_popup(layout: &AudioLayout, local: Rect) -> (f32, f32) {
        (
            layout.viewport.x + local.x + local.width * 0.5,
            layout.viewport.y + local.y + local.height * 0.5,
        )
    }

    #[test]
    fn on_open_emits_audio_refresh_and_factory_wires_audio_popup() {
        let state = make_state(AudioState::default());
        let mut popup = AudioPopup::new();
        assert_eq!(popup.on_open(&state), vec![UiAction::AudioRefresh]);

        let mut wired = create_popup_view(PopupKind::Audio);
        assert_eq!(wired.on_open(&state), vec![UiAction::AudioRefresh]);
        assert_eq!(wired.desired_size(&state).0, AUDIO_POPUP_WIDTH);
    }

    #[test]
    fn layout_keeps_safe_clearance_between_mute_buttons_and_sliders() {
        let state = make_state(sample_audio_state());
        let layout = AudioLayout::compute(&state);

        let sink_gap = layout.sink_slider.x - (layout.sink_mute.x + layout.sink_mute.width);
        let source_gap = layout.source_slider.x - (layout.source_mute.x + layout.source_mute.width);
        assert!(sink_gap >= 10.0, "sink mute/slider gap was {sink_gap}");
        assert!(
            source_gap >= 10.0,
            "source mute/slider gap was {source_gap}"
        );
        assert!(layout.sink_slider_hit.x >= layout.sink_mute.x + layout.sink_mute.width);
        assert!(layout.source_slider_hit.x >= layout.source_mute.x + layout.source_mute.width);
    }

    #[test]
    fn output_slider_drag_sequence_emits_preview_then_final_write_and_survives_leave() {
        let state = make_state(sample_audio_state());
        let layout = AudioLayout::compute(&state);
        let slider = layout.slider_rect_in_popup(ActiveSlider::Output);
        let y = slider.y + slider.height * 0.5;
        let x_start = slider.x + slider.width * 0.25;
        let x_target = slider.x + slider.width * 0.75;
        let x_after = slider.x + slider.width * 0.90;

        let mut popup = AudioPopup::new();

        // Press on output slider -> start drag with final_write: false.
        let down = popup.on_pointer_down(x_start, y, BTN_LEFT, &state);
        assert!(down.dirty);
        assert_eq!(down.actions.len(), 1);
        match &down.actions[0] {
            UiAction::AudioSetSinkVolume {
                volume,
                final_write,
            } => {
                assert!((*volume - 0.25).abs() < 0.01);
                assert!(!final_write);
            }
            other => panic!("unexpected down action: {other:?}"),
        }

        // Pointer leave must NOT cancel active drag.
        let leave = popup.on_pointer_leave();
        assert!(!leave.dirty);
        assert!(leave.actions.is_empty());

        // Move to ~75% (even outside vertical bounds) -> emits throttled preview action.
        let moved = popup.on_pointer_move(x_target, y + 60.0, &state);
        assert!(moved.dirty);
        assert_eq!(moved.actions.len(), 1);
        match &moved.actions[0] {
            UiAction::AudioSetSinkVolume {
                volume,
                final_write,
            } => {
                assert!((*volume - 0.75).abs() < 0.01);
                assert!(!final_write);
            }
            other => panic!("unexpected move action: {other:?}"),
        }

        // Tiny sub-threshold jitter should not emit or dirty.
        let tiny = popup.on_pointer_move(x_target + 0.1, y, &state);
        assert!(!tiny.dirty);
        assert!(tiny.actions.is_empty());

        // Right-button release must not end left-button drag.
        let wrong_up = popup.on_pointer_up(x_target, y, BTN_RIGHT, &state);
        assert!(!wrong_up.dirty);
        assert!(wrong_up.actions.is_empty());

        // Release left button -> emits final_write: true and clears drag state.
        let up = popup.on_pointer_up(x_target, y, BTN_LEFT, &state);
        assert!(up.dirty);
        assert_eq!(up.actions.len(), 1);
        match &up.actions[0] {
            UiAction::AudioSetSinkVolume {
                volume,
                final_write,
            } => {
                assert!((*volume - 0.75).abs() < 0.01);
                assert!(*final_write);
            }
            other => panic!("unexpected up action: {other:?}"),
        }

        // Subsequent motion after release no longer emits volume actions.
        let after = popup.on_pointer_move(x_after, y, &state);
        assert!(after.actions.is_empty());
    }

    #[test]
    fn input_slider_drag_sequence_emits_source_volume_actions() {
        let state = make_state(sample_audio_state());
        let layout = AudioLayout::compute(&state);
        let slider = layout.slider_rect_in_popup(ActiveSlider::Input);
        let y = slider.y + slider.height * 0.5;
        let x_start = slider.x + slider.width * 0.20;
        let x_target = slider.x + slider.width * 0.75;
        let x_after = slider.x + slider.width * 0.50;

        let mut popup = AudioPopup::new();

        let down = popup.on_pointer_down(x_start, y, BTN_LEFT, &state);
        assert!(down.dirty);
        match &down.actions[0] {
            UiAction::AudioSetSourceVolume {
                volume,
                final_write,
            } => {
                assert!((*volume - 0.20).abs() < 0.01);
                assert!(!final_write);
            }
            other => panic!("unexpected down action: {other:?}"),
        }

        let moved = popup.on_pointer_move(x_target, y, &state);
        assert!(moved.dirty);
        match &moved.actions[0] {
            UiAction::AudioSetSourceVolume {
                volume,
                final_write,
            } => {
                assert!((*volume - 0.75).abs() < 0.01);
                assert!(!final_write);
            }
            other => panic!("unexpected move action: {other:?}"),
        }

        let up = popup.on_pointer_up(x_target, y, BTN_LEFT, &state);
        assert!(up.dirty);
        match &up.actions[0] {
            UiAction::AudioSetSourceVolume {
                volume,
                final_write,
            } => {
                assert!((*volume - 0.75).abs() < 0.01);
                assert!(*final_write);
            }
            other => panic!("unexpected up action: {other:?}"),
        }

        let after = popup.on_pointer_move(x_after, y, &state);
        assert!(after.actions.is_empty());
    }

    #[test]
    fn clicking_mute_buttons_emits_toggle_actions() {
        let state = make_state(sample_audio_state());
        let layout = AudioLayout::compute(&state);
        let mut popup = AudioPopup::new();

        let (sx, sy) = rect_center_in_popup(&layout, layout.sink_mute);
        let out = popup.on_pointer_down(sx, sy, BTN_LEFT, &state);
        assert_eq!(out.actions, vec![UiAction::AudioToggleSinkMute]);

        let wrong_btn = popup.on_pointer_down(sx, sy, BTN_RIGHT, &state);
        assert!(wrong_btn.actions.is_empty());

        let (mx, my) = rect_center_in_popup(&layout, layout.source_mute);
        let src = popup.on_pointer_down(mx, my, BTN_LEFT, &state);
        assert_eq!(src.actions, vec![UiAction::AudioToggleSourceMute]);
    }

    #[test]
    fn clicking_non_default_nodes_emits_set_default_and_default_is_noop() {
        let state = make_state(sample_audio_state());
        let layout = AudioLayout::compute(&state);
        let mut popup = AudioPopup::new();

        // Default sink (id 41) -> no action.
        let (dx, dy) = rect_center_in_popup(&layout, layout.sink_rows[0].0);
        assert!(
            popup
                .on_pointer_down(dx, dy, BTN_LEFT, &state)
                .actions
                .is_empty()
        );

        // Non-default sink (id 52) -> AudioSetDefaultSink(52).
        let (nx, ny) = rect_center_in_popup(&layout, layout.sink_rows[1].0);
        assert_eq!(
            popup.on_pointer_down(nx, ny, BTN_LEFT, &state).actions,
            vec![UiAction::AudioSetDefaultSink(52)]
        );

        // Default source (id 61) -> no action.
        let (sdx, sdy) = rect_center_in_popup(&layout, layout.source_rows[0].0);
        assert!(
            popup
                .on_pointer_down(sdx, sdy, BTN_LEFT, &state)
                .actions
                .is_empty()
        );

        // Non-default source (id 72) -> AudioSetDefaultSource(72).
        let (snx, sny) = rect_center_in_popup(&layout, layout.source_rows[1].0);
        assert_eq!(
            popup.on_pointer_down(snx, sny, BTN_LEFT, &state).actions,
            vec![UiAction::AudioSetDefaultSource(72)]
        );
    }

    #[test]
    fn smoke_render_unavailable_and_populated_with_scroll_and_hover_hygiene() {
        let mut text = TextRenderer::new();

        // 1. Unavailable state.
        let unavail_state = make_state(AudioState::default());
        let mut popup = AudioPopup::new();
        let (uw, uh) = popup.desired_size(&unavail_state);
        assert_eq!(uw, AUDIO_POPUP_WIDTH);
        assert!(uh < 120);
        let mut unavail_pm = Pixmap::new(uw, uh).unwrap();
        unavail_pm.fill(Color::TRANSPARENT);
        popup.render(&mut unavail_pm.as_mut(), &mut text, &unavail_state, 1.0);
        assert!(unavail_pm.pixel(uw / 2, uh / 2).unwrap().alpha() > 0);
        assert!(!popup.on_scroll(20.0, &unavail_state).dirty);
        assert!(!popup.on_pointer_move(20.0, 20.0, &unavail_state).dirty);
        assert!(!popup.on_pointer_leave().dirty);

        // 2. Populated multi-sink / multi-source overflowing state.
        let mut audio = sample_audio_state();
        audio.sink_muted = true;
        audio.source_muted = false;
        audio.sinks = (1..=6)
            .map(|i| AudioNode {
                id: 100 + i,
                name: format!("Output Device {i} With Long Descriptive Name"),
                is_default: i == 2,
            })
            .collect();
        audio.sources = (1..=6)
            .map(|i| AudioNode {
                id: 200 + i,
                name: format!("Input Microphone {i} Stereo"),
                is_default: i == 1,
            })
            .collect();
        let state = make_state(audio);
        let (pw, ph) = popup.desired_size(&state);
        assert_eq!(pw, AUDIO_POPUP_WIDTH);
        assert_eq!(ph, MAX_POPUP_HEIGHT);

        let mut pm = Pixmap::new(pw, ph).unwrap();
        pm.fill(Color::TRANSPARENT);
        popup.render(&mut pm.as_mut(), &mut text, &state, 1.0);
        assert!(pm.pixel(pw / 2, ph / 2).unwrap().alpha() > 0);

        // Hover hygiene: entering changes dirty, staying does not, leaving changes dirty once.
        let layout = AudioLayout::compute(&state);
        let (mx, my) = rect_center_in_popup(&layout, layout.sink_mute);
        assert!(popup.on_pointer_move(mx, my, &state).dirty);
        assert!(!popup.on_pointer_move(mx, my, &state).dirty);
        assert!(popup.on_pointer_leave().dirty);
        assert!(!popup.on_pointer_leave().dirty);

        // Scroll hygiene: can scroll down, then clamps at bottom and returns dirty: false.
        assert!(popup.on_scroll(40.0, &state).dirty);
        assert!(!popup.on_scroll(0.0, &state).dirty);
        assert!(popup.on_scroll(10_000.0, &state).dirty);
        assert!(!popup.on_scroll(50.0, &state).dirty);

        // Render scrolled frame at 2x HiDPI scale to exercise scaling + clipping.
        let mut pm_hidpi = Pixmap::new(pw * 2, ph * 2).unwrap();
        pm_hidpi.fill(Color::TRANSPARENT);
        popup.render(&mut pm_hidpi.as_mut(), &mut text, &state, 2.0);
        assert!(pm_hidpi.pixel(pw, ph).unwrap().alpha() > 0);
    }
}
