use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use veyron_core::error::{Error, Result};
use veyron_core::hardware::{FirmwareConfig, HostHardwareCapabilities};
use veyron_core::vm::config::FirmwareKind;

use crate::secure_boot;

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

/// The firmware for a new machine.
///
/// With Secure Boot, the template for its variables contains keys. Firmware
/// alone is not enough: without keys it never checks a signature.
pub fn resolve_firmware(kind: FirmwareKind) -> Result<Option<FirmwareFiles>> {
    match kind {
        FirmwareKind::Bios => Ok(None),
        FirmwareKind::Uefi => find_firmware(false, None).map(Some),
        FirmwareKind::UefiSecureBoot => {
            let mut files = find_firmware(true, None)?;
            files.vars_template = secure_boot::template_with_keys(&files.vars_template)?;
            Ok(Some(files))
        }
    }
}

pub fn list_firmware_configs() -> Vec<FirmwareConfig> {
    let config = |name: &str, secure_boot| {
        let found = find_firmware(secure_boot, None).ok();
        let path = |path: Option<&PathBuf>| {
            path.map(|path| path.display().to_string())
                .unwrap_or_default()
        };
        FirmwareConfig {
            name: name.into(),
            loader: path(found.as_ref().map(|files| &files.loader)),
            vars_template: path(found.as_ref().map(|files| &files.vars_template)),
            secure_boot,
            available: found.is_some(),
        }
    };
    vec![config("OVMF", false), config("OVMF Secure Boot", true)]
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

/// One firmware build, with the template that belongs to it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Build {
    files: FirmwareFiles,
    q35: bool,
    i440fx: bool,
}

/// Find installed firmware, as files of the package that provides it.
///
/// The variables of a machine only fit builds with the same layout, so
/// `vars_size` limits the choice to those.
pub(crate) fn find_firmware(secure_boot: bool, vars_size: Option<u64>) -> Result<FirmwareFiles> {
    let mut builds = described_builds(&descriptor_dirs());
    builds.extend(named_builds(&firmware_dirs()));
    let known = builds
        .iter()
        .any(|build| build.files.secure_boot == secure_boot);
    choose(&builds, secure_boot, vars_size).ok_or_else(|| {
        Error::InvalidConfig(if known && vars_size.is_some() {
            "the UEFI variables of this machine belong to firmware of another size, and no matching firmware is installed. The machine is left unchanged".into()
        } else if secure_boot {
            "UEFI firmware with Secure Boot was not found. Install the package edk2-ovmf.".into()
        } else {
            "UEFI firmware was not found. Install the package edk2-ovmf.".into()
        })
    })
}

fn choose(builds: &[Build], secure_boot: bool, vars_size: Option<u64>) -> Option<FirmwareFiles> {
    let size = |path: &Path| std::fs::metadata(path).map(|facts| facts.len()).ok();
    let fitting = builds
        .iter()
        .filter(|build| build.files.secure_boot == secure_boot && build.q35)
        .filter(|build| vars_size.is_none() || size(&build.files.vars_template) == vars_size)
        .collect::<Vec<_>>();
    let best = if secure_boot {
        // A distribution may provide a template that contains keys.
        fitting
            .iter()
            .find(|build| secure_boot::file_has_keys(&build.files.vars_template) == Some(true))
    } else {
        fitting.iter().find(|build| build.i440fx)
    };
    best.or(fitting.first()).map(|build| build.files.clone())
}

/// Folders with descriptions of firmware, the most important one first.
/// See `docs/interop/firmware.json` of QEMU.
fn descriptor_dirs() -> Vec<PathBuf> {
    let set = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path: &PathBuf| path.is_absolute())
    };
    let user = set("XDG_CONFIG_HOME").or_else(|| set("HOME").map(|home| home.join(".config")));
    user.map(|dir| dir.join("qemu/firmware"))
        .into_iter()
        .chain([
            "/etc/qemu/firmware".into(),
            "/usr/share/qemu/firmware".into(),
        ])
        .collect()
}

/// Builds that a distribution describes for QEMU and libvirt, in their order.
fn described_builds(dirs: &[PathBuf]) -> Vec<Build> {
    // A file hides the one with the same name in a less important folder. An
    // empty file switches a description off.
    let mut descriptions = BTreeMap::new();
    for dir in dirs {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            if Path::new(&name)
                .extension()
                .is_some_and(|ext| ext == "json")
            {
                descriptions.entry(name).or_insert_with(|| entry.path());
            }
        }
    }
    descriptions
        .into_values()
        .filter_map(|path| describe(&std::fs::read_to_string(path).ok()?))
        .filter(|build| build.files.loader.is_file() && build.files.vars_template.is_file())
        .collect()
}

