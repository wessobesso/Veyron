use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use veyron_core::diagnostics::{CompatibilityReport, DiagnosticCheck};
use veyron_core::permissions::ConnectionPrivilege;
use veyron_core::prefs::config_dir;
use veyron_core::redact::redact_text;
use veyron_core::AppRuntime;
use veyron_virt::{collect_host_checks, collect_viewer_checks};

use crate::session::ConnectionChoice;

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
        let (available, detail) = match runtime.list_networks() {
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
    } else {
        checks.push(DiagnosticCheck::new(
            "Libvirt connection",
            false,
            "not checked here; open System compatibility in the manager to inspect the connection",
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

pub fn export_report(rendered: &str) -> Result<String, String> {
    let dir = config_dir().map_err(|error| error.to_string())?;
    fs::create_dir_all(&dir).map_err(|err| format!("could not create {}: {err}", dir.display()))?;
    let path = dir.join(format!("diagnostics-{}.txt", unix_seconds()));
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

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn timestamp() -> String {
    utc(unix_seconds())
}

/// Format seconds since 1970 as a UTC date and time.
fn utc(seconds: u64) -> String {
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
