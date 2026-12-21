use std::collections::HashMap;
use std::ffi::OsStr;
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::imageops::FilterType;
use tiny_skia::{Pixmap, PremultipliedColorU8, Transform};

/// Default maximum number of `(app_id, phys_px)` entries retained in [`IconCache`].
pub const DEFAULT_MAX_ENTRIES: usize = 64;

/// Bounded LRU cache mapping `(app_id, phys_px)` to CPU-rasterized application icons.
///
/// Negative misses (`None`) are cached alongside hits so missing icons never trigger repeated
/// filesystem scans on redraw. Desktop entry `app_id -> Icon=` lookups are cached separately so
/// display scale changes can drop rasterized pixmaps via [`IconCache::clear_pixmaps`] without
/// re-scanning `.desktop` directories.
pub struct IconCache {
    pixmaps: LruMap<(String, u32), Option<Arc<Pixmap>>>,
    desktop_icons: LruMap<String, Option<String>>,
    app_dirs: Vec<PathBuf>,
}

impl Default for IconCache {
    fn default() -> Self {
        Self::new()
    }
}

impl IconCache {
    /// Creates an icon cache with [`DEFAULT_MAX_ENTRIES`] capacity.
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_MAX_ENTRIES)
    }

    /// Creates an icon cache holding at most `max_entries` rasterized icon entries.
    pub fn with_capacity(max_entries: usize) -> Self {
        let app_dirs = collect_desktop_dirs_from(
            std::env::var_os("XDG_DATA_HOME").as_deref(),
            std::env::var_os("HOME").as_deref(),
            std::env::var_os("XDG_DATA_DIRS").as_deref(),
        );
        Self::with_app_dirs(max_entries, app_dirs)
    }

    fn with_app_dirs(max_entries: usize, app_dirs: Vec<PathBuf>) -> Self {
        let desktop_capacity = if max_entries == 0 {
            0
        } else {
            max_entries.max(DEFAULT_MAX_ENTRIES)
        };
        Self {
            pixmaps: LruMap::new(max_entries),
            desktop_icons: LruMap::new(desktop_capacity),
            app_dirs,
        }
    }

    /// Returns the cached or freshly rasterized square `phys_px x phys_px` icon for `app_id`.
    ///
    /// Both successful lookups and misses are cached under `(app_id, phys_px)`.
    pub fn get_or_load(
        &mut self,
        app_id: &str,
        logical_px: u32,
        scale: f32,
    ) -> Option<Arc<Pixmap>> {
        if app_id.trim().is_empty() || logical_px == 0 {
            return None;
        }
        let scale = if scale.is_finite() {
            scale.max(0.5)
        } else {
            1.0
        };
        let phys_px = ((logical_px as f32) * scale).round().max(1.0) as u32;
        let key = (app_id.to_owned(), phys_px);

        if let Some(cached) = self.pixmaps.get(&key) {
            return cached.clone();
        }

        let icon_name = self.lookup_desktop_icon_name(app_id);
        let loaded = find_icon_path(app_id, icon_name.as_deref(), logical_px, scale)
            .and_then(|path| load_icon_pixmap(&path, phys_px))
            .map(Arc::new);

        self.pixmaps.insert(key, loaded.clone());
        loaded
    }

    /// Drops all cached rasterized pixmaps while keeping `.desktop` `app_id -> Icon=` mappings.
    ///
    /// Call this when the output scale factor changes.
    pub fn clear_pixmaps(&mut self) {
        self.pixmaps.clear();
    }

    fn lookup_desktop_icon_name(&mut self, app_id: &str) -> Option<String> {
        let key = app_id.to_owned();
        if let Some(cached) = self.desktop_icons.get(&key) {
            return cached.clone();
        }
        let resolved = resolve_desktop_icon_name(app_id, &self.app_dirs);
        self.desktop_icons.insert(key, resolved.clone());
        resolved
    }
}

/// Simple bounded LRU map backed by a `HashMap` and monotonic access stamp.
struct LruMap<K, V> {
    capacity: usize,
    clock: u64,
    entries: HashMap<K, (V, u64)>,
}

