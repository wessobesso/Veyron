//! Persistent manager preferences that are independent of libvirt domains.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::vm::{ConsoleCapture, ConsoleHostKey};

/// Appearance and connection preferences stored by the desktop manager.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppPreferences {
    pub theme: String,
    pub connection: String,
    pub compact_ui: bool,
    pub large_text: bool,
    #[serde(default = "default_console_host_key")]
    pub console_host_key: String,
    #[serde(default = "default_console_scale")]
    pub console_scale: String,
    /// Open the console of a machine after it started.
    #[serde(default = "default_open_console")]
    pub open_console: bool,
    /// Folder of DynamicGPU. Empty means that Veyron searches for it.
    #[serde(default)]
    pub dynamicgpu_path: String,
    /// The System Check opened once on its own. It still opens at the start
    /// while a required component is missing.
    #[serde(default)]
    pub system_check_seen: bool,
}

fn default_console_host_key() -> String {
    "right-alt-enter".into()
}

fn default_console_scale() -> String {
    "fit".into()
}

fn default_open_console() -> bool {
    true
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            connection: "session".into(),
            compact_ui: false,
            large_text: false,
            console_host_key: "right-alt-enter".into(),
            console_scale: "fit".into(),
            open_console: true,
            dynamicgpu_path: String::new(),
            system_check_seen: false,
        }
    }
}

impl AppPreferences {
    pub fn normalized(mut self) -> Self {
        if !matches!(self.theme.as_str(), "system" | "light" | "dark") {
            self.theme = "system".into();
        }
        if !matches!(self.connection.as_str(), "session" | "system") {
            self.connection = "session".into();
        }
        self.console_host_key = ConsoleHostKey::parse(&self.console_host_key)
            .as_str()
            .into();
        if !matches!(self.console_scale.as_str(), "fit" | "native") {
            self.console_scale = "fit".into();
        }
        self
    }
}

/// Directory used for manager-owned files.
pub fn config_dir() -> Result<PathBuf> {
    if let Ok(path) = std::env::var("VEYRON_CONFIG_DIR") {
        let path = PathBuf::from(path);
        if !path.as_os_str().is_empty() {
            return Ok(path);
        }
    }
    if let Ok(path) = std::env::var("XDG_CONFIG_HOME") {
        if !path.trim().is_empty() {
            return Ok(PathBuf::from(path).join("veyron"));
        }
    }
    let home = std::env::var("HOME").map_err(|_| {
        Error::InvalidConfig("HOME is not set, so Veyron cannot store preferences".into())
    })?;
    Ok(PathBuf::from(home).join(".config").join("veyron"))
}

pub fn preferences_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("preferences.json"))
}

pub fn load_preferences() -> AppPreferences {
    let Ok(path) = preferences_path() else {
        return AppPreferences::default();
    };
    let Ok(text) = fs::read_to_string(path) else {
        return AppPreferences::default();
    };
    serde_json::from_str::<AppPreferences>(&text)
        .unwrap_or_default()
        .normalized()
}

pub fn save_preferences(prefs: &AppPreferences) -> Result<()> {
    write_json(&preferences_path()?, &prefs.clone().normalized())
}

/// Connection, then machine. Only machines that differ from the default.
type ConsoleCaptures = BTreeMap<String, BTreeMap<String, ConsoleCapture>>;

/// How the consoles of single machines capture keyboard and mouse.
pub fn console_captures_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("console-capture.json"))
}

