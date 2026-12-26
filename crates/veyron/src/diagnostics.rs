use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use veyron_core::diagnostics::{CompatibilityReport, DependencyKind, DiagnosticCheck};
use veyron_core::permissions::ConnectionPrivilege;
use veyron_core::prefs::config_dir;
use veyron_core::redact::redact_text;
use veyron_core::AppRuntime;
use veyron_virt::{collect_host_checks, collect_viewer_checks};

use crate::session::ConnectionChoice;

/// The check that `dynamicgpu setup install` adds to libvirt.
const VM_GUARD: &str = "/etc/libvirt/hooks/qemu.d/50-dynamicgpu";

pub fn collect_report(
    runtime: Option<&AppRuntime>,
    connection: ConnectionChoice,
    logs: &[String],
) -> CompatibilityReport {
    let mut checks = collect_host_checks();
    checks.extend(collect_viewer_checks());
    checks.push(DiagnosticCheck::new(
        "Selected connection",
        true,
        format!(
            "{} · {}",
            connection.uri(),
            ConnectionPrivilege::from_uri(connection.uri()).label()
        ),
    ));

    if let Some(runtime) = runtime {
        checks.push(match runtime.refresh_inventory() {
            Ok(machines) => DiagnosticCheck::new(
                "Libvirt connection",
                true,
                format!("{} virtual machine(s) are registered", machines.len()),
            ),
            Err(error) => DiagnosticCheck::new("Libvirt connection", false, error.to_string()),
        });
        let names = |names: Vec<String>, none: &str| {
            if names.is_empty() {
                (false, none.to_string())
            } else {
                (true, names.join(", "))
            }
        };
        let (available, detail) = match runtime.list_storage_pools() {
            Ok(pools) => names(
                pools
                    .iter()
                    .map(|pool| format!("{} ({})", pool.name, pool.state.label()))
                    .collect(),
                "no storage pools are visible on the current connection",
            ),
            Err(error) => (false, error.to_string()),
        };
        checks.push(DiagnosticCheck::new("Storage pools", available, detail));
        let networks = runtime.list_networks();
        for network in networks.iter().flatten() {
            if !network.health.is_good() {
                checks.push(DiagnosticCheck::new(
                    format!("Guests on network {}", network.name),
                    false,
                    format!(
                        "{}\n\nOpen Networks to repair it.",
                        network.health.summary()
                    ),
                ));
            }
        }
        let (available, detail) = match networks {
            Ok(networks) => names(
                networks
                    .iter()
                    .map(|network| format!("{} ({})", network.name, network.mode.label()))
                    .collect(),
                "no virtual networks are visible on the current connection",
            ),
            Err(error) => (false, error.to_string()),
        };
        checks.push(DiagnosticCheck::new("Virtual networks", available, detail));
        checks.extend(gpu_checks(runtime));
    } else {
        checks.push(DiagnosticCheck::new(
            "Libvirt connection",
            false,
            "not checked here; open Help > System Check in Veyron to inspect the connection",
        ));
    }

    CompatibilityReport {
        generated_at: timestamp(),
        application_version: env!("CARGO_PKG_VERSION").into(),
        checks,
        notes: vec![
            ConnectionPrivilege::from_uri(connection.uri())
                .explanation()
                .into(),
            "Supported libvirt connections are qemu:///session and qemu:///system. Switch them in Preferences.".into(),
            "SPICE and VNC viewers, OVMF, swtpm, qemu-img, Looking Glass, and DynamicGPU are optional.".into(),
            "Veyron never installs packages, joins groups, or confirms GPU roles for you; every fix above is a command you run yourself.".into(),
            "Diagnostics never define, start, or modify virtual machines, packages, networking, or GPU bindings.".into(),
        ],
        logs: logs.iter().map(|line| redact_text(line)).collect(),
    }
}

