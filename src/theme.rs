use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tiny_skia::Color;

/// Complete theme and script configuration for `labbar`.
///
/// Loaded from `~/.config/labbar/theme.toml` with compiled-in dark + coral defaults.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Theme {
    pub bar: BarGeometry,
    pub font: FontConfig,
    pub colors: ColorPalette,
    pub scripts: ScriptsConfig,
}

impl Theme {
    /// Loads theme overrides from `$XDG_CONFIG_HOME/labbar/theme.toml`, falling back to
    /// `$HOME/.config/labbar/theme.toml` and then compiled-in defaults.
    pub fn load() -> Self {
        let Some(path) = default_config_path_from(
            std::env::var_os("XDG_CONFIG_HOME").as_deref(),
            std::env::var_os("HOME").as_deref(),
        ) else {
            return Self::default();
        };
        Self::load_from_path(&path)
    }

    /// Loads theme overrides from `path`, falling back to [`Theme::default`].
    ///
    /// Missing files return defaults silently; unreadable files and malformed TOML log a warning
    /// via `log::warn!` and never panic.
    pub fn load_from_path(path: &Path) -> Self {
        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(err) => {
                log::warn!("failed to read theme config `{}`: {err}", path.display());
                return Self::default();
            }
        };

        match toml::from_str::<Self>(&contents) {
            Ok(theme) => theme,
            Err(err) => {
                log::warn!("failed to parse theme config `{}`: {err}", path.display());
                Self::default()
            }
        }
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
#[serde(default)]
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
#[serde(default)]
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
#[serde(default)]
pub struct ColorPalette {
    pub bg: String,
    pub hover: String,
    pub border: String,
    pub fg: String,
    pub muted: String,
    pub accent: String,
    pub green: String,
    pub amber: String,
    pub red: String,
}

impl Default for ColorPalette {
    fn default() -> Self {
        Self {
            bg: "#16161e".to_owned(),
            hover: "#2a2c3a".to_owned(),
            border: "#2a2c3a".to_owned(),
            fg: "#e6e6ef".to_owned(),
            muted: "#8a8ca0".to_owned(),
            accent: "#ff7f6b".to_owned(),
            green: "#9ece6a".to_owned(),
            amber: "#e0af68".to_owned(),
            red: "#f7768e".to_owned(),
        }
    }
}

impl ColorPalette {
    pub fn bg_color(&self) -> RgbaColor {
        parse_hex_color(&self.bg).unwrap_or(RgbaColor::rgb(0x16, 0x16, 0x1e))
    }

    pub fn hover_color(&self) -> RgbaColor {
        parse_hex_color(&self.hover).unwrap_or(RgbaColor::rgb(0x2a, 0x2c, 0x3a))
    }

    pub fn border_color(&self) -> RgbaColor {
        parse_hex_color(&self.border).unwrap_or(RgbaColor::rgb(0x2a, 0x2c, 0x3a))
    }

    pub fn fg_color(&self) -> RgbaColor {
        parse_hex_color(&self.fg).unwrap_or(RgbaColor::rgb(0xe6, 0xe6, 0xef))
    }

    pub fn muted_color(&self) -> RgbaColor {
        parse_hex_color(&self.muted).unwrap_or(RgbaColor::rgb(0x8a, 0x8c, 0xa0))
    }

    pub fn accent_color(&self) -> RgbaColor {
        parse_hex_color(&self.accent).unwrap_or(RgbaColor::rgb(0xff, 0x7f, 0x6b))
    }

    pub fn green_color(&self) -> RgbaColor {
        parse_hex_color(&self.green).unwrap_or(RgbaColor::rgb(0x9e, 0xce, 0x6a))
    }

    pub fn amber_color(&self) -> RgbaColor {
        parse_hex_color(&self.amber).unwrap_or(RgbaColor::rgb(0xe0, 0xaf, 0x68))
    }