impl<K, V> LruMap<K, V>
where
    K: Eq + Hash + Clone,
{
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            clock: 0,
            entries: HashMap::new(),
        }
    }

    fn tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn get(&mut self, key: &K) -> Option<&V> {
        if self.capacity == 0 {
            return None;
        }
        let stamp = self.tick();
        let entry = self.entries.get_mut(key)?;
        entry.1 = stamp;
        Some(&entry.0)
    }

    fn insert(&mut self, key: K, value: V) {
        if self.capacity == 0 {
            return;
        }
        let stamp = self.tick();
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.0 = value;
            entry.1 = stamp;
            return;
        }
        while self.entries.len() >= self.capacity {
            let lru_key = self
                .entries
                .iter()
                .min_by_key(|(_, (_, last_used))| *last_used)
                .map(|(k, _)| k.clone());
            match lru_key {
                Some(k) => {
                    self.entries.remove(&k);
                }
                None => break,
            }
        }
        self.entries.insert(key, (value, stamp));
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn contains_key(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct DesktopEntryInfo {
    icon: Option<String>,
    startup_wm_class: Option<String>,
}

fn collect_desktop_dirs_from(
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
    xdg_data_dirs: Option<&OsStr>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Some(data_home) = xdg_data_home.filter(|v| !v.is_empty()) {
        push_unique(&mut dirs, PathBuf::from(data_home).join("applications"));
    } else if let Some(home_dir) = home.filter(|v| !v.is_empty()) {
        push_unique(
            &mut dirs,
            PathBuf::from(home_dir)
                .join(".local")
                .join("share")
                .join("applications"),
        );
    }

    let data_dirs = xdg_data_dirs
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| OsStr::new("/usr/local/share:/usr/share"));
    for base in std::env::split_paths(data_dirs) {
        if !base.as_os_str().is_empty() {
            push_unique(&mut dirs, base.join("applications"));
        }
    }

    dirs
}

fn push_unique(dirs: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !dirs.contains(&candidate) {
        dirs.push(candidate);
    }
}

fn is_safe_desktop_stem(app_id: &str) -> bool {
    !app_id.is_empty()
        && app_id != "."
        && app_id != ".."
        && !app_id.contains('/')
        && !app_id.contains('\\')
        && !app_id.contains('\0')
}

/// Parses `Icon=` and `StartupWMClass=` from the `[Desktop Entry]` section only.
fn parse_desktop_entry(contents: &str) -> DesktopEntryInfo {
    let mut info = DesktopEntryInfo::default();
    let mut in_desktop_entry = false;

    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_desktop_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        if val.is_empty() {
            continue;
        }
        match key {
            "Icon" if info.icon.is_none() => {
                info.icon = Some(val.to_owned());
            }
            "StartupWMClass" if info.startup_wm_class.is_none() => {
                info.startup_wm_class = Some(val.to_owned());
            }
            _ => {}
        }
    }

    info
}

fn read_desktop_entry(path: &Path) -> Option<DesktopEntryInfo> {
    let contents = std::fs::read_to_string(path).ok()?;
    Some(parse_desktop_entry(&contents))
}

fn resolve_desktop_icon_name(app_id: &str, app_dirs: &[PathBuf]) -> Option<String> {
    if app_id.trim().is_empty() {
        return None;
    }

    let app_id_lower = app_id.to_lowercase();

    // Pass 1: exact or lowercase `<app_id>.desktop` in XDG priority order.
    if is_safe_desktop_stem(app_id) {
        let exact_name = format!("{app_id}.desktop");
        let lower_name = format!("{app_id_lower}.desktop");
        let check_lower = lower_name != exact_name;

        for dir in app_dirs {
            if let Some(icon) = read_desktop_entry(&dir.join(&exact_name)).and_then(|e| e.icon) {
                return Some(icon);
            }
            if check_lower {
                if let Some(icon) = read_desktop_entry(&dir.join(&lower_name)).and_then(|e| e.icon)
                {
                    return Some(icon);
                }
            }
        }
    }

    // Pass 2: case-insensitive `StartupWMClass` match in `[Desktop Entry]`.
    for dir in app_dirs {
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = read_dir
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| {
                path.extension()
                    .and_then(OsStr::to_str)
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("desktop"))
            })
            .collect();
        entries.sort();

        for path in entries {
            let Some(info) = read_desktop_entry(&path) else {
                continue;
            };
            let matches_wm_class = info
                .startup_wm_class
                .as_deref()
                .is_some_and(|wm| wm.to_lowercase() == app_id_lower);
            if matches_wm_class {
                if let Some(icon) = info.icon {
                    return Some(icon);
                }
            }
        }
    }

    None
}

