use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tiny_skia::Color;
use toml::{Table, Value};

/// Complete theme and script configuration for `labbar`.
///
/// Loaded from `~/.config/labbar/theme.toml` with compiled-in dark + coral defaults.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Theme {
    pub bar: BarGeometry,
    pub font: FontConfig,
    pub colors: ColorPalette,
    pub scripts: ScriptsConfig,
}

impl Theme {
    /// Loads theme overrides from `$XDG_CONFIG_HOME/labbar/theme.toml`, falling back to
    /// `$HOME/.config/labbar/theme.toml` and then compiled-in defaults.
    ///
    /// Also returns what is wrong with the file, in words for the user.
    pub fn load() -> (Self, Vec<String>) {
        let path = default_config_path_from(
            std::env::var_os("XDG_CONFIG_HOME").as_deref(),
            std::env::var_os("HOME").as_deref(),
        );
        path.map_or_else(Default::default, |path| Self::load_from_path(&path))
    }

    fn load_from_path(path: &Path) -> (Self, Vec<String>) {
        match std::fs::read_to_string(path) {
            Ok(contents) => Self::parse(&contents),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Default::default(),
            Err(err) => (Self::default(), vec![err.to_string()]),
        }
    }

    /// Applies the settings in `contents` to the defaults one by one, so that a mistake in one of
    /// them does not affect the others.
    fn parse(contents: &str) -> (Self, Vec<String>) {
        let mut theme = Self::default();
        let given: Table = match contents.parse() {
            Ok(given) => given,
            Err(err) => {
                // The message alone does not say where the mistake is, but the first line does.
                let location = err.to_string();
                let location = location.lines().next().unwrap_or_default();
                return (theme, vec![format!("{location}: {}", err.message())]);
            }
        };

        let mut merged = Table::try_from(&theme).expect("the default theme is valid TOML");
        let mut problems = Vec::new();
        for (section, settings) in given {
            let (Some(Value::Table(known)), Value::Table(settings)) =
                (merged.get(&section).cloned(), settings)
            else {
                problems.push(format!("`{section}` is not a section of the theme"));
                continue;
            };
            for (key, value) in settings {
                if !known.contains_key(&key) {
                    problems.push(format!("`{section}.{key}` does not exist"));
                    continue;
                }
                let mut candidate = merged.clone();
                candidate[&section][&key] = value;
                match candidate.clone().try_into() {
                    Ok(changed) => (theme, merged) = (changed, candidate),
                    Err(err) => problems.push(format!("`{section}.{key}`: {}", err.message())),
                }
            }
        }
        (theme, problems)
    }

    /// Logical exclusive zone reserved at the top edge (`pill height + top margin`).
    pub fn exclusive_zone(&self) -> u32 {
        self.bar.height.saturating_add(self.bar.margin_top)
    }

    /// Logical height of the top bar layer surface (`margin_top + pill height`).
    pub fn bar_surface_height(&self) -> u32 {
        self.exclusive_zone()
    }
}