    pub fn red_color(&self) -> RgbaColor {
        parse_hex_color(&self.red).unwrap_or(RgbaColor::rgb(0xf7, 0x76, 0x8e))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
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

impl ScriptsConfig {
    /// Returns a copy with leading `~/` expanded in every script path via `$HOME`.
    pub fn expanded(&self) -> Self {
        Self {
            launcher: expand_tilde(&self.launcher),
            notifications: expand_tilde(&self.notifications),
            osd: expand_tilde(&self.osd),
            screenshot: expand_tilde(&self.screenshot),
            scale: expand_tilde(&self.scale),
            keybinds: expand_tilde(&self.keybinds),
            lock: expand_tilde(&self.lock),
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
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = home.filter(|h| !h.is_empty()) {
            let base = home.trim_end_matches('/');
            return format!("{base}/{rest}");
        }
    }
    path.to_owned()
}

/// Non-premultiplied 8-bit sRGBA color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

    /// Converts to `cosmic_text::Color`.
    pub fn to_cosmic(self) -> cosmic_text::Color {
        cosmic_text::Color::rgba(self.r, self.g, self.b, self.a)
    }
}

/// Parses `#RRGGBB` or `#RRGGBBAA` (with or without leading `#`) into `RgbaColor`.
pub fn parse_hex_color(input: &str) -> Option<RgbaColor> {
    let hex = input.trim().strip_prefix('#').unwrap_or(input.trim());
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some(RgbaColor::rgb(r, g, b))
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some(RgbaColor::rgba(r, g, b, a))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_theme_matches_example_toml() {
        let example = include_str!("../config/theme.toml");
        let parsed: Theme = toml::from_str(example).expect("config/theme.toml must be valid TOML");
        assert_eq!(parsed, Theme::default());
        assert_eq!(parsed.exclusive_zone(), 36);
        assert_eq!(
            parsed.colors.accent_color(),
            RgbaColor::rgb(0xff, 0x7f, 0x6b)
        );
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
        assert_eq!(parse_hex_color("#12345"), None);
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "labbar-theme-test-{}-{}-{label}",
                std::process::id(),
                id
            ));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn load_from_path_missing_returns_default() {
        let dir = TempDir::new("missing");
        let missing = dir.path().join("does-not-exist.toml");
        assert_eq!(Theme::load_from_path(&missing), Theme::default());
    }

    #[test]
    fn load_from_path_partial_overrides_preserve_defaults() {
        let dir = TempDir::new("partial");
        let file = dir.path().join("theme.toml");
        std::fs::write(
            &file,
            r##"
[colors]
accent = "#aabbcc"

[bar]
height = 42

[scripts]
osd = "~/bin/my-osd.sh"
"##,
        )
        .expect("write partial theme");

        let loaded = Theme::load_from_path(&file);
        let mut expected = Theme::default();
        expected.colors.accent = "#aabbcc".to_owned();
        expected.bar.height = 42;
        expected.scripts.osd = "~/bin/my-osd.sh".to_owned();
        assert_eq!(loaded, expected);
        assert_eq!(loaded.exclusive_zone(), 48);
        assert_eq!(loaded.colors.bg_color(), Theme::default().colors.bg_color());
    }

    #[test]
    fn load_from_path_malformed_falls_back_to_default() {
        let dir = TempDir::new("malformed");
        let file = dir.path().join("theme.toml");
        std::fs::write(&file, "[colors\naccent = \"#ff0000").expect("write malformed theme");
        assert_eq!(Theme::load_from_path(&file), Theme::default());

        // Type mismatch should also fall back safely without panicking.
        std::fs::write(&file, "[bar]\nheight = \"tall\"\n").expect("write wrong-type theme");
        assert_eq!(Theme::load_from_path(&file), Theme::default());
    }

    #[test]
    fn load_from_path_directory_falls_back_to_default() {
        let dir = TempDir::new("isdir");
        assert_eq!(Theme::load_from_path(dir.path()), Theme::default());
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

    #[test]
    fn scripts_config_expanded_matches_expand_tilde() {
        let scripts = ScriptsConfig::default();
        let expanded = scripts.expanded();
        assert_eq!(expanded.launcher, expand_tilde(&scripts.launcher));
        assert_eq!(expanded.notifications, expand_tilde(&scripts.notifications));
        assert_eq!(expanded.osd, expand_tilde(&scripts.osd));
        assert_eq!(expanded.screenshot, expand_tilde(&scripts.screenshot));
        assert_eq!(expanded.scale, expand_tilde(&scripts.scale));
        assert_eq!(expanded.keybinds, expand_tilde(&scripts.keybinds));
        assert_eq!(expanded.lock, expand_tilde(&scripts.lock));
    }
}
