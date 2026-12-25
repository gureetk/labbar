//! Choices made in the UI that outlive a restart.
//!
//! They live apart from `theme.toml`, which belongs to the user and is never written by `labbar`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Which windows the taskbar shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskbarView {
    /// Every window, grouped by workspace.
    #[default]
    AllWorkspaces,
    /// Only windows on the current workspace.
    CurrentWorkspace,
}

/// Contents of `~/.local/state/labbar/settings.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub taskbar_view: TaskbarView,
}

impl Settings {
    /// Loads the saved settings, or the defaults if nothing usable is saved.
    pub fn load() -> Self {
        default_path().map_or_else(Self::default, |path| Self::load_from_path(&path))
    }

    fn load_from_path(path: &Path) -> Self {
        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(err) => {
                log::warn!("failed to read settings `{}`: {err}", path.display());
                return Self::default();
            }
        };
        toml::from_str(&contents).unwrap_or_else(|err| {
            log::warn!("failed to parse settings `{}`: {err}", path.display());
            Self::default()
        })
    }

    /// Saves the settings. A failure is logged, and the choice then lasts until `labbar` exits.
    pub fn save(&self) {
        let Some(path) = default_path() else {
            log::warn!("cannot save settings: neither XDG_STATE_HOME nor HOME is set");
            return;
        };
        if let Err(err) = self.save_to_path(&path) {
            log::warn!("failed to save settings `{}`: {err}", path.display());
        }
    }

    fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        let contents = toml::to_string(self).map_err(std::io::Error::other)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Renaming replaces the file in one step, so a crash never leaves half of one behind.
        let partial = path.with_extension("toml.tmp");
        std::fs::write(&partial, contents)?;
        std::fs::rename(&partial, path)
    }
}

fn default_path() -> Option<PathBuf> {
    path_from(
        std::env::var_os("XDG_STATE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

fn path_from(xdg_state_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    let state_home = match xdg_state_home.filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(home.filter(|dir| !dir.is_empty())?).join(".local/state"),
    };
    Some(state_home.join("labbar").join("settings.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_prefers_xdg_state_home_over_home() {
        let xdg = Some(OsStr::new("/state"));
        let home = Some(OsStr::new("/home/me"));
        let empty = Some(OsStr::new(""));

        assert_eq!(
            path_from(xdg, home),
            Some("/state/labbar/settings.toml".into())
        );
        let in_home = Some("/home/me/.local/state/labbar/settings.toml".into());
        assert_eq!(path_from(None, home), in_home);
        assert_eq!(path_from(empty, home), in_home);
        assert_eq!(path_from(None, empty), None);
    }

    #[test]
    fn saved_settings_load_again_and_bad_files_fall_back_to_defaults() {
        let dir = std::env::temp_dir().join(format!("labbar-settings-test-{}", std::process::id()));
        let path = dir.join("nested").join("settings.toml");
        assert_eq!(Settings::load_from_path(&path), Settings::default());

        for taskbar_view in [TaskbarView::CurrentWorkspace, TaskbarView::AllWorkspaces] {
            let settings = Settings { taskbar_view };
            settings.save_to_path(&path).expect("save settings");
            assert_eq!(Settings::load_from_path(&path), settings);
        }

        for bad in ["taskbar_view = \"sideways\"", "taskbar_view = ["] {
            std::fs::write(&path, bad).expect("write bad settings");
            assert_eq!(Settings::load_from_path(&path), Settings::default());
        }
        std::fs::remove_dir_all(&dir).expect("clean up");
    }
}
