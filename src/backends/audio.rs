use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, mpsc};

use super::{AudioNode, AudioState, BackendError, BackendEvent};
use crate::scripts::output_of;
use crate::state::clamp_unit;

const DEFAULT_SINK: &str = "@DEFAULT_AUDIO_SINK@";
const DEFAULT_SOURCE: &str = "@DEFAULT_AUDIO_SOURCE@";

/// Pauses between attempts to read the state at startup, about a minute in all.
const STARTUP_RETRY_DELAYS: [Duration; 6] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(15),
    Duration::from_secs(30),
];

/// Volume changes waiting for the running `wpctl` call to finish.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct PendingVolume {
    /// Absolute volume to set. A newer value replaces an older one.
    target: Option<f32>,
    /// Relative change to apply. Steps that arrive while waiting add up.
    delta: f32,
}

impl PendingVolume {
    fn set(&mut self, volume: f32) {
        *self = Self {
            target: Some(volume),
            delta: 0.0,
        };
    }

    fn adjust(&mut self, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        match &mut self.target {
            Some(target) => *target = (*target + delta).clamp(0.0, 1.0),
            None => self.delta += delta,
        }
    }

    /// Takes the waiting change as a `wpctl set-volume` argument, if there is one.
    fn take_arg(&mut self) -> Option<String> {
        let Self { target, delta } = std::mem::take(self);
        match target {
            Some(volume) => Some(format_volume_arg(volume)),
            // Opposite steps can leave a rounding error that must not become a 1% change.
            None if delta.abs() < 0.005 => None,
            None => format_delta_arg(delta),
        }
    }
}

#[derive(Debug, Default, PartialEq)]
struct PendingVolumes {
    sink: PendingVolume,
    source: PendingVolume,
}

/// Audio through the `wpctl` command of WirePlumber.
///
/// Each action runs a short-lived `wpctl`, and nothing runs in between.
///
/// The calls run one at a time in request order. Volume changes that arrive meanwhile are merged,
/// so a slow `wpctl` can neither fall behind a drag nor apply an old value last.
#[derive(Debug, Clone)]
pub struct WpctlAudio {
    events: mpsc::UnboundedSender<BackendEvent>,
    pending: Arc<Mutex<PendingVolumes>>,
    running: Arc<AsyncMutex<()>>,
}

impl WpctlAudio {
    pub fn new(events: mpsc::UnboundedSender<BackendEvent>) -> Self {
        Self {
            events,
            pending: Arc::default(),
            running: Arc::default(),
        }
    }

    /// Reads the current state and sends it as [`BackendEvent::AudioUpdated`].
    pub async fn refresh(&self) -> Result<(), BackendError> {
        let _running = self.running.lock().await;
        self.read_state().await.map(|_| ())
    }

    /// Reads the state at startup, when PipeWire may still be starting itself or its devices.
    pub async fn refresh_until_ready(&self) -> Result<(), BackendError> {
        for delay in STARTUP_RETRY_DELAYS {
            let state = {
                let _running = self.running.lock().await;
                self.read_state().await
            };
            match state {
                Ok(state) if !state.sinks.is_empty() => return Ok(()),
                Err(err @ BackendError::Unavailable(_)) => return Err(err),
                Ok(_) => log::debug!("no audio outputs yet"),
                Err(err) => log::debug!("audio is not ready yet: {err}"),
            }
            tokio::time::sleep(delay).await;
        }
        self.refresh().await
    }

    pub async fn set_sink_volume(&self, volume: f32) -> Result<(), BackendError> {
        self.change_volume(|pending| pending.sink.set(volume)).await
    }

    pub async fn adjust_sink_volume(&self, delta: f32) -> Result<(), BackendError> {
        self.change_volume(|pending| pending.sink.adjust(delta))
            .await
    }

    pub async fn set_source_volume(&self, volume: f32) -> Result<(), BackendError> {
        self.change_volume(|pending| pending.source.set(volume))
            .await
    }

    pub async fn toggle_sink_mute(&self) -> Result<(), BackendError> {
        self.change(&["set-mute", DEFAULT_SINK, "toggle"]).await
    }

    pub async fn toggle_source_mute(&self) -> Result<(), BackendError> {
        self.change(&["set-mute", DEFAULT_SOURCE, "toggle"]).await
    }