/// GPUs, IOMMU, and DynamicGPU, as far as they matter for GPU passthrough.
/// DynamicGPU is the authority for GPU roles; Veyron only reports them.
fn gpu_checks(runtime: &AppRuntime) -> Vec<DiagnosticCheck> {
    use veyron_core::gpu::device::IommuState;
    let mut checks = Vec::new();
    match runtime.gpu_manager().inventory() {
        Ok(inventory) => {
            let gpus: Vec<String> = inventory
                .gpus
                .iter()
                .map(|gpu| {
                    let screens: Vec<&str> = gpu
                        .outputs
                        .iter()
                        .filter(|output| output.enabled)
                        .map(|output| output.name.as_str())
                        .collect();
                    format!(
                        "{} at {} ({}{}, driver {}{})",
                        gpu.title(),
                        gpu.pci_address,
                        if gpu.integrated {
                            "integrated"
                        } else {
                            "discrete"
                        },
                        if gpu.boot_display {
                            ", boot display"
                        } else {
                            ""
                        },
                        gpu.current_driver.as_deref().unwrap_or("none"),
                        if screens.is_empty() {
                            String::new()
                        } else {
                            format!(", shows the desktop on {}", screens.join(", "))
                        }
                    )
                })
                .collect();
            checks.push(DiagnosticCheck::new(
                "GPUs",
                !gpus.is_empty(),
                if gpus.is_empty() {
                    "No GPU was found.".to_string()
                } else {
                    gpus.join("; ")
                },
            ));
            let active = inventory.iommu == IommuState::Active;
            checks.push(DiagnosticCheck::optional(
                "IOMMU",
                active,
                if active {
                    format!("Active, with {} groups. Needed for GPU passthrough.", inventory.iommu_groups)
                } else {
                    "Not active. GPU passthrough needs it: enable VT-d or AMD-Vi in the firmware, and add intel_iommu=on (Intel) or iommu=pt (AMD) to the kernel command line.".to_string()
                },
            ));
        }
        Err(error) => checks.push(DiagnosticCheck::new("GPUs", false, error.to_string())),
    }
    let dynamicgpu = runtime.dynamic_gpu();
    let availability = match dynamicgpu.availability() {
        veyron_core::integration::DynamicGpuAvailability::Unchecked => dynamicgpu.probe(),
        known => known,
    };
    let found = !matches!(
        availability,
        veyron_core::integration::DynamicGpuAvailability::Absent { .. }
    );
    // Installed is one question, able to move a GPU another: the roles may be
    // unconfirmed, or the GPU of a vendor that DynamicGPU cannot move yet.
    let program = dynamicgpu.offload();
    let describe_found = match &program {
        veyron_core::integration::OffloadAvailability::Available { program, .. } => program.clone(),
        _ => availability.describe(),
    };
    checks.push(DiagnosticCheck::optional(
        "DynamicGPU",
        found,
        if found {
            format!("Found: {describe_found}.")
        } else {
            format!(
                "{} The Veyron package installs DynamicGPU as /usr/bin/dynamicgpu; a build from source may not have it. DynamicGPU is needed only for GPU roles, Run on GPU, and moving a GPU between Linux and a running machine. Veyron finds it in PATH, in /usr/bin, in the usual folders, or in the folder chosen in Preferences > GPU.",
                availability.describe()
            )
        },
    ));
    if found {
        let selection = dynamicgpu.selection();
        let can_switch = availability.is_usable()
            && selection
                .as_ref()
                .is_none_or(|selection| selection.status.may_switch());
        checks.push(DiagnosticCheck::optional(
            "Runtime GPU switching",
            can_switch,
            if can_switch {
                availability.describe()
            } else if let Some(selection) = selection.filter(|_| availability.is_usable()) {
                format!(
                    "Not on this computer now: {}. {} DynamicGPU moves NVIDIA GPUs only; AMD and Intel GPUs are not supported yet.",
                    selection.status.label(),
                    selection.reasons.join(" ")
                )
            } else {
                format!("{} See INSTALL.md, Moving a GPU.", availability.describe())
            },
        ));
    }
    if found {
        if let Some(selection) = dynamicgpu.selection() {
            let detail = match (
                &selection.host,
                &selection.primary,
                selection.roles_confirmed,
            ) {
                (Some(host), Some(primary), true) => format!(
                    "Confirmed: {} at {} stays with Linux; {} at {} can move to a virtual machine.",
                    host.name, host.address, primary.name, primary.address
                ),
                _ => format!("Not confirmed. {}", veyron_core::integration::ROLE_SETUP),
            };
            checks.push(DiagnosticCheck::optional(
                "DynamicGPU GPU roles",
                selection.roles_confirmed,
                detail,
            ));
        }
        let guard = std::path::Path::new(VM_GUARD).is_file();
        checks.push(DiagnosticCheck::optional(
            "GPU check before a machine starts",
            guard,
            if guard {
                format!("DynamicGPU's libvirt hook is installed ({VM_GUARD}). libvirt refuses to start a machine whose GPU has not been moved, whichever program starts it.")
            } else {
                "DynamicGPU's libvirt hook is not installed. Veyron itself never starts a machine whose GPU is not available, but other programs could. Open DynamicGPU from the application menu; its setup offers to install the hook.".into()
            },
        ));
        let offload = dynamicgpu.offload();
        checks.push(DiagnosticCheck::optional(
            "Programs on the primary GPU",
            offload.is_available(),
            if offload.is_available() {
                format!(
                    "{}. Starts single programs on an NVIDIA primary GPU while Linux has it (GPUs > Run on GPU); AMD and Intel primary GPUs are not supported yet.",
                    offload.describe()
                )
            } else {
                offload.describe()
            },
        ));
    }
    checks
}