fn load_console_captures(path: &Path) -> ConsoleCaptures {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// The choice for one machine, or the default without a readable one.
pub fn console_capture(path: &Path, connection: &str, machine: &str) -> ConsoleCapture {
    load_console_captures(path)
        .get(connection)
        .and_then(|machines| machines.get(machine))
        .copied()
        .unwrap_or_default()
}

pub fn save_console_capture(
    path: &Path,
    connection: &str,
    machine: &str,
    capture: ConsoleCapture,
) -> Result<()> {
    let mut captures = load_console_captures(path);
    let machines = captures.entry(connection.into()).or_default();
    if capture == ConsoleCapture::default() {
        machines.remove(machine);
    } else {
        machines.insert(machine.into(), capture);
    }
    captures.retain(|_, machines| !machines.is_empty());
    write_json(path, &captures)
}

/// Replace the file at once, so that a crash leaves the old or the new one.
fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            Error::InvalidConfig(format!("could not create {}: {err}", parent.display()))
        })?;
    }
    let contents = serde_json::to_string_pretty(value)
        .map_err(|err| Error::InvalidConfig(format!("could not serialize preferences: {err}")))?;
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, contents)
        .map_err(|err| Error::InvalidConfig(format!("could not write {}: {err}", tmp.display())))?;
    fs::rename(&tmp, path).map_err(|err| {
        Error::InvalidConfig(format!("could not replace {}: {err}", path.display()))
    })?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Run with a private configuration directory. The directory comes from a
    /// process-wide variable, so only one test uses it at a time.
    pub(crate) fn with_temp_config<T>(f: impl FnOnce() -> T) -> T {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

        let dir = std::env::temp_dir().join(format!(
            "veyron-config-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::env::set_var("VEYRON_CONFIG_DIR", &dir);
        let result = f();
        let _ = fs::remove_dir_all(&dir);
        std::env::remove_var("VEYRON_CONFIG_DIR");
        result
    }

    #[test]
    fn preferences_round_trip_without_touching_libvirt() {
        with_temp_config(|| {
            let prefs = AppPreferences {
                theme: "dark".into(),
                connection: "system".into(),
                compact_ui: true,
                large_text: true,
                console_host_key: "right-alt-enter".into(),
                console_scale: "fit".into(),
                open_console: false,
                dynamicgpu_path: "/opt/DynamicGPU".into(),
                system_check_seen: true,
            };
            save_preferences(&prefs).unwrap();
            assert_eq!(load_preferences(), prefs);
        });
    }

    #[test]
    fn each_machine_keeps_its_own_console_capture() {
        with_temp_config(|| {
            let path = console_captures_path().unwrap();
            let read = |uri, id| console_capture(&path, uri, id);
            // Existing and new machines.
            assert_eq!(read("qemu:///system", "a"), ConsoleCapture::Locked);
            let save = |uri, id, capture| save_console_capture(&path, uri, id, capture).unwrap();
            save("qemu:///system", "a", ConsoleCapture::Automatic);
            assert_eq!(read("qemu:///system", "a"), ConsoleCapture::Automatic);
            assert_eq!(read("qemu:///system", "b"), ConsoleCapture::Locked);
            assert_eq!(read("qemu:///session", "a"), ConsoleCapture::Locked);
            save("qemu:///session", "b", ConsoleCapture::Automatic);
            save("qemu:///system", "a", ConsoleCapture::Locked);
            assert_eq!(read("qemu:///system", "a"), ConsoleCapture::Locked);
            assert_eq!(read("qemu:///session", "b"), ConsoleCapture::Automatic);
            // A damaged file, or a value of another version, is the default.
            fs::write(&path, r#"{"qemu:///session":{"b":"other"}}"#).unwrap();
            assert_eq!(read("qemu:///session", "b"), ConsoleCapture::Locked);
        });
    }

    #[test]
    fn preferences_of_older_versions_are_kept() {
        let prefs: AppPreferences = serde_json::from_str(
            r#"{"theme":"dark","connection":"system","compact_ui":true,"large_text":false,"console_host_key":"right-ctrl"}"#,
        )
        .unwrap();
        assert_eq!(prefs.theme, "dark");
        // That was only the default, which has changed since.
        assert_eq!(
            prefs.clone().normalized().console_host_key,
            "right-alt-enter"
        );
        assert_eq!(prefs.dynamicgpu_path, "");
        assert!(prefs.open_console);
        // Upgraded installations see the System Check once.
        assert!(!prefs.system_check_seen);
    }

    #[test]
    fn unknown_preference_values_fall_back_to_safe_defaults() {
        let prefs = AppPreferences {
            theme: "neon".into(),
            connection: "root".into(),
            compact_ui: true,
            large_text: false,
            console_host_key: "unknown".into(),
            console_scale: "stretch".into(),
            open_console: true,
            dynamicgpu_path: String::new(),
            system_check_seen: false,
        }
        .normalized();
        assert_eq!(prefs.theme, "system");
        assert_eq!(prefs.connection, "session");
    }
}
