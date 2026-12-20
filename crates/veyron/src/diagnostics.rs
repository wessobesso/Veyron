use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use veyron_core::diagnostics::{CompatibilityReport, DiagnosticCheck};
use veyron_core::permissions::ConnectionPrivilege;
use veyron_core::prefs::config_dir;
use veyron_core::redact::redact_text;
use veyron_virt::{collect_host_checks, collect_viewer_checks, LibvirtHypervisor};

use crate::session::ConnectionChoice;

pub fn collect_report(
    hypervisor: Option<&LibvirtHypervisor>,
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

    if let Some(backend) = hypervisor {
        match backend.diagnostic_backends() {
            Ok((storage, network)) => {
                checks.push(DiagnosticCheck::new(
                    "Storage backends",
                    !storage.is_empty(),
                    if storage.is_empty() {
                        "no storage pools are visible on the current connection".into()
                    } else {
                        storage.join(", ")
                    },
                ));
                checks.push(DiagnosticCheck::new(
                    "Network backends",
                    !network.is_empty(),
                    if network.is_empty() {
                        "no virtual networks are visible on the current connection".into()
                    } else {
                        network.join(", ")
                    },
                ));
            }
            Err(error) => {
                checks.push(DiagnosticCheck::new(
                    "Current libvirt backends",
                    false,
                    error.to_string(),
                ));
            }
        }
    } else {
        checks.push(DiagnosticCheck::new(
            "Current libvirt backends",
            false,
            "diagnostics did not open a privileged connection; connect from the manager to inspect storage and network backends",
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
            "Diagnostics never define, start, or modify virtual machines, packages, networking, or GPU bindings.".into(),
        ],
        logs: logs.iter().map(|line| redact_text(line)).collect(),
    }
}

pub fn export_report(report: &CompatibilityReport) -> Result<String, String> {
    let dir = config_dir().map_err(|error| error.to_string())?;
    fs::create_dir_all(&dir).map_err(|err| format!("could not create {}: {err}", dir.display()))?;
    let path = dir.join(format!("diagnostics-{}.txt", timestamp().replace(':', "")));
    let rendered = report.render();
    fs::write(&path, rendered)
        .map_err(|err| format!("could not write {}: {err}", path.display()))?;
    Ok(path.display().to_string())
}

pub fn check_entries(report: &CompatibilityReport) -> Vec<(String, String)> {
    report
        .checks
        .iter()
        .map(|check| {
            (
                format!(
                    "{} · {} · {}",
                    check.name,
                    check.kind.label(),
                    check.status_label()
                ),
                check.detail.clone(),
            )
        })
        .collect()
}

fn timestamp() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs().to_string())
        .unwrap_or_else(|_| "0".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_includes_host_and_viewer_checks_without_secrets() {
        let report = collect_report(None, ConnectionChoice::Session, &["passwd=hidden".into()]);
        assert!(report.checks.iter().any(|check| check.name == "QEMU"));
        assert!(report
            .checks
            .iter()
            .any(|check| check.name == "SPICE viewer"));
        assert!(report.checks.iter().any(|check| check.name == "QEMU"
            && check.kind == veyron_core::diagnostics::DependencyKind::Required));
        assert!(report.checks.iter().any(|check| {
            check.name == "SPICE viewer"
                && check.kind == veyron_core::diagnostics::DependencyKind::Optional
        }));
        let rendered = report.render();
        assert!(!rendered.contains("hidden"));
        assert!(rendered.contains("qemu:///session"));
        assert!(rendered.contains("never installs packages"));
    }
}