/// Read one description. `None` is firmware that Veyron does not use: for
/// other processors, without a file for variables, or not in raw format.
fn describe(text: &str) -> Option<Build> {
    let root: serde_json::Value = serde_json::from_str(text).ok()?;
    let has = |list: &serde_json::Value, wanted: &str| {
        list.as_array()
            .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(wanted)))
    };
    let mapping = &root["mapping"];
    if !has(&root["interface-types"], "uefi")
        || mapping["device"] != "flash"
        || !matches!(mapping["mode"].as_str(), None | Some("split"))
    {
        return None;
    }
    let file = |entry: &serde_json::Value| {
        (entry["format"] == "raw").then(|| entry["filename"].as_str().map(PathBuf::from))?
    };
    let machine = |family: &str| {
        root["targets"].as_array().is_some_and(|targets| {
            targets.iter().any(|target| {
                target["architecture"] == "x86_64"
                    && target["machines"].as_array().is_some_and(|machines| {
                        machines
                            .iter()
                            .any(|name| name.as_str().is_some_and(|name| name.starts_with(family)))
                    })
            })
        })
    };
    let (q35, i440fx) = (machine("pc-q35"), machine("pc-i440fx"));
    (q35 || i440fx).then_some(Build {
        files: FirmwareFiles {
            loader: file(&mapping["executable"])?,
            vars_template: file(&mapping["nvram-template"])?,
            secure_boot: has(&root["features"], "secure-boot"),
        },
        q35,
        i440fx,
    })
}

/// Builds with well-known names, for systems without descriptions.
fn named_builds(dirs: &[PathBuf]) -> Vec<Build> {
    const NAMES: &[(bool, &str, &[&str])] = &[
        (
            true,
            "OVMF_CODE.secboot.4m.fd",
            &["OVMF_VARS.secboot.4m.fd", "OVMF_VARS.4m.fd"],
        ),
        (
            true,
            "OVMF_CODE_4M.secboot.fd",
            &["OVMF_VARS_4M.ms.fd", "OVMF_VARS_4M.fd"],
        ),
        (
            true,
            "OVMF_CODE.secboot.fd",
            &["OVMF_VARS.secboot.fd", "OVMF_VARS.fd"],
        ),
        (false, "OVMF_CODE.4m.fd", &["OVMF_VARS.4m.fd"]),
        (false, "OVMF_CODE_4M.fd", &["OVMF_VARS_4M.fd"]),
        (false, "OVMF_CODE.fd", &["OVMF_VARS.fd"]),
    ];
    let mut builds = Vec::new();
    for dir in dirs {
        for (secure_boot, code, templates) in NAMES {
            let loader = dir.join(code);
            let template = templates
                .iter()
                .map(|name| dir.join(name))
                .find(|path| path.is_file());
            if let (true, Some(vars_template)) = (loader.is_file(), template) {
                builds.push(Build {
                    files: FirmwareFiles {
                        loader,
                        vars_template,
                        secure_boot: *secure_boot,
                    },
                    q35: true,
                    i440fx: !secure_boot,
                });
            }
        }
    }
    builds
}

fn firmware_dirs() -> Vec<PathBuf> {
    [
        "/usr/share/edk2/x64",
        "/usr/share/edk2-ovmf/x64",
        "/usr/share/edk2/ovmf",
        "/usr/share/OVMF/x64",
        "/usr/share/OVMF",
        "/usr/share/ovmf/x64",
        "/usr/share/qemu",
    ]
    .into_iter()
    .map(PathBuf::from)
    .filter(|path| path.is_dir())
    .collect()
}