fn find_icon_path(
    app_id: &str,
    icon_name: Option<&str>,
    logical_px: u32,
    scale: f32,
) -> Option<PathBuf> {
    let size = logical_px.clamp(1, u16::MAX as u32) as u16;
    let scale_int = scale.round().clamp(1.0, u16::MAX as f32) as u16;

    if let Some(name) = icon_name {
        let candidate = Path::new(name);
        if candidate.is_absolute() {
            if candidate.is_file() {
                return Some(candidate.to_path_buf());
            }
        } else if let Some(found) = freedesktop_icons::lookup(name)
            .with_size(size)
            .with_scale(scale_int)
            .find()
        {
            return Some(found);
        }
    }

    if icon_name != Some(app_id) {
        return freedesktop_icons::lookup(app_id)
            .with_size(size)
            .with_scale(scale_int)
            .find();
    }

    None
}

fn load_icon_pixmap(path: &Path, phys_px: u32) -> Option<Pixmap> {
    let ext = path
        .extension()
        .and_then(OsStr::to_str)
        .map(str::to_ascii_lowercase);
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            log::debug!("failed to read icon `{}`: {err}", path.display());
            return None;
        }
    };

    match ext.as_deref() {
        Some("svg") | Some("svgz") => rasterize_svg(&bytes, phys_px),
        Some("png") => decode_png(&bytes, phys_px),
        _ => None,
    }
}

/// Rasterizes SVG or gzip-compressed SVGZ bytes into a centered, aspect-ratio-preserved
/// premultiplied `phys_px x phys_px` [`Pixmap`].
fn rasterize_svg(data: &[u8], phys_px: u32) -> Option<Pixmap> {
    if phys_px == 0 {
        return None;
    }
    let options = resvg::usvg::Options::default();
    let tree = match resvg::usvg::Tree::from_data(data, &options) {
        Ok(tree) => tree,
        Err(err) => {
            log::debug!("failed to parse SVG icon: {err}");
            return None;
        }
    };

    let src_size = tree.size();
    let src_w = src_size.width();
    let src_h = src_size.height();
    if src_w <= 0.0 || src_h <= 0.0 {
        return None;
    }

    let target = phys_px as f32;
    let fit = (target / src_w).min(target / src_h);
    let tx = (target - src_w * fit) * 0.5;
    let ty = (target - src_h * fit) * 0.5;
    let transform = Transform::from_scale(fit, fit).post_translate(tx, ty);

    let mut pixmap = Pixmap::new(phys_px, phys_px)?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(pixmap)
}

/// Decodes PNG bytes into a centered, aspect-ratio-preserved, premultiplied `phys_px x phys_px`
/// [`Pixmap`].
fn decode_png(data: &[u8], phys_px: u32) -> Option<Pixmap> {
    if phys_px == 0 {
        return None;
    }
    let img = match image::load_from_memory_with_format(data, image::ImageFormat::Png) {
        Ok(img) => img,
        Err(err) => {
            log::debug!("failed to decode PNG icon: {err}");
            return None;
        }
    };

    let src_w = img.width();
    let src_h = img.height();
    if src_w == 0 || src_h == 0 {
        return None;
    }

    let fit = (phys_px as f32 / src_w as f32).min(phys_px as f32 / src_h as f32);
    let dst_w = ((src_w as f32) * fit).round().clamp(1.0, phys_px as f32) as u32;
    let dst_h = ((src_h as f32) * fit).round().clamp(1.0, phys_px as f32) as u32;

    // Premultiply before resampling so transparent borders never bleed colored halos.
    let mut rgba = img.into_rgba8();
    for pixel in rgba.pixels_mut() {
        let a = pixel[3];
        pixel[0] = premul_channel(pixel[0], a);
        pixel[1] = premul_channel(pixel[1], a);
        pixel[2] = premul_channel(pixel[2], a);
    }

    let fitted = if src_w == dst_w && src_h == dst_h {
        rgba
    } else {
        image::imageops::resize(&rgba, dst_w, dst_h, FilterType::Triangle)
    };

    let mut pixmap = Pixmap::new(phys_px, phys_px)?;
    let offset_x = (phys_px - dst_w) / 2;
    let offset_y = (phys_px - dst_h) / 2;
    let pm_w = pixmap.width();
    let pixels = pixmap.pixels_mut();

    for y in 0..dst_h {
        let row_off = ((offset_y + y) * pm_w) as usize;
        for x in 0..dst_w {
            let p = fitted.get_pixel(x, y);
            let a = p[3];
            let dst = PremultipliedColorU8::from_rgba(p[0].min(a), p[1].min(a), p[2].min(a), a)?;
            pixels[row_off + (offset_x + x) as usize] = dst;
        }
    }

    Some(pixmap)
}