    /// Makes a sink or source the default one of its kind.
    pub async fn set_default(&self, node_id: u32) -> Result<(), BackendError> {
        self.change(&["set-default", &node_id.to_string()]).await
    }

    async fn change(&self, args: &[&str]) -> Result<(), BackendError> {
        let _running = self.running.lock().await;
        let result = wpctl(args).await.map(|_| ());
        result.and(self.read_state().await.map(|_| ()))
    }

    /// Queues a volume change and applies everything queued once earlier `wpctl` calls are done.
    async fn change_volume(
        &self,
        change: impl FnOnce(&mut PendingVolumes),
    ) -> Result<(), BackendError> {
        change(&mut self.pending());
        let _running = self.running.lock().await;

        let (sink, source) = {
            let mut pending = self.pending();
            (pending.sink.take_arg(), pending.source.take_arg())
        };
        if sink.is_none() && source.is_none() {
            return Ok(()); // Merged into a request that already ran.
        }

        let mut result = Ok(());
        for (node, arg) in [(DEFAULT_SINK, sink), (DEFAULT_SOURCE, source)] {
            if let Some(arg) = arg {
                let changed = wpctl(&["set-volume", "-l", "1.0", node, &arg]).await;
                result = result.and(changed.map(|_| ()));
            }
        }

        // Otherwise a newer change is already waiting, and refreshes after it is applied.
        let is_latest = *self.pending() == PendingVolumes::default();
        if is_latest {
            result = result.and(self.read_state().await.map(|_| ()));
        }
        result
    }

    fn pending(&self) -> MutexGuard<'_, PendingVolumes> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn read_state(&self) -> Result<AudioState, BackendError> {
        let state = read_state().await;
        let sent = state.as_ref().cloned().unwrap_or_default();
        let _ = self.events.send(BackendEvent::AudioUpdated(sent));
        state
    }
}

async fn read_state() -> Result<AudioState, BackendError> {
    let (sinks, sources) = parse_wpctl_status(&wpctl(&["status"]).await?);
    // Without a default device there is no volume to read, which is not an error.
    let volume = async |node| {
        let output = wpctl(&["get-volume", node]).await.unwrap_or_default();
        parse_wpctl_volume(&output).unwrap_or((0.0, false))
    };
    let ((sink_volume, sink_muted), (source_volume, source_muted)) =
        tokio::join!(volume(DEFAULT_SINK), volume(DEFAULT_SOURCE));
    Ok(AudioState {
        available: true,
        sink_volume,
        sink_muted,
        sinks,
        source_volume,
        source_muted,
        sources,
    })
}

async fn wpctl(args: &[&str]) -> Result<String, BackendError> {
    output_of("wpctl", args).await
}

fn format_volume_arg(volume: f32) -> String {
    format!("{:.2}", clamp_unit(volume))
}

