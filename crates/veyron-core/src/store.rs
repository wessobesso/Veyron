use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Persistent Veyron configuration directory.
///
/// Templates, automation, and other manager-owned files live here so they stay
/// independent of libvirt domain definitions.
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
        Error::InvalidConfig(
            "HOME is not set, so Veyron cannot store templates or automation".into(),
        )
    })?;
    Ok(PathBuf::from(home).join(".config").join("veyron"))
}

pub fn ensure_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)
        .map_err(|err| Error::InvalidConfig(format!("could not create {}: {err}", path.display())))
}

pub fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, contents)
        .map_err(|err| Error::InvalidConfig(format!("could not write {}: {err}", tmp.display())))?;
    fs::rename(&tmp, path).map_err(|err| {
        Error::InvalidConfig(format!("could not replace {}: {err}", path.display()))
    })?;
    Ok(())
}

pub fn read_to_string(path: &Path) -> Result<String> {
    fs::read_to_string(path)
        .map_err(|err| Error::NotFound(format!("could not read {}: {err}", path.display())))
}