fn default_config_path_from(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(dir) = xdg_config_home.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("labbar").join("theme.toml"));
    }
    home.filter(|v| !v.is_empty()).map(|dir| {
        PathBuf::from(dir)
            .join(".config")
            .join("labbar")
            .join("theme.toml")
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BarGeometry {
    pub height: u32,
    pub margin_top: u32,
    pub margin_x: u32,
    pub pill_gap: u32,
    pub pill_radius: f32,
    pub pill_padding_x: u32,
    pub workspace_padding_x: u32,
    pub cluster_item_padding_x: u32,
    pub alpha: f32,
}

impl Default for BarGeometry {
    fn default() -> Self {
        Self {
            height: 30,
            margin_top: 6,
            margin_x: 8,
            pill_gap: 6,
            pill_radius: 10.0,
            pill_padding_x: 11,
            workspace_padding_x: 3,
            cluster_item_padding_x: 7,
            alpha: 0.92,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FontConfig {
    pub family: String,
    pub icon_family: String,
    pub brand_icon_family: String,
    pub size: f32,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            family: "sans-serif".to_owned(),
            icon_family: "Font Awesome 6 Free".to_owned(),
            brand_icon_family: "Font Awesome 6 Brands".to_owned(),
            size: 13.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ColorPalette {
    pub bg: RgbaColor,
    pub hover: RgbaColor,
    pub border: RgbaColor,
    pub fg: RgbaColor,
    pub muted: RgbaColor,
    pub accent: RgbaColor,
    pub green: RgbaColor,
    pub amber: RgbaColor,
    pub red: RgbaColor,
}

impl Default for ColorPalette {
    fn default() -> Self {
        Self {
            bg: RgbaColor::rgb(0x16, 0x16, 0x1e),
            hover: RgbaColor::rgb(0x2a, 0x2c, 0x3a),
            border: RgbaColor::rgb(0x2a, 0x2c, 0x3a),
            fg: RgbaColor::rgb(0xe6, 0xe6, 0xef),
            muted: RgbaColor::rgb(0x8a, 0x8c, 0xa0),
            accent: RgbaColor::rgb(0xff, 0x7f, 0x6b),
            green: RgbaColor::rgb(0x9e, 0xce, 0x6a),
            amber: RgbaColor::rgb(0xe0, 0xaf, 0x68),
            red: RgbaColor::rgb(0xf7, 0x76, 0x8e),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScriptsConfig {
    pub launcher: String,
    pub notifications: String,
    pub osd: String,
    pub screenshot: String,
    pub scale: String,
    pub keybinds: String,
    pub lock: String,
}

impl Default for ScriptsConfig {
    fn default() -> Self {
        Self {
            launcher: "fuzzel".to_owned(),
            notifications: "~/.config/labwc/scripts/notifications.sh".to_owned(),
            osd: "~/.config/labwc/scripts/osd.sh".to_owned(),
            screenshot: "~/.config/labwc/scripts/screenshot.sh".to_owned(),
            scale: "~/.config/labwc/scripts/scale.sh".to_owned(),
            keybinds: "~/.config/labwc/scripts/keybinds.sh".to_owned(),
            lock: "~/.config/labwc/scripts/lock.sh".to_owned(),
        }
    }
}

/// Expands a leading `~/` prefix using `$HOME`.
///
/// Paths without a leading `~/` (or when `$HOME` is unset/empty) are returned unchanged.
pub fn expand_tilde(path: &str) -> String {
    let home = std::env::var("HOME").ok();
    expand_tilde_with_home(path, home.as_deref())
}

fn expand_tilde_with_home(path: &str, home: Option<&str>) -> String {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = home.filter(|h| !h.is_empty())
    {
        let base = home.trim_end_matches('/');
        return format!("{base}/{rest}");
    }
    path.to_owned()
}

/// Non-premultiplied 8-bit sRGBA color, written as `#rrggbb` or `#rrggbbaa` in the theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RgbaColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl RgbaColor {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Returns a copy with alpha scaled by `alpha` (`0.0..=1.0`).
    pub fn with_alpha(self, alpha: f32) -> Self {
        let clamped = alpha.clamp(0.0, 1.0);
        let a = ((self.a as f32) * clamped).round() as u8;
        Self { a, ..self }
    }

    /// Converts to `tiny_skia::Color`.
    pub fn to_tiny_skia(self) -> Color {
        Color::from_rgba8(self.r, self.g, self.b, self.a)
    }
}

impl TryFrom<String> for RgbaColor {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        parse_hex_color(&text).ok_or_else(|| format!("\"{text}\" is not a color like #ff7f6b"))
    }
}

impl From<RgbaColor> for String {
    fn from(RgbaColor { r, g, b, a }: RgbaColor) -> Self {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

/// Parses `#RRGGBB` or `#RRGGBBAA` (with or without leading `#`) into `RgbaColor`.
fn parse_hex_color(input: &str) -> Option<RgbaColor> {
    let input = input.trim();
    let hex = input.strip_prefix('#').unwrap_or(input);
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    let [r, g, b, a] = match hex.len() {
        6 => ((value << 8) | 0xff).to_be_bytes(),
        8 => value.to_be_bytes(),
        _ => return None,
    };
    Some(RgbaColor::rgba(r, g, b, a))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_theme_matches_example_toml() {
        let example = include_str!("../config/theme.toml");
        let (parsed, problems) = Theme::parse(example);
        assert_eq!(problems, [""; 0]);
        assert_eq!(parsed, Theme::default());
        assert_eq!(parsed.exclusive_zone(), 36);
        assert_eq!(parsed.colors.accent, RgbaColor::rgb(0xff, 0x7f, 0x6b));
    }

    #[test]
    fn hex_color_parser_handles_rgb_and_rgba() {
        assert_eq!(
            parse_hex_color("#ff7f6b"),
            Some(RgbaColor::rgb(255, 127, 107))
        );
        assert_eq!(
            parse_hex_color("16161eeb"),
            Some(RgbaColor::rgba(0x16, 0x16, 0x1e, 0xeb))
        );
        assert_eq!(parse_hex_color("#zzz"), None);
        for bad in ["", "#", "#12345", "#123456789", "+12345", "#ff7f6é", "ééé"] {
            assert_eq!(parse_hex_color(bad), None, "{bad}");
        }
        let color = RgbaColor::rgba(1, 2, 3, 0xab);
        assert_eq!(parse_hex_color(&String::from(color)), Some(color));
    }

    #[test]
    fn missing_file_is_fine_but_an_unreadable_one_is_reported() {
        let dir = std::env::temp_dir();
        let missing = dir.join(format!("labbar-no-such-theme-{}.toml", std::process::id()));
        assert_eq!(Theme::load_from_path(&missing), Default::default());

        let (theme, problems) = Theme::load_from_path(&dir);
        assert_eq!(theme, Theme::default());
        assert_eq!(problems.len(), 1);
    }

    #[test]
    fn overrides_keep_the_other_defaults() {
        let (theme, problems) = Theme::parse(
            r##"
[colors]
accent = "#aabbcc"

[bar]
height = 42
pill_radius = 4

[scripts]
osd = "~/bin/my-osd.sh"
"##,
        );
        let mut expected = Theme::default();
        expected.colors.accent = RgbaColor::rgb(0xaa, 0xbb, 0xcc);
        expected.bar.height = 42;
        expected.bar.pill_radius = 4.0;
        expected.scripts.osd = "~/bin/my-osd.sh".to_owned();
        assert_eq!(theme, expected);
        assert_eq!(theme.exclusive_zone(), 48);
        assert_eq!(problems, [""; 0]);
    }

    #[test]
    fn a_mistake_is_reported_and_only_affects_its_own_setting() {
        let (theme, problems) = Theme::parse(
            r##"
[colors]
accent = "#ff7f6é"
fg = "#ffffff"
backgroud = "#000000"

[bar]
height = "tall"
margin_x = 4

[colours]
bg = "#000000"
"##,
        );
        let mut expected = Theme::default();
        expected.colors.fg = RgbaColor::rgb(0xff, 0xff, 0xff);
        expected.bar.margin_x = 4;
        assert_eq!(theme, expected);

        assert_eq!(problems.len(), 4, "{problems:?}");
        for part in [
            "`colors.accent`: \"#ff7f6é\" is not a color",
            "`colors.backgroud` does not exist",
            "`bar.height`: ",
            "`colours` is not a section",
        ] {
            assert!(
                problems.iter().any(|problem| problem.starts_with(part)),
                "{part} in {problems:?}"
            );
        }
    }

    #[test]
    fn broken_toml_is_reported_with_its_place() {
        let (theme, problems) = Theme::parse("[colors\naccent = \"#ff0000\"");
        assert_eq!(theme, Theme::default());
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("line 1"), "{problems:?}");
    }

    #[test]
    fn default_config_path_prefers_xdg_then_home() {
        assert_eq!(
            default_config_path_from(Some(OsStr::new("/tmp/xdg")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/tmp/xdg/labbar/theme.toml"))
        );
        assert_eq!(
            default_config_path_from(Some(OsStr::new("")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/labbar/theme.toml"))
        );
        assert_eq!(
            default_config_path_from(None, Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/labbar/theme.toml"))
        );
        assert_eq!(default_config_path_from(None, None), None);
    }

    #[test]
    fn expand_tilde_handles_home_and_non_tilde_paths() {
        assert_eq!(
            expand_tilde_with_home("~/.config/labwc/scripts/osd.sh", Some("/home/alice")),
            "/home/alice/.config/labwc/scripts/osd.sh"
        );
        assert_eq!(
            expand_tilde_with_home("~/bin/osd.sh", Some("/home/alice/")),
            "/home/alice/bin/osd.sh"
        );
        assert_eq!(
            expand_tilde_with_home("~/bin/osd.sh", Some("/")),
            "/bin/osd.sh"
        );
        assert_eq!(expand_tilde_with_home("~/bin/osd.sh", None), "~/bin/osd.sh");
        assert_eq!(
            expand_tilde_with_home("~/bin/osd.sh", Some("")),
            "~/bin/osd.sh"
        );
        assert_eq!(
            expand_tilde_with_home("/usr/bin/fuzzel", Some("/home/alice")),
            "/usr/bin/fuzzel"
        );
        assert_eq!(
            expand_tilde_with_home("fuzzel", Some("/home/alice")),
            "fuzzel"
        );
        assert_eq!(
            expand_tilde_with_home("~bob/bin/osd.sh", Some("/home/alice")),
            "~bob/bin/osd.sh"
        );
    }
}
