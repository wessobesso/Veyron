use std::path::{Path, PathBuf};

use veyron_core::error::{Error, Result};
use veyron_core::hardware::{FirmwareConfig, HostHardwareCapabilities};
use veyron_core::vm::config::FirmwareKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirmwareFiles {
    pub loader: PathBuf,
    pub vars_template: PathBuf,
    pub secure_boot: bool,
}

/// Return the NVRAM path recorded in a domain XML document, if present.
pub fn existing_nvram_path(xml: &str) -> Option<String> {
    let start = xml.find("<nvram")?;
    let block = &xml[start..];
    let open_end = block.find('>')?;
    let open = &block[..=open_end];
    if open.ends_with("/>") {
        return None;
    }
    let rest = &block[open_end + 1..];
    let end = rest.find("</nvram>")?;
    let path = rest[..end].trim();
    if path.is_empty() {
        None
    } else {
        Some(path.to_string())
    }
}

pub fn resolve_firmware(kind: FirmwareKind) -> Result<Option<FirmwareFiles>> {
    match kind {
        FirmwareKind::Bios => Ok(None),
        FirmwareKind::Uefi => find_firmware(false).map(Some),
        FirmwareKind::UefiSecureBoot => find_firmware(true).map(Some),
    }
}

pub fn list_firmware_configs() -> Vec<FirmwareConfig> {
    let uefi = find_firmware(false).ok();
    let secure = find_firmware(true).ok();
    vec![
        FirmwareConfig {
            name: "OVMF".into(),
            loader: uefi
                .as_ref()
                .map(|item| item.loader.display().to_string())
                .unwrap_or_default(),
            vars_template: uefi
                .as_ref()
                .map(|item| item.vars_template.display().to_string())
                .unwrap_or_default(),
            secure_boot: false,
            available: uefi.is_some(),
        },
        FirmwareConfig {
            name: "OVMF Secure Boot".into(),
            loader: secure
                .as_ref()
                .map(|item| item.loader.display().to_string())
                .unwrap_or_default(),
            vars_template: secure
                .as_ref()
                .map(|item| item.vars_template.display().to_string())
                .unwrap_or_default(),
            secure_boot: true,
            available: secure.is_some(),
        },
    ]
}

pub fn host_hardware_capabilities() -> HostHardwareCapabilities {
    let host_cpus = host_cpu_count();
    HostHardwareCapabilities {
        host_cpus,
        cpu_pinning_supported: host_cpus > 0,
        numa_supported: Path::new("/sys/devices/system/node/node0").is_dir()
            || Path::new("/sys/devices/system/node").is_dir(),
        tpm_emulator_supported: Path::new("/usr/bin/swtpm").is_file()
            || Path::new("/usr/bin/swtpm_setup").is_file(),
        firmware: list_firmware_configs(),
    }
}

fn host_cpu_count() -> u32 {
    std::thread::available_parallelism()
        .map(|value| value.get() as u32)
        .unwrap_or(1)
}

fn find_firmware(secure_boot: bool) -> Result<FirmwareFiles> {
    let code_names: &[&str] = if secure_boot {
        &[
            "OVMF_CODE.secboot.4m.fd",
            "OVMF_CODE.secboot.fd",
            "OVMF_CODE_4M.secboot.fd",
        ]
    } else {
        &["OVMF_CODE.4m.fd", "OVMF_CODE.fd", "OVMF_CODE_4M.fd"]
    };
    let vars_names: &[&str] = if secure_boot {
        &[
            "OVMF_VARS.4m.fd",
            "OVMF_VARS.secboot.fd",
            "OVMF_VARS.fd",
            "OVMF_VARS_4M.secboot.fd",
        ]
    } else {
        &["OVMF_VARS.4m.fd", "OVMF_VARS.fd", "OVMF_VARS_4M.fd"]
    };

    let loader = find_first(code_names).ok_or_else(|| {
        Error::InvalidConfig(if secure_boot {
            "Secure Boot firmware was not found. Install OVMF with secboot images.".into()
        } else {
            "UEFI firmware was not found. Install OVMF.".into()
        })
    })?;
    let vars_template = find_first(vars_names).ok_or_else(|| {
        Error::InvalidConfig("UEFI variable template was not found. Install OVMF.".into())
    })?;
    Ok(FirmwareFiles {
        loader,
        vars_template,
        secure_boot,
    })
}

fn find_first(names: &[&str]) -> Option<PathBuf> {
    for dir in firmware_dirs() {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn firmware_dirs() -> Vec<PathBuf> {
    [
        "/usr/share/edk2/x64",
        "/usr/share/edk2-ovmf/x64",
        "/usr/share/OVMF/x64",
        "/usr/share/OVMF",
        "/usr/share/ovmf/x64",
        "/usr/share/qemu",
    ]
    .into_iter()
    .map(Path::new)
    .filter(|path| path.is_dir())
    .map(Path::to_path_buf)
    .collect()
}

/// First discovered OVMF loader image, if UEFI firmware is installed.
pub fn discovered_ovmf_loader() -> Option<PathBuf> {
    find_firmware(false).ok().map(|files| files.loader)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvram_path_is_read_from_domain_xml() {
        let xml =
            "<os><nvram template='/usr/share/OVMF/OVMF_VARS.fd'>/tmp/guest_VARS.fd</nvram></os>";
        assert_eq!(
            existing_nvram_path(xml).as_deref(),
            Some("/tmp/guest_VARS.fd")
        );
        assert!(existing_nvram_path("<os><type>hvm</type></os>").is_none());
    }

    #[test]
    fn bios_does_not_require_firmware_files() {
        assert!(resolve_firmware(FirmwareKind::Bios).unwrap().is_none());
    }

    #[test]
    fn uefi_firmware_is_resolved_when_ovmf_is_installed() {
        if discovered_ovmf_loader().is_some() {
            let files = resolve_firmware(FirmwareKind::Uefi).unwrap().unwrap();
            assert!(files.loader.is_file());
            assert!(files.vars_template.is_file());
            let configs = list_firmware_configs();
            assert!(configs
                .iter()
                .any(|item| item.available && !item.secure_boot));
        }
    }

    #[test]
    fn existing_nvram_path_is_read_without_rewriting() {
        let xml = "<os><nvram template='/usr/share/OVMF_VARS.fd'>/tmp/guest_VARS.fd</nvram></os>";
        assert_eq!(
            existing_nvram_path(xml).as_deref(),
            Some("/tmp/guest_VARS.fd")
        );
    }
}
