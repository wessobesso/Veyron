//! Command-line entry points that do not open the desktop window.

use veyron_core::diagnostics::CompatibilityReport;

use crate::diagnostics::collect_report;
use crate::identity::{version, APP_NAME, LICENSE_ID};
use crate::session::ConnectionChoice;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Gui,
    Help,
    Version,
    Diagnostics,
    CheckDeps,
}

pub fn parse<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut action = CliAction::Gui;
    for arg in args {
        match arg.as_ref() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--diagnostics" => action = CliAction::Diagnostics,
            "--check-deps" => action = CliAction::CheckDeps,
            "--disconnected" => {
                std::env::set_var("VEYRON_DISCONNECTED", "1");
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option: {other}"));
            }
            _ => {
                // File arguments from the desktop environment launch the manager.
                // Import remains an explicit action inside the UI.
            }
        }
    }
    Ok(action)
}

pub fn help_text() -> String {
    format!(
        "\
{APP_NAME} {version} — Linux desktop virtualization manager

Usage:
  veyron [options] [file...]

Options:
  -h, --help          Show this help
  -V, --version       Show version and license
      --diagnostics   Print a read-only host compatibility report
      --check-deps    Exit 0 when required host components are present
      --disconnected  Start with the disconnected backend

Veyron never installs packages, elevates privileges, or changes host
networking, GPU ownership, or DynamicGPU configuration.

License: {LICENSE_ID}
",
        version = version()
    )
}

pub fn version_text() -> String {
    format!(
        "{APP_NAME} {}\nLicense: {LICENSE_ID}\nThis program comes with ABSOLUTELY NO WARRANTY.\n",
        version()
    )
}

pub fn host_report() -> CompatibilityReport {
    collect_report(None, ConnectionChoice::Session, &[])
}

pub fn print_diagnostics() {
    print!("{}", host_report().render());
}

/// Returns true when every required host component is present.
pub fn check_deps() -> bool {
    let report = host_report();
    print!("{}", report.render());
    let missing = report.missing_required();
    if missing.is_empty() {
        println!("All required host components were detected.");
        true
    } else {
        eprintln!("Missing required host components:");
        for check in missing {
            eprintln!("- {}: {}", check.name, check.detail);
        }
        eprintln!("Install the missing components with your distribution package manager.");
        eprintln!("Veyron will not install them automatically.");
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_and_version_flags_are_recognized() {
        assert_eq!(parse(["--help"]).unwrap(), CliAction::Help);
        assert_eq!(parse(["-V"]).unwrap(), CliAction::Version);
        assert_eq!(parse(["--diagnostics"]).unwrap(), CliAction::Diagnostics);
        assert_eq!(parse(["--check-deps"]).unwrap(), CliAction::CheckDeps);
        assert_eq!(parse(["guest.qcow2"]).unwrap(), CliAction::Gui);
        assert!(parse(["--install-packages"]).is_err());
    }

    #[test]
    fn version_text_includes_gpl() {
        let text = version_text();
        assert!(text.contains("GPL-3.0-or-later"));
        assert!(text.contains("NO WARRANTY"));
    }
}
