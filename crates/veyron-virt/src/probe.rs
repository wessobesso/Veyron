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
///
/// Missing components name the Arch Linux package that provides them, since
/// Arch and Arch-based distributions are the supported platform.
pub fn host_checks() -> Vec<DiagnosticCheck> {
    let path = env::var_os("PATH").unwrap_or_default();
    let checks = vec![
        os_check(&fs::read_to_string("/etc/os-release").unwrap_or_default()),
        required_binary_check("QEMU", &["qemu-system-x86_64", "qemu-kvm"], &path),
        optional_binary_check("qemu-img", &["qemu-img"], &path),
        optional_binary_check("virsh", &["virsh"], &path),
        kvm_check(),
        cpu_virt_check(),
        ovmf_check(),
        socket_check("libvirt session socket", session_socket_candidates(), false),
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
        virtiofsd_check(),
        optional_binary_check(
            "Looking Glass client",
            &["looking-glass-client", "looking-glass"],
            &path,
        ),
        kvm_access_check(),
        group_check(
            "libvirt group",
            "libvirt",
            "Lets you use qemu:///system without a prompt for each connection.",
        ),
        pkexec_check(),
    ];
    checks.into_iter().map(with_package_hint).collect()
}

/// The Arch Linux package for a missing component.
fn package(name: &str) -> Option<&'static str> {
    Some(match name {
        "QEMU" => "qemu-system-x86 (or qemu-desktop)",
        "qemu-img" => "qemu-img",
        "virsh" | "libvirt library" => "libvirt",
        "OVMF" => "edk2-ovmf",
        "swtpm" => "swtpm",
        "virtiofsd" => "virtiofsd",
        "SPICE viewer" | "VNC viewer" => "virt-viewer",
        "pkexec" => "polkit",
        _ => return None,
    })
}

fn with_package_hint(mut check: DiagnosticCheck) -> DiagnosticCheck {
    if let (false, Some(package)) = (check.available, package(&check.name)) {
        check
            .detail
            .push_str(&format!(" Install it with: sudo pacman -S {package}"));
    }
    check
}

/// Arch Linux and Arch-based distributions are supported; others may work.
pub fn os_check(os_release: &str) -> DiagnosticCheck {
    let field = |key: &str| {
        os_release.lines().find_map(|line| {
            let value = line.strip_prefix(key)?.strip_prefix('=')?;
            Some(value.trim().trim_matches('"').to_string())
        })
    };
    let id = field("ID").unwrap_or_default();
    let like = field("ID_LIKE").unwrap_or_default();
    let name = field("PRETTY_NAME")
        .or_else(|| field("NAME"))
        .unwrap_or_else(|| "an unknown Linux distribution".into());
    let arch = id == "arch" || like.split_whitespace().any(|item| item == "arch");
    DiagnosticCheck::new(
        "Operating system",
        arch,
        if arch {
            format!("{name}: supported")
        } else {
            format!(
                "{name}: not tested. Veyron supports Arch Linux and Arch-based distributions; other distributions may work but need their own package names."
            )
        },
    )
}

/// Needed for qemu:///session, where QEMU runs as you.
fn kvm_access_check() -> DiagnosticCheck {
    let path = std::ffi::CString::new("/dev/kvm").expect("no NUL");
    // SAFETY: access() only reads the path.
    let usable = unsafe { libc::access(path.as_ptr(), libc::R_OK | libc::W_OK) } == 0;
    DiagnosticCheck::optional(
        "KVM access",
        usable,
        if usable {
            "You can use /dev/kvm, as qemu:///session needs.".to_string()
        } else {
            "You cannot open /dev/kvm, so qemu:///session machines run without acceleration. Add yourself to the kvm group (sudo usermod -aG kvm $USER) and sign in again, or use qemu:///system.".to_string()
        },
    )
}

/// Whether the current user is in a group.
fn group_check(name: &str, group: &str, why: &str) -> DiagnosticCheck {
    let member = in_group(group, &fs::read_to_string("/etc/group").unwrap_or_default());
    DiagnosticCheck::optional(
        name,
        member,
        if member {
            format!("You are in the {group} group. {why}")
        } else {
            format!(
                "You are not in the {group} group. {why} To join: sudo usermod -aG {group} $USER, then sign in again."
            )
        },
    )
}

/// Membership by the process's groups, which change only at the next login.
fn in_group(group: &str, etc_group: &str) -> bool {
    let Some(gid) = etc_group.lines().find_map(|line| {
        let mut fields = line.split(':');
        (fields.next()? == group).then(|| fields.nth(1)?.parse::<libc::gid_t>().ok())?
    }) else {
        return false;
    };
    // SAFETY: getgroups writes at most `len` entries into the buffer.
    let mut groups = vec![0 as libc::gid_t; 256];
    let count = unsafe { libc::getgroups(groups.len() as libc::c_int, groups.as_mut_ptr()) };
    let current = unsafe { libc::getegid() };
    current == gid || (count > 0 && groups[..count as usize].contains(&gid))
}

