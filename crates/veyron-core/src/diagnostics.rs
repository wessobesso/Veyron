//! System compatibility report types and secret-free rendering.

use crate::redact::redact_text;

/// Whether a host component is required, optional, or only informational.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependencyKind {
    Required,
    Optional,
    Informational,
}

impl DependencyKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Optional => "optional",
            Self::Informational => "info",
        }
    }
}

/// Presence of one host dependency or capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticCheck {
    pub name: String,
    pub available: bool,
    pub detail: String,
    pub kind: DependencyKind,
}

impl DiagnosticCheck {
    pub fn new(name: impl Into<String>, available: bool, detail: impl Into<String>) -> Self {
        Self::with_kind(name, available, detail, DependencyKind::Informational)
    }

    pub fn required(name: impl Into<String>, available: bool, detail: impl Into<String>) -> Self {
        Self::with_kind(name, available, detail, DependencyKind::Required)
    }

    pub fn optional(name: impl Into<String>, available: bool, detail: impl Into<String>) -> Self {
        Self::with_kind(name, available, detail, DependencyKind::Optional)
    }

    pub fn with_kind(
        name: impl Into<String>,
        available: bool,
        detail: impl Into<String>,
        kind: DependencyKind,
    ) -> Self {
        Self {
            name: name.into(),
            available,
            detail: redact_text(&detail.into()),
            kind,
        }
    }

    pub fn status_label(&self) -> &'static str {
        if self.available {
            "available"
        } else {
            "missing"
        }
    }
}

/// Read-only compatibility report for the current host and manager.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CompatibilityReport {
    pub generated_at: String,
    pub application_version: String,
    pub checks: Vec<DiagnosticCheck>,
    pub notes: Vec<String>,
    pub logs: Vec<String>,
}

impl CompatibilityReport {
    pub fn missing(&self) -> Vec<&DiagnosticCheck> {
        self.checks
            .iter()
            .filter(|check| !check.available)
            .collect()
    }

    pub fn missing_required(&self) -> Vec<&DiagnosticCheck> {
        self.checks
            .iter()
            .filter(|check| !check.available && check.kind == DependencyKind::Required)
            .collect()
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("Veyron system compatibility report\n");
        out.push_str(&format!("Generated: {}\n", self.generated_at));
        out.push_str(&format!("Application: {}\n\n", self.application_version));
        out.push_str("Required components are needed to manage virtual machines.\n");
        out.push_str(
            "Optional components enable extra features such as UEFI guests or external consoles.\n",
        );
        out.push_str("Veyron never installs packages or changes host virtualization settings.\n\n");
        out.push_str("Checks\n");
        for check in &self.checks {
            out.push_str(&format!(
                "- {} [{}]: {} — {}\n",
                check.name,
                check.kind.label(),
                check.status_label(),
                check.detail
            ));
        }
        if !self.notes.is_empty() {
            out.push_str("\nNotes\n");
            for note in &self.notes {
                out.push_str(&format!("- {}\n", redact_text(note)));
            }
        }
        if !self.logs.is_empty() {
            out.push_str("\nRecent application log\n");
            for line in &self.logs {
                out.push_str(&format!("{}\n", redact_text(line)));
            }
        }
        out.push_str("\nThis report excludes domain XML, disk contents, console passwords, and other secrets.\n");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendered_report_redacts_secrets_and_lists_missing_tools() {
        let report = CompatibilityReport {
            generated_at: "now".into(),
            application_version: "0.1.0".into(),
            checks: vec![
                DiagnosticCheck::required("QEMU", true, "/usr/bin/qemu-system-x86_64"),
                DiagnosticCheck::optional("SPICE viewer", false, "remote-viewer was not found"),
            ],
            notes: vec!["Console password=hidden".into()],
            logs: vec!["token=abc".into()],
        };
        let rendered = report.render();
        assert!(rendered.contains("SPICE viewer [optional]: missing"));
        assert!(rendered.contains("QEMU [required]: available"));
        assert!(!rendered.contains("hidden"));
        assert!(!rendered.contains("abc"));
        assert_eq!(report.missing().len(), 1);
        assert!(report.missing_required().is_empty());
    }
}