/// First discovered OVMF loader image, if UEFI firmware is installed.
pub fn discovered_ovmf_loader() -> Option<PathBuf> {
    find_firmware(false, None).ok().map(|files| files.loader)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::varstore::tests::empty_store;
    use crate::varstore::VarStore;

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

    /// A folder with firmware files and descriptions, removed afterwards.
    struct Installed(PathBuf);

    impl Installed {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("veyron-fw-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, name: &str, contents: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, contents).unwrap();
            path
        }

        fn description(&self, dir: &str, name: &str, code: &str, vars: &str, features: &str) {
            let text = format!(
                r#"{{"interface-types":["uefi"],"mapping":{{"device":"flash",
                "executable":{{"filename":"{0}/{code}","format":"raw"}},
                "nvram-template":{{"filename":"{0}/{vars}","format":"raw"}}}},
                "targets":[{{"architecture":"x86_64","machines":["pc-q35-*"]}}],
                "features":[{features}]}}"#,
                self.0.display()
            );
            self.file(&format!("{dir}/{name}"), text.as_bytes());
        }
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn firmware_is_found_through_its_descriptions() {
        let at = Installed::new("described");
        at.file("odd-secure.bin", b"code");
        at.file("odd-plain.bin", b"code");
        let vars = at.file("odd-vars.bin", &empty_store());
        at.description(
            "usr",
            "50-s.json",
            "odd-secure.bin",
            "odd-vars.bin",
            r#""secure-boot""#,
        );
        at.description("usr", "60-p.json", "odd-plain.bin", "odd-vars.bin", "");
        // Described, but not installed. Arch has this for 32-bit firmware.
        at.description(
            "usr",
            "10-gone.json",
            "gone.bin",
            "odd-vars.bin",
            r#""secure-boot""#,
        );
        let builds = described_builds(&[at.0.join("etc"), at.0.join("usr")]);
        assert_eq!(builds.len(), 2);
        let secure = choose(&builds, true, None).unwrap();
        assert_eq!(secure.loader, at.0.join("odd-secure.bin"));
        assert_eq!(secure.vars_template, vars);
        let plain = choose(&builds, false, None).unwrap();
        assert_eq!(plain.loader, at.0.join("odd-plain.bin"));

        // An empty file of the administrator switches a description off.
        at.file("etc/50-s.json", b"");
        let builds = described_builds(&[at.0.join("etc"), at.0.join("usr")]);
        assert!(choose(&builds, true, None).is_none());
        assert!(choose(&builds, false, None).is_some());
    }

    #[test]
    fn a_template_with_keys_is_preferred() {
        let at = Installed::new("enrolled");
        at.file("code.fd", b"code");
        at.file("empty.fd", &empty_store());
        let keyed = VarStore::parse(empty_store())
            .unwrap()
            .with_microsoft_keys();
        let keyed = at.file("keyed.fd", &keyed.unwrap());
        at.description("d", "40-a.json", "code.fd", "empty.fd", r#""secure-boot""#);
        at.description(
            "d",
            "50-b.json",
            "code.fd",
            "keyed.fd",
            r#""enrolled-keys","secure-boot""#,
        );
        let builds = described_builds(&[at.0.join("d")]);
        assert_eq!(choose(&builds, true, None).unwrap().vars_template, keyed);
    }

    #[test]
    fn firmware_that_does_not_fit_is_not_offered() {
        let other = |from: &str, to: &str| {
            let text = r#"{"interface-types":["uefi"],"mapping":{"device":"flash",
                "executable":{"filename":"/c","format":"raw"},
                "nvram-template":{"filename":"/v","format":"raw"}},
                "targets":[{"architecture":"x86_64","machines":["pc-q35-*"]}],"features":[]}"#;
            assert!(describe(text).is_some());
            assert!(text.contains(from));
            describe(&text.replace(from, to))
        };
        assert!(other("x86_64", "aarch64").is_none());
        assert!(other("pc-q35-*", "microvm").is_none());
        assert!(other(r#""flash""#, r#""memory""#).is_none());
        assert!(other(r#""raw""#, r#""qcow2""#).is_none());
        assert!(other("uefi", "bios").is_none());
        assert!(describe("not json").is_none());
    }

    #[test]
    fn only_firmware_with_the_same_layout_is_chosen() {
        let at = Installed::new("size");
        at.file("OVMF_CODE.4m.fd", b"code");
        at.file("OVMF_VARS.4m.fd", &empty_store());
        at.file("OVMF_CODE.fd", b"code");
        let small = at.file("OVMF_VARS.fd", &[0; 131_072]);
        let builds = named_builds(std::slice::from_ref(&at.0));
        assert_eq!(
            choose(&builds, false, Some(131_072)).unwrap().vars_template,
            small
        );
        assert!(choose(&builds, false, Some(5)).is_none());
        assert!(
            choose(&builds, true, None).is_none(),
            "no Secure Boot build"
        );
    }
}
