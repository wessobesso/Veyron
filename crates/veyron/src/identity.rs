//! Installed application identity: name, version, desktop id, and icon lookup.

use std::env;
use std::path::{Path, PathBuf};

pub const APP_ID: &str = "org.veyron.Veyron";
pub const APP_NAME: &str = "Veyron";
pub const LICENSE_ID: &str = "GPL-3.0-or-later";

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn version_label() -> String {
    format!("{APP_NAME} {}", version())
}

/// Locate the desktop icon from an installed prefix, AppImage, or the source tree.
pub fn icon_path() -> Option<PathBuf> {
    icon_candidates()
        .into_iter()
        .find(|path| path.is_file())
}

pub fn icon_candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(explicit) = env::var("VEYRON_ICON") {
        if !explicit.trim().is_empty() {
            paths.push(PathBuf::from(explicit));
        }
    }
    if let Ok(appdir) = env::var("APPDIR") {
        paths.push(
            PathBuf::from(appdir).join("usr/share/icons/hicolor/256x256/apps/veyron.png"),
        );
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            paths.push(dir.join("../share/icons/hicolor/256x256/apps/veyron.png"));
            paths.push(dir.join("../share/veyron/icons/veyron.png"));
            paths.push(dir.join("veyron.png"));
        }
    }
    if let Ok(data_home) = env::var("XDG_DATA_HOME") {
        paths.push(PathBuf::from(data_home).join("icons/hicolor/256x256/apps/veyron.png"));
    }
    if let Ok(home) = env::var("HOME") {
        paths.push(
            PathBuf::from(home).join(".local/share/icons/hicolor/256x256/apps/veyron.png"),
        );
    }
    paths.push(PathBuf::from(
        "/usr/share/icons/hicolor/256x256/apps/veyron.png",
    ));
    paths.push(PathBuf::from(
        "/usr/local/share/icons/hicolor/256x256/apps/veyron.png",
    ));
    paths.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/icons/hicolor/256x256/apps/veyron.png"),
    );
    paths.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/icons/hicolor/scalable/apps/veyron.svg"),
    );
    paths
}

pub fn load_window_icon() -> Option<slint::Image> {
    let path = icon_path()?;
    slint::Image::load_from_path(Path::new(&path)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_tree_icon_is_discoverable() {
        let svg = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/icons/hicolor/scalable/apps/veyron.svg");
        assert!(svg.is_file(), "branding icon is missing: {}", svg.display());
        assert!(icon_candidates().iter().any(|path| path.ends_with("veyron.svg")
            || path.ends_with("veyron.png")));
    }

    #[test]
    fn version_matches_the_workspace_package() {
        assert_eq!(version(), "0.1.0");
        assert!(version_label().contains("Veyron"));
        assert_eq!(LICENSE_ID, "GPL-3.0-or-later");
    }
}
