//! Read-only host compatibility probes.
//!
//! These checks inspect files, devices, and PATH entries. They never start
//! virtual machines, rewrite definitions, install packages, or change host
//! services.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use veyron_core::diagnostics::DiagnosticCheck;

use crate::firmware::discovered_ovmf_loader;

/// Collect host checks that do not require a libvirt connection.
pub fn host_checks() -> Vec<DiagnosticCheck> {
    let path = env::var_os("PATH").unwrap_or_default();
    vec![
        required_binary_check("QEMU", &["qemu-system-x86_64", "qemu-kvm"], &path),
        optional_binary_check("qemu-img", &["qemu-img"], &path),
        optional_binary_check("virsh", &["virsh"], &path),
        kvm_check(),
        cpu_virt_check(),
        ovmf_check(),
        socket_check(
            "libvirt session socket",
            session_socket_candidates(),
            false,
        ),
        socket_check(
            "libvirt system socket",
            vec![
                PathBuf::from("/run/libvirt/virtqemud-sock"),
                PathBuf::from("/var/run/libvirt/libvirt-sock"),
                PathBuf::from("/run/libvirt/libvirt-sock"),
            ],
            false,
        ),
        libvirt_library_check(),
        optional_binary_check("swtpm", &["swtpm"], &path),
        optional_binary_check(
            "Looking Glass client",
            &["looking-glass-client", "looking-glass"],
            &path,
        ),
        DiagnosticCheck::optional(
            "DynamicGPU",
            false,
            "DynamicGPU is optional, proprietary, and external. Veyron does not install or modify it. The GPUs window looks for it.",
        ),
    ]
}

/// Discover SPICE and VNC viewers from PATH without launching them.
pub fn viewer_checks() -> Vec<DiagnosticCheck> {
    let path = env::var_os("PATH").unwrap_or_default();
    vec![
        optional_binary_check("SPICE viewer", &["remote-viewer", "spicy"], &path),
        optional_binary_check(
            "VNC viewer",
            &["remote-viewer", "gvncviewer", "vncviewer"],
            &path,
        ),
    ]
}

pub fn find_in_path(binary: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    env::split_paths(path).find_map(|dir| {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            Some(candidate)
        } else {
            None
        }
    })
}

fn required_binary_check(
    name: &str,
    candidates: &[&str],
    path: &std::ffi::OsStr,
) -> DiagnosticCheck {
    binary_check(name, candidates, path, true)
}

fn optional_binary_check(
    name: &str,
    candidates: &[&str],
    path: &std::ffi::OsStr,
) -> DiagnosticCheck {
    binary_check(name, candidates, path, false)
}

fn binary_check(
    name: &str,
    candidates: &[&str],
    path: &std::ffi::OsStr,
    required: bool,
) -> DiagnosticCheck {
    for candidate in candidates {
        if let Some(found) = find_in_path(candidate, path) {
            return classify(name, true, found.display().to_string(), required);
        }
    }
    classify(
        name,
        false,
        format!("{} was not found on PATH", candidates.join(" or ")),
        required,
    )
}

fn classify(
    name: &str,
    available: bool,
    detail: impl Into<String>,
    required: bool,
) -> DiagnosticCheck {
    if required {
        DiagnosticCheck::required(name, available, detail)
    } else {
        DiagnosticCheck::optional(name, available, detail)
    }
}

fn kvm_check() -> DiagnosticCheck {
    let path = Path::new("/dev/kvm");
    if path.exists() {
        DiagnosticCheck::required("KVM", true, "/dev/kvm is present")
    } else {
        DiagnosticCheck::required(
            "KVM",
            false,
            "/dev/kvm is not present. Load the kvm module and confirm CPU virtualization is enabled.",
        )
    }
}

fn cpu_virt_check() -> DiagnosticCheck {
    match fs::read_to_string("/proc/cpuinfo") {
        Ok(text) => {
            let flags = text.to_ascii_lowercase();
            if flags.contains(" vmx") || flags.contains("\nvmx") || flags.contains(" svm") {
                DiagnosticCheck::required(
                    "CPU virtualization",
                    true,
                    "vmx or svm is present in /proc/cpuinfo",
                )
            } else {
                DiagnosticCheck::required(
                    "CPU virtualization",
                    false,
                    "neither vmx nor svm was found in /proc/cpuinfo",
                )
            }
        }
        Err(err) => DiagnosticCheck::required(
            "CPU virtualization",
            false,
            format!("could not read /proc/cpuinfo: {err}"),
        ),
    }
}

fn ovmf_check() -> DiagnosticCheck {
    if let Some(loader) = discovered_ovmf_loader() {
        DiagnosticCheck::optional("OVMF", true, loader.display().to_string())
    } else {
        DiagnosticCheck::optional(
            "OVMF",
            false,
            "no OVMF firmware image was found. UEFI guests need OVMF; BIOS guests can still run.",
        )
    }
}

fn libvirt_library_check() -> DiagnosticCheck {
    let candidates = [
        "/usr/lib/libvirt.so.0",
        "/usr/lib/libvirt.so",
        "/usr/lib64/libvirt.so.0",
        "/usr/lib64/libvirt.so",
        "/lib/libvirt.so.0",
        "/usr/lib/x86_64-linux-gnu/libvirt.so.0",
    ];
    for candidate in candidates {
        if Path::new(candidate).exists() {
            return DiagnosticCheck::required("libvirt library", true, candidate);
        }
    }
    DiagnosticCheck::required(
        "libvirt library",
        false,
        "the system libvirt client library was not found",
    )
}

fn session_socket_candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(runtime) = env::var("XDG_RUNTIME_DIR") {
        paths.push(PathBuf::from(runtime.clone()).join("libvirt/virtqemud-sock"));
        paths.push(PathBuf::from(runtime).join("libvirt/libvirt-sock"));
    }
    paths
}

fn socket_check(name: &str, candidates: Vec<PathBuf>, required: bool) -> DiagnosticCheck {
    for candidate in candidates {
        if candidate.exists() {
            return classify(name, true, candidate.display().to_string(), required);
        }
    }
    classify(
        name,
        false,
        "socket was not found. Start the matching libvirt daemons for this connection mode.",
        required,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::diagnostics::DependencyKind;

    #[test]
    fn missing_binaries_are_reported() {
        let check = binary_check("QEMU", &["definitely-missing-qemu"], "".as_ref(), true);
        assert!(!check.available);
        assert_eq!(check.kind, DependencyKind::Required);
        assert!(check.detail.contains("not found"));
    }

    #[test]
    fn host_checks_include_required_capabilities() {
        let checks = host_checks();
        for name in ["QEMU", "KVM", "CPU virtualization", "libvirt library"] {
            let check = checks
                .iter()
                .find(|check| check.name == name)
                .unwrap_or_else(|| panic!("missing check {name}"));
            assert_eq!(
                check.kind,
                DependencyKind::Required,
                "{name} should be required"
            );
        }
        for name in ["OVMF", "qemu-img", "swtpm"] {
            let check = checks
                .iter()
                .find(|check| check.name == name)
                .unwrap_or_else(|| panic!("missing check {name}"));
            assert_eq!(
                check.kind,
                DependencyKind::Optional,
                "{name} should be optional"
            );
        }
    }

    #[test]
    fn viewer_checks_do_not_launch_processes() {
        let checks = viewer_checks();
        assert!(checks.iter().any(|check| check.name == "SPICE viewer"));
        assert!(checks.iter().any(|check| check.name == "VNC viewer"));
        assert!(checks
            .iter()
            .all(|check| check.kind == DependencyKind::Optional));
    }
}