#[inline]
fn premul_channel(c: u8, a: u8) -> u8 {
    ((u16::from(c) * u16::from(a) + 127) / 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "labbar-icons-test-{}-{}-{label}",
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

    fn encode_png(rgba: image::RgbaImage) -> Vec<u8> {
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgba8(rgba)
            .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
            .expect("encode png");
        buf
    }

    fn sample_svg(width: u32, height: u32, fill: &str) -> String {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">
  <rect x="0" y="0" width="{width}" height="{height}" fill="{fill}"/>
</svg>"##
        )
    }

    #[test]
    fn desktop_parser_reads_desktop_entry_and_ignores_actions() {
        let contents = r#"
# Leading comment
[Desktop Action new-window]
Icon=wrong-action-icon
StartupWMClass=WrongClass

[Desktop Entry]
Name=My Browser
Icon=my-browser
StartupWMClass=MyBrowserClass
Icon[fr]=my-browser-fr

[Desktop Action private]
Icon=wrong-private-icon
StartupWMClass=WrongPrivateClass
"#;

        assert_eq!(
            parse_desktop_entry(contents),
            DesktopEntryInfo {
                icon: Some("my-browser".to_owned()),
                startup_wm_class: Some("MyBrowserClass".to_owned()),
            }
        );
    }

    #[test]
    fn desktop_parser_ignores_empty_values_and_localized_keys() {
        let contents = r#"
[Desktop Entry]
Icon=
Icon[de]=german-only
StartupWMClass =   FooApp
"#;

        assert_eq!(
            parse_desktop_entry(contents),
            DesktopEntryInfo {
                icon: None,
                startup_wm_class: Some("FooApp".to_owned()),
            }
        );
    }

    #[test]
    fn collect_desktop_dirs_follows_xdg_priority_and_fallbacks() {
        assert_eq!(
            collect_desktop_dirs_from(
                Some(OsStr::new("/xdg/data")),
                Some(OsStr::new("/home/alice")),
                Some(OsStr::new("/opt/share:/usr/share:/opt/share:")),
            ),
            vec![
                PathBuf::from("/xdg/data/applications"),
                PathBuf::from("/opt/share/applications"),
                PathBuf::from("/usr/share/applications"),
            ]
        );

        assert_eq!(
            collect_desktop_dirs_from(None, Some(OsStr::new("/home/alice")), None),
            vec![
                PathBuf::from("/home/alice/.local/share/applications"),
                PathBuf::from("/usr/local/share/applications"),
                PathBuf::from("/usr/share/applications"),
            ]
        );
    }

    #[test]
    fn resolve_desktop_icon_matches_exact_lowercase_and_wm_class() {
        let user_dir = TempDir::new("user-apps");
        let sys_dir = TempDir::new("sys-apps");

        // Exact override in user dir beats system dir.
        std::fs::write(
            user_dir.path().join("FooApp.desktop"),
            "[Desktop Entry]\nIcon=/tmp/user-foo.svg\n",
        )
        .unwrap();
        std::fs::write(
            sys_dir.path().join("FooApp.desktop"),
            "[Desktop Entry]\nIcon=/tmp/sys-foo.svg\n",
        )
        .unwrap();
        // Lowercase filename match.
        std::fs::write(
            sys_dir.path().join("myterm.desktop"),
            "[Desktop Entry]\nIcon=terminal-icon\n",
        )
        .unwrap();
        // Case-insensitive StartupWMClass match (plus action section to ignore).
        std::fs::write(
            sys_dir.path().join("org.example.App.desktop"),
            "[Desktop Entry]\nStartupWMClass=SpecialWindow\nIcon=special-icon\n[Desktop Action extra]\nStartupWMClass=ActionOnly\nIcon=wrong\n",
        )
        .unwrap();

        let dirs = vec![user_dir.path().to_path_buf(), sys_dir.path().to_path_buf()];
        assert_eq!(
            resolve_desktop_icon_name("FooApp", &dirs),
            Some("/tmp/user-foo.svg".to_owned())
        );
        assert_eq!(
            resolve_desktop_icon_name("MyTerm", &dirs),
            Some("terminal-icon".to_owned())
        );
        assert_eq!(
            resolve_desktop_icon_name("specialwindow", &dirs),
            Some("special-icon".to_owned())
        );
        assert_eq!(resolve_desktop_icon_name("actiononly", &dirs), None);
        assert_eq!(resolve_desktop_icon_name("../escape", &dirs), None);
    }

    #[test]
    fn rasterize_svg_produces_exact_square_and_preserves_aspect_ratio() {
        let svg = sample_svg(40, 20, "#ff7f6b");
        let pixmap = rasterize_svg(svg.as_bytes(), 36).expect("rasterize svg");
        assert_eq!((pixmap.width(), pixmap.height()), (36, 36));

        // Top and bottom margins (9px each for 2:1 centered inside 36x36) remain transparent.
        assert_eq!(pixmap.pixel(18, 2).unwrap().alpha(), 0);
        assert_eq!(pixmap.pixel(18, 33).unwrap().alpha(), 0);

        // Center pixel is coral #ff7f6b opaque.
        let center = pixmap.pixel(18, 18).unwrap();
        assert_eq!(
            (center.red(), center.green(), center.blue(), center.alpha()),
            (0xff, 0x7f, 0x6b, 0xff)
        );
        assert!(rasterize_svg(b"<not valid svg", 36).is_none());
        assert!(rasterize_svg(svg.as_bytes(), 0).is_none());
    }

    #[test]
    fn rasterize_svgz_decompresses_and_renders() {
        // gzip-compressed `<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#9ece6a"/></svg>`
        const SVGZ: &[u8] = &[
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x03, 0x75, 0x8c, 0x5b, 0x0a,
            0x80, 0x20, 0x10, 0x00, 0xaf, 0x22, 0xdb, 0xbf, 0x6b, 0x05, 0x41, 0xa1, 0xde, 0x25,
            0xcc, 0x54, 0xb0, 0x07, 0xb6, 0xb4, 0x1d, 0xbf, 0xc7, 0x7f, 0x7f, 0x03, 0x33, 0x8c,
            0x3e, 0xce, 0x20, 0xae, 0x25, 0xaf, 0x87, 0x81, 0x48, 0xb4, 0x0f, 0x88, 0xcc, 0x2c,
            0xb9, 0x95, 0x5b, 0x09, 0xd8, 0x28, 0xa5, 0xf0, 0x29, 0x40, 0x70, 0x9a, 0x28, 0x1a,
            0xa8, 0x15, 0x88, 0xe8, 0x53, 0x88, 0xf4, 0xb1, 0xd5, 0xc5, 0x3b, 0xfa, 0x91, 0x62,
            0x4e, 0x39, 0x1b, 0xa8, 0x7a, 0xef, 0x7c, 0x37, 0x02, 0x5a, 0xfd, 0xae, 0xec, 0x0d,
            0xed, 0x88, 0x18, 0x2c, 0x72, 0x00, 0x00, 0x00,
        ];
        let pixmap = rasterize_svg(SVGZ, 24).expect("rasterize svgz");
        assert_eq!((pixmap.width(), pixmap.height()), (24, 24));
        let center = pixmap.pixel(12, 12).unwrap();
        assert_eq!(
            (center.red(), center.green(), center.blue(), center.alpha()),
            (0x9e, 0xce, 0x6a, 0xff)
        );
    }

    #[test]
    fn decode_png_premultiplies_alpha_and_preserves_aspect_ratio() {
        // 1:1 semi-transparent PNG checks exact straight-to-premultiplied conversion.
        let mut rgba = image::RgbaImage::new(16, 16);
        for p in rgba.pixels_mut() {
            *p = image::Rgba([255, 100, 50, 128]);
        }
        let pixmap = decode_png(&encode_png(rgba), 16).expect("decode 1:1 png");
        let px = pixmap.pixel(8, 8).unwrap();
        assert_eq!(
            (px.red(), px.green(), px.blue(), px.alpha()),
            (128, 50, 25, 128)
        );

        // 2:1 opaque PNG resized into 20x20 stays centered vertically with transparent borders.
        let mut wide = image::RgbaImage::new(40, 20);
        for p in wide.pixels_mut() {
            *p = image::Rgba([0x10, 0x80, 0xf0, 0xff]);
        }
        let fitted = decode_png(&encode_png(wide), 20).expect("decode wide png");
        assert_eq!((fitted.width(), fitted.height()), (20, 20));
        assert_eq!(fitted.pixel(10, 1).unwrap().alpha(), 0);
        assert_eq!(fitted.pixel(10, 18).unwrap().alpha(), 0);
        let center = fitted.pixel(10, 10).unwrap();
        assert_eq!(
            (center.red(), center.green(), center.blue(), center.alpha()),
            (0x10, 0x80, 0xf0, 0xff)
        );
        assert!(decode_png(b"not a png", 20).is_none());
    }

    #[test]
    fn icon_cache_loads_desktop_icon_caches_misses_and_evicts_lru() {
        let dir = TempDir::new("lru");
        let apps_dir = dir.path().join("applications");
        std::fs::create_dir_all(&apps_dir).unwrap();

        for (name, color) in [
            ("app-a", "#ff0000"),
            ("app-b", "#00ff00"),
            ("app-c", "#0000ff"),
        ] {
            let icon_path = dir.path().join(format!("{name}.svg"));
            std::fs::write(&icon_path, sample_svg(24, 24, color)).unwrap();
            std::fs::write(
                apps_dir.join(format!("{name}.desktop")),
                format!("[Desktop Entry]\nIcon={}\n", icon_path.display()),
            )
            .unwrap();
        }

        let mut cache = IconCache::with_app_dirs(2, vec![apps_dir]);

        let a1 = cache.get_or_load("app-a", 18, 1.0).expect("load app-a");
        let _b1 = cache.get_or_load("app-b", 18, 1.0).expect("load app-b");
        assert_eq!(cache.pixmaps.len(), 2);

        // Touch app-a so app-b becomes the least-recently-used entry.
        let a2 = cache.get_or_load("app-a", 18, 1.0).expect("cached app-a");
        assert!(Arc::ptr_eq(&a1, &a2));

        // Loading app-c must evict app-b while keeping app-a.
        let _c1 = cache.get_or_load("app-c", 18, 1.0).expect("load app-c");
        assert_eq!(cache.pixmaps.len(), 2);
        assert!(cache.pixmaps.contains_key(&("app-a".to_owned(), 18)));
        assert!(cache.pixmaps.contains_key(&("app-c".to_owned(), 18)));
        assert!(!cache.pixmaps.contains_key(&("app-b".to_owned(), 18)));

        // Negative miss is cached too (evicting app-a since app-c was used more recently).
        assert!(
            cache
                .get_or_load("no-such-app-labbar-test", 18, 1.0)
                .is_none()
        );
        assert_eq!(cache.pixmaps.len(), 2);
        assert!(
            cache
                .pixmaps
                .contains_key(&("no-such-app-labbar-test".to_owned(), 18))
        );
        assert!(!cache.pixmaps.contains_key(&("app-a".to_owned(), 18)));

        // clear_pixmaps drops rendered buffers but retains `.desktop` resolution cache.
        assert!(cache.desktop_icons.contains_key(&"app-a".to_owned()));
        cache.clear_pixmaps();
        assert_eq!(cache.pixmaps.len(), 0);
        assert!(cache.desktop_icons.contains_key(&"app-a".to_owned()));
    }

    #[test]
    fn icon_cache_zero_capacity_does_not_panic_or_retain() {
        let dir = TempDir::new("zero-cap");
        let apps_dir = dir.path().join("applications");
        std::fs::create_dir_all(&apps_dir).unwrap();
        let icon_path = dir.path().join("solo.svg");
        std::fs::write(&icon_path, sample_svg(16, 16, "#ff7f6b")).unwrap();
        std::fs::write(
            apps_dir.join("solo.desktop"),
            format!("[Desktop Entry]\nIcon={}\n", icon_path.display()),
        )
        .unwrap();

        let mut cache = IconCache::with_app_dirs(0, vec![apps_dir]);
        assert!(cache.get_or_load("solo", 18, 2.0).is_some());
        assert_eq!(cache.pixmaps.len(), 0);
        assert_eq!(cache.desktop_icons.len(), 0);
    }
}
