//! libvirt connection privilege explanations.
//!
//! Veyron never elevates privileges, invokes `sudo`, or silently retries a
//! failed connection with a more privileged URI. The two operations that ask an
//! administrator, a GPU transfer and access to a drive, are separate.

/// Privilege model of a libvirt connection URI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionPrivilege {
    Session,
    System,
    Other,
}

impl ConnectionPrivilege {
    pub fn from_uri(uri: &str) -> Self {
        match uri.trim() {
            "qemu:///session" => Self::Session,
            "qemu:///system" => Self::System,
            _ => Self::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Session => "unprivileged session connection",
            Self::System => "system connection",
            Self::Other => "custom connection",
        }
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::Session => {
                "qemu:///session runs as the current user. It does not require administrator rights, and it cannot manage most host PCI or bridged networking devices."
            }
            Self::System => {
                "qemu:///system talks to the system libvirt daemon. Access usually requires membership in the libvirt group or an administrator-approved polkit action. Veyron never requests elevation automatically."
            }
            Self::Other => {
                "This libvirt URI is not one of the two manager defaults. Confirm that the current user is allowed to open it before retrying."
            }
        }
    }

    pub fn elevated(self) -> bool {
        matches!(self, Self::System)
    }
}

/// Extra recovery text for a failed connection attempt.
pub fn connection_failure_hint(uri: &str, permission_denied: bool) -> String {
    let privilege = ConnectionPrivilege::from_uri(uri);
    if permission_denied {
        format!(
            "{} Access was refused. {}",
            privilege.explanation(),
            if privilege.elevated() {
                "Ask an administrator to grant libvirt access, or switch to qemu:///session."
            } else {
                "Confirm that the session libvirt socket is available for this user."
            }
        )
    } else {
        format!(
            "{} Check that libvirt is installed and that the selected connection is running.",
            privilege.explanation()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_and_system_privileges_are_distinct() {
        assert!(!ConnectionPrivilege::from_uri("qemu:///session").elevated());
        assert!(ConnectionPrivilege::from_uri("qemu:///system").elevated());
        assert!(ConnectionPrivilege::from_uri("qemu:///system")
            .explanation()
            .contains("never requests elevation"));
    }

    #[test]
    fn permission_failures_explain_next_steps() {
        let hint = connection_failure_hint("qemu:///system", true);
        assert!(hint.contains("libvirt"));
        assert!(hint.contains("qemu:///session"));
    }
}