fn format_delta_arg(delta: f32) -> Option<String> {
    if !delta.is_finite() || delta == 0.0 {
        return None;
    }
    let pct = (delta.abs() * 100.0).round().clamp(1.0, 100.0) as u32;
    let direction = if delta > 0.0 { '+' } else { '-' };
    Some(format!("{pct}%{direction}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioSubsection {
    None,
    Sinks,
    Sources,
    Other,
}

fn is_tree_prefix_char(c: char) -> bool {
    c.is_whitespace() || matches!(c, '│' | '├' | '└' | '─')
}

/// Parses `wpctl status` output into `(sinks, sources)` strictly from the `Audio` section.
///
/// Ignores `Video`, `Settings`, `Streams`, `Filters`, `Devices`, and endpoint subsections.
/// Strips Unicode box-drawing prefixes (`│`, `├`, `└`, `─`), detects the `*` default marker,
/// extracts the numeric node ID, and strips trailing `[vol: ...]` metadata from node names.
fn parse_wpctl_status(output: &str) -> (Vec<AudioNode>, Vec<AudioNode>) {
    let mut sinks = Vec::new();
    let mut sources = Vec::new();
    let mut in_audio = false;
    let mut subsection = AudioSubsection::None;

    for line in output.lines() {
        if !line.is_empty() && !line.starts_with(is_tree_prefix_char) {
            in_audio = line.trim() == "Audio";
            subsection = AudioSubsection::None;
            continue;
        }

        if !in_audio {
            continue;
        }

        let content = line.trim_start_matches(is_tree_prefix_char).trim_end();
        if content.is_empty() {
            continue;
        }

        if content == "Sinks:" {
            subsection = AudioSubsection::Sinks;
            continue;
        }
        if content == "Sources:" {
            subsection = AudioSubsection::Sources;
            continue;
        }

        if matches!(
            subsection,
            AudioSubsection::Sinks | AudioSubsection::Sources
        ) {
            if let Some(node) = parse_node_line(content) {
                match subsection {
                    AudioSubsection::Sinks => sinks.push(node),
                    AudioSubsection::Sources => sources.push(node),
                    AudioSubsection::None | AudioSubsection::Other => {}
                }
            } else if content.ends_with(':') {
                subsection = AudioSubsection::Other;
            }
        }
    }

    (sinks, sources)
}

fn parse_node_line(content: &str) -> Option<AudioNode> {
    let (is_default, rest) = match content.strip_prefix('*') {
        Some(after_star) => (true, after_star.trim_start()),
        None => (false, content),
    };

    let (id_str, after_dot) = rest.split_once('.')?;
    if id_str.is_empty() || !id_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !after_dot.starts_with(char::is_whitespace) {
        return None;
    }

    let id = id_str.parse::<u32>().ok()?;
    let name = strip_vol_suffix(after_dot);
    if name.is_empty() {
        return None;
    }

    Some(AudioNode {
        id,
        name: name.to_owned(),
        is_default,
    })
}

fn strip_vol_suffix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(idx) = trimmed
        .rfind("[vol:")
        .filter(|&i| trimmed[i..].ends_with(']'))
    {
        return trimmed[..idx].trim_end();
    }
    trimmed
}

/// Parses `wpctl get-volume` output into `Some((normalized_volume, is_muted))`.
///
/// Clamps volume to `0.0..=1.0` and rejects empty, non-finite, or malformed inputs.
fn parse_wpctl_volume(output: &str) -> Option<(f32, bool)> {
    let rest = output.trim().strip_prefix("Volume:")?.trim_start();
    let mut parts = rest.split_whitespace();
    let raw_value: f32 = parts.next()?.parse().ok()?;
    if !raw_value.is_finite() {
        return None;
    }

    let muted = match (parts.next(), parts.next()) {
        (None, None) => false,
        (Some("[MUTED]"), None) => true,
        _ => return None,
    };

    Some((raw_value.clamp(0.0, 1.0), muted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_wpctl_status_wireplumber_0_4() {
        let output = "\
PipeWire 'pipewire-0' [0.3.71, user@host, cookie:1234567890]
 └─ Clients:
        31. pipewire                            [0.3.71, user@host, pid:1234]
        32. WirePlumber                         [0.3.71, user@host, pid:1235]

Audio
 ├─ Devices:
 │      44. Built-in Audio                      [alsa]
 │
 ├─ Sinks:
 │  *   52. Built-in Audio Analog Stereo        [vol: 0.65]
 │      61. WH-1000XM4: Bluetooth (A2DP Sink)   [vol: 0.40 MUTED]
 │
 ├─ Sink endpoints:
 │      99. Fake Sink Endpoint
 │
 ├─ Sources:
 │  *   53. Built-in Audio Analog Stereo        [vol: 0.80]
 │      62. BlueZ Headset: Hands-Free (CVSD)    [vol: 1.00 MUTED]
 │
 ├─ Source endpoints:
 │      100. Fake Source Endpoint
 │
 └─ Streams:
        70. Firefox
             71. output_FL       > Built-in Audio:playback_FL\t[active]
             72. output_FR       > Built-in Audio:playback_FR\t[active]

Video
 ├─ Devices:
 │      40. FaceTime HD Camera                  [v4l2]
 │
 ├─ Sinks:
 │      90. Virtual Video Sink                  [vol: 1.00]
 │
 ├─ Sources:
 │  *   91. FaceTime HD Camera (V4L2)           [vol: 1.00]
 │
 └─ Streams:

Settings
 └─ Default Configured Devices:
         0. Audio/Sink    alsa_output.pci-0000_00_1f.3.analog-stereo
         1. Audio/Source  alsa_input.pci-0000_00_1f.3.analog-stereo
";

        let (sinks, sources) = parse_wpctl_status(output);
        assert_eq!(
            sinks,
            vec![
                AudioNode {
                    id: 52,
                    name: "Built-in Audio Analog Stereo".into(),
                    is_default: true,
                },
                AudioNode {
                    id: 61,
                    name: "WH-1000XM4: Bluetooth (A2DP Sink)".into(),
                    is_default: false,
                },
            ]
        );
        assert_eq!(
            sources,
            vec![
                AudioNode {
                    id: 53,
                    name: "Built-in Audio Analog Stereo".into(),
                    is_default: true,
                },
                AudioNode {
                    id: 62,
                    name: "BlueZ Headset: Hands-Free (CVSD)".into(),
                    is_default: false,
                },
            ]
        );
    }

    #[test]
    fn parse_wpctl_status_wireplumber_0_5_with_filters_and_video() {
        let output = "\
PipeWire 'pipewire-0' [1.2.5, user@host, cookie:987654321]
 └─ Clients:
        32. WirePlumber                         [1.2.5, user@host, pid:1001]
        33. WirePlumber [export]                [1.2.5, user@host, pid:1001]

Audio
 ├─ Devices:
 │      42. Apple Silicon Audio                 [alsa]
 │      58. Sony WH-1000XM5                     [bluez5]
 │
 ├─ Sinks:
 │      47. Apple Silicon Speakers              [vol: 0.55]
 │  *   64. Sony WH-1000XM5 [LDAC]: Stereo (A2DP: 24-bit) [vol: 0.72]
 │      68. HDMI / DisplayPort 1 Output         [vol: 0.40 MUTED]
 │      69. Null Output Without Volume
 │
 ├─ Sources:
 │      48. Apple Silicon Internal Microphone   [vol: 0.85]
 │  *   65. USB Audio: Mic (Mono)               [vol: 0.60 MUTED]
 │
 ├─ Filters:
 │    - filter-chain-1234-56                    [Audio/Sink]
 │      49. Noise Canceling Source              [Audio/Source]
 │
 └─ Streams:
        80. Chromium
             81. output_FL       > Sony WH-1000XM5:playback_FL\t[active]

Video
 ├─ Sinks:
 │      95. Dummy Video Sink
 │
 ├─ Sources:
 │  *   96. Apple FaceTime HD (V4L2)
 │
 └─ Streams:

Settings
 └─ Default Configured Devices:
         0. Audio/Sink    bluez_output.11_22_33_44_55_66.1
         1. Audio/Source  alsa_input.usb-Mic-00.mono-fallback
";

        let (sinks, sources) = parse_wpctl_status(output);
        assert_eq!(
            sinks,
            vec![
                AudioNode {
                    id: 47,
                    name: "Apple Silicon Speakers".into(),
                    is_default: false,
                },
                AudioNode {
                    id: 64,
                    name: "Sony WH-1000XM5 [LDAC]: Stereo (A2DP: 24-bit)".into(),
                    is_default: true,
                },
                AudioNode {
                    id: 68,
                    name: "HDMI / DisplayPort 1 Output".into(),
                    is_default: false,
                },
                AudioNode {
                    id: 69,
                    name: "Null Output Without Volume".into(),
                    is_default: false,
                },
            ]
        );
        assert_eq!(
            sources,
            vec![
                AudioNode {
                    id: 48,
                    name: "Apple Silicon Internal Microphone".into(),
                    is_default: false,
                },
                AudioNode {
                    id: 65,
                    name: "USB Audio: Mic (Mono)".into(),
                    is_default: true,
                },
            ]
        );
    }

    #[test]
    fn parse_wpctl_status_edge_cases() {
        assert_eq!(parse_wpctl_status(""), (vec![], vec![]));
        assert_eq!(
            parse_wpctl_status("Video\n ├─ Sinks:\n │  *  10. Cam Sink [vol: 1.00]\n"),
            (vec![], vec![])
        );

        let tricky = "\
Audio
 ├─ Sinks:
 │  *   10. foo.bar.sink: [vol: 0.50]
 │      abc. malformed line without id
 │      11. [vol: 0.50]
 │      12.
 │      +13. plus sign id [vol: 0.50]
 │      14.no space after dot
 │      15. Kept After Malformed [vol: 0.25 MUTED]
 │      16. Unclosed Bracket [vol: 0.50
 └─ Streams:
        20. App Stream
";
        let (sinks, sources) = parse_wpctl_status(tricky);
        assert_eq!(
            sinks,
            vec![
                AudioNode {
                    id: 10,
                    name: "foo.bar.sink:".into(),
                    is_default: true,
                },
                AudioNode {
                    id: 15,
                    name: "Kept After Malformed".into(),
                    is_default: false,
                },
                AudioNode {
                    id: 16,
                    name: "Unclosed Bracket [vol: 0.50".into(),
                    is_default: false,
                },
            ]
        );
        assert!(sources.is_empty());
    }

    #[test]
    fn parse_wpctl_volume_cases() {
        assert_eq!(parse_wpctl_volume("Volume: 0.42\n"), Some((0.42, false)));
        assert_eq!(
            parse_wpctl_volume("Volume: 0.85 [MUTED]\n"),
            Some((0.85, true))
        );
        assert_eq!(parse_wpctl_volume("Volume: 0.00\n"), Some((0.0, false)));
        assert_eq!(
            parse_wpctl_volume("Volume: 0.00 [MUTED]\n"),
            Some((0.0, true))
        );
        assert_eq!(
            parse_wpctl_volume("  Volume:   0.65   [MUTED]\r\n"),
            Some((0.65, true))
        );
        assert_eq!(parse_wpctl_volume("Volume: 1.50\n"), Some((1.0, false)));
        assert_eq!(parse_wpctl_volume("Volume: -0.25\n"), Some((0.0, false)));

        assert_eq!(parse_wpctl_volume(""), None);
        assert_eq!(parse_wpctl_volume("   \n"), None);
        assert_eq!(parse_wpctl_volume("Volume:"), None);
        assert_eq!(parse_wpctl_volume("Volume: abc"), None);
        assert_eq!(parse_wpctl_volume("Volume: NaN"), None);
        assert_eq!(parse_wpctl_volume("Volume: inf"), None);
        assert_eq!(parse_wpctl_volume("Volume: 0.50 extra"), None);
        assert_eq!(parse_wpctl_volume("Volume: 0.50 [OTHER]"), None);
        assert_eq!(parse_wpctl_volume("0.50"), None);
    }

    #[test]
    fn volume_and_delta_arg_formatting() {
        assert_eq!(format_volume_arg(0.654), "0.65");
        assert_eq!(format_volume_arg(1.5), "1.00");
        assert_eq!(format_volume_arg(-0.2), "0.00");
        assert_eq!(format_volume_arg(f32::NAN), "0.00");
        assert_eq!(format_volume_arg(f32::INFINITY), "1.00");
        assert_eq!(format_volume_arg(f32::NEG_INFINITY), "0.00");

        assert_eq!(format_delta_arg(0.05), Some("5%+".into()));
        assert_eq!(format_delta_arg(-0.05), Some("5%-".into()));
        assert_eq!(format_delta_arg(0.001), Some("1%+".into()));
        assert_eq!(format_delta_arg(-0.001), Some("1%-".into()));
        assert_eq!(format_delta_arg(2.0), Some("100%+".into()));
        assert_eq!(format_delta_arg(0.0), None);
        assert_eq!(format_delta_arg(f32::NAN), None);
        assert_eq!(format_delta_arg(f32::INFINITY), None);
    }

    #[tokio::test]
    async fn adjust_sink_volume_zero_delta_is_noop() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let audio = WpctlAudio::new(tx);
        audio.adjust_sink_volume(0.0).await.unwrap();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn pending_volume_merges_changes_into_one_write() {
        let mut pending = PendingVolume::default();
        assert_eq!(pending.take_arg(), None);

        // Drag: only the latest value matters.
        pending.set(0.30);
        pending.set(0.42);
        assert_eq!(pending.take_arg().as_deref(), Some("0.42"));
        assert_eq!(pending, PendingVolume::default());

        // Scroll: steps add up, and opposite steps cancel out.
        for _ in 0..6 {
            pending.adjust(0.05);
        }
        assert_eq!(pending.take_arg().as_deref(), Some("30%+"));
        pending.adjust(0.05);
        pending.adjust(-0.05);
        assert_eq!(pending.take_arg(), None);

        // A step on top of a waiting value moves that value; a new value replaces waiting steps.
        pending.set(0.97);
        pending.adjust(0.05);
        assert_eq!(pending.take_arg().as_deref(), Some("1.00"));
        pending.adjust(0.05);
        pending.set(0.20);
        assert_eq!(pending.take_arg().as_deref(), Some("0.20"));
    }
}