pub fn export_report(rendered: &str) -> Result<String, String> {
    let dir = config_dir().map_err(|error| error.to_string())?;
    fs::create_dir_all(&dir).map_err(|err| format!("could not create {}: {err}", dir.display()))?;
    let path = dir.join(format!("diagnostics-{}.txt", unix_seconds()));
    fs::write(&path, rendered)
        .map_err(|err| format!("could not write {}: {err}", path.display()))?;
    Ok(path.display().to_string())
}

/// Checks for the window: what needs attention first, then what is optional
/// and missing, then notes, then everything that is fine.
pub fn check_entries(report: &CompatibilityReport) -> Vec<(String, String)> {
    let rank = |check: &DiagnosticCheck| match (check.available, check.kind) {
        (false, DependencyKind::Required) => 0,
        (false, DependencyKind::Optional) => 1,
        (false, DependencyKind::Informational) => 2,
        (true, _) => 3,
    };
    let mut checks: Vec<&DiagnosticCheck> = report.checks.iter().collect();
    checks.sort_by_key(|check| rank(check));
    checks
        .into_iter()
        .map(|check| {
            let status = match (check.available, check.kind) {
                (false, DependencyKind::Required) => "Needs attention",
                (false, DependencyKind::Optional) => "Optional, not available",
                (false, DependencyKind::Informational) => "Note",
                (true, _) => "OK",
            };
            (format!("{status} · {}", check.name), check.detail.clone())
        })
        .collect()
}

/// One line for the bottom of the window.
pub fn summary(report: &CompatibilityReport) -> Result<String, String> {
    let missing: Vec<String> = report
        .missing_required()
        .iter()
        .map(|check| check.name.clone())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "Veyron cannot manage virtual machines until these are fixed: {}.",
            missing.join(", ")
        ));
    }
    let optional = report
        .checks
        .iter()
        .filter(|check| !check.available && check.kind == DependencyKind::Optional)
        .count();
    Ok(match optional {
        0 => "Everything Veyron uses is available.".into(),
        1 => "Everything required is available. One optional item is not available.".into(),
        count => {
            format!("Everything required is available. {count} optional items are not available.")
        }
    })
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn timestamp() -> String {
    utc(unix_seconds())
}

/// Format seconds since 1970 as a UTC date and time.
pub(crate) fn utc(seconds: u64) -> String {
    // Days to a civil date, counting years from March so leap days come last.
    let days = seconds / 86400 + 719_468;
    let era_day = days % 146_097;
    let era_year = (era_day - era_day / 1460 + era_day / 36_524 - era_day / 146_096) / 365;
    let year_day = era_day - (365 * era_year + era_year / 4 - era_year / 100);
    let shifted = (5 * year_day + 2) / 153;
    let day = year_day - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = era_year + days / 146_097 * 400 + u64::from(month <= 2);
    let (hour, minute, second) = (seconds / 3600 % 24, seconds / 60 % 60, seconds % 60);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_dates_are_readable() {
        assert_eq!(utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc(951_782_400), "2000-02-29 00:00:00 UTC");
        assert_eq!(utc(1_767_225_599), "2025-12-31 23:59:59 UTC");
    }

    #[test]
    fn report_includes_host_and_viewer_checks_without_secrets() {
        let report = collect_report(None, ConnectionChoice::Session, &["passwd=hidden".into()]);
        assert!(report.checks.iter().any(|check| check.name == "QEMU"));
        assert!(report
            .checks
            .iter()
            .any(|check| check.name == "SPICE viewer"));
        assert!(report
            .checks
            .iter()
            .any(|check| check.name == "QEMU" && check.kind == DependencyKind::Required));
        assert!(report.checks.iter().any(|check| {
            check.name == "SPICE viewer" && check.kind == DependencyKind::Optional
        }));
        let rendered = report.render();
        assert!(!rendered.contains("hidden"));
        assert!(rendered.contains("qemu:///session"));
        assert!(rendered.contains("never installs packages"));
    }

    #[test]
    fn problems_are_listed_before_what_is_fine() {
        let report = CompatibilityReport {
            checks: vec![
                DiagnosticCheck::required("QEMU", true, "/usr/bin/qemu-system-x86_64"),
                DiagnosticCheck::optional("swtpm", false, "missing"),
                DiagnosticCheck::required("KVM", false, "missing"),
            ],
            ..Default::default()
        };
        let entries = check_entries(&report);
        assert_eq!(entries[0].0, "Needs attention · KVM");
        assert_eq!(entries[1].0, "Optional, not available · swtpm");
        assert_eq!(entries[2].0, "OK · QEMU");
        assert!(summary(&report).unwrap_err().contains("KVM"));
        let fine = CompatibilityReport {
            checks: vec![DiagnosticCheck::optional("swtpm", false, "missing")],
            ..Default::default()
        };
        assert!(summary(&fine).unwrap().contains("One optional item"));
    }
}