/// GPU switching, and access to drives of root, ask for a password through polkit.
fn pkexec_check() -> DiagnosticCheck {
    let found = Path::new("/usr/bin/pkexec").is_file();
    DiagnosticCheck::optional(
        "pkexec",
        found,
        if found {
            "/usr/bin/pkexec asks for your confirmation before each GPU switch, and before QEMU may enter a drive that belongs to the system, in a dialog of your desktop's polkit agent.".to_string()
        } else {
            "/usr/bin/pkexec is missing. It is needed only for runtime GPU switching with DynamicGPU, and for ISO images on some removable drives.".to_string()
        },
    )
}

fn virtiofsd_check() -> DiagnosticCheck {
    let found = [
        "/usr/lib/virtiofsd",
        "/usr/libexec/virtiofsd",
        "/usr/bin/virtiofsd",
        "/usr/lib/qemu/virtiofsd",
    ]
    .into_iter()
    .find(|candidate| Path::new(candidate).is_file());
    match found {
        Some(path) => DiagnosticCheck::optional("virtiofsd", true, path),
        None => DiagnosticCheck::optional(
            "virtiofsd",
            false,
            "virtiofsd was not found. Shared folders need it.",
        ),
    }
}

/// Discover SPICE and VNC viewers from PATH without launching them.
pub fn viewer_checks() -> Vec<DiagnosticCheck> {
    let path = env::var_os("PATH").unwrap_or_default();
    let checks = vec![
        optional_binary_check("SPICE viewer", &["remote-viewer", "spicy"], &path),
        optional_binary_check(
            "VNC viewer",
            &["remote-viewer", "gvncviewer", "vncviewer"],
            &path,
        ),
    ];
    checks.into_iter().map(with_package_hint).collect()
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
        let secure_boot = if crate::firmware::find_firmware(true, None).is_ok() {
            "with"
        } else {
            "without"
        };
        DiagnosticCheck::optional(
            "OVMF",
            true,
            format!("{}, {secure_boot} Secure Boot", loader.display()),
        )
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
    let start = if name.contains("system") {
        "sudo systemctl enable --now libvirtd.socket (or virtqemud.socket with the modular daemons)"
    } else {
        "systemctl --user start virtqemud.socket, or connect once: virsh -c qemu:///session list"
    };
    classify(
        name,
        false,
        format!("The socket was not found, so libvirt is not running for this connection. Start it with: {start}"),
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
    fn arch_and_arch_based_systems_are_recognized() {
        assert!(os_check("NAME=\"Arch Linux\"\nID=arch\n").available);
        assert!(os_check("NAME=EndeavourOS\nID=endeavouros\nID_LIKE=arch\n").available);
        assert!(os_check("ID=manjaro\nID_LIKE=\"arch\"\n").available);
        let other = os_check("PRETTY_NAME=\"Debian GNU/Linux 13\"\nID=debian\n");
        assert!(!other.available);
        assert!(other.detail.contains("Debian GNU/Linux 13"));
        assert!(other.detail.contains("not tested"));
        assert_eq!(other.kind, DependencyKind::Informational);
    }

    #[test]
    fn missing_components_name_their_package() {
        let check = with_package_hint(binary_check(
            "swtpm",
            &["no-such-swtpm"],
            "".as_ref(),
            false,
        ));
        assert!(
            check.detail.contains("sudo pacman -S swtpm"),
            "{}",
            check.detail
        );
        let found = with_package_hint(DiagnosticCheck::optional("swtpm", true, "/usr/bin/swtpm"));
        assert_eq!(found.detail, "/usr/bin/swtpm");
    }

    /// The report redacts lines that look like secrets; a check must never
    /// read like one, or the user sees `<redacted>` instead of the advice.
    #[test]
    fn no_check_is_mistaken_for_a_secret() {
        for check in host_checks().iter().chain(viewer_checks().iter()) {
            assert!(
                !check.detail.contains("<redacted>"),
                "{}: {}",
                check.name,
                check.detail
            );
        }
    }

    #[test]
    fn group_membership_is_read_from_the_group_file() {
        assert!(!in_group("no-such-group", "root:x:0:\n"));
        // The process's own group always counts.
        let gid = unsafe { libc::getegid() };
        assert!(in_group("mine", &format!("mine:x:{gid}:\n")));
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
