use veyron_core::error::Error;
use virt::enumutil::Enum;
use virt::error::{Error as VirtError, ErrorNumber};

/// Map a libvirt error into a Veyron domain error.
pub fn map_virt_error(err: VirtError, context: &str) -> Error {
    let message = format!("{context}: {}", err.message());
    let kind = match err.code() {
        Enum::Known(code) => classify_libvirt_code(code, err.message()),
        Enum::Unknown(_) if looks_like_permission(err.message()) => MappedKind::PermissionDenied,
        Enum::Unknown(_) if looks_like_connect_failure(err.message()) => {
            MappedKind::ConnectionFailed
        }
        Enum::Unknown(_) => MappedKind::Hypervisor,
    };
    map_error_kind(kind, message)
}

/// Why a paused machine does not continue. After an internal error QEMU only
/// accepts a reset, and says so without the reason.
pub fn resume_error(err: VirtError) -> Error {
    match needs_reset(err.message()) {
        true => Error::InvalidState(NEEDS_RESET.into()),
        false => map_virt_error(err, "resume virtual machine"),
    }
}

const NEEDS_RESET: &str = "QEMU stopped this machine after an internal error and cannot continue it. What was not saved in the guest is lost; the only way out is Force Stop and a new start. The reason is at the end of the QEMU log of the machine, for the system connection in /var/log/libvirt/qemu (readable by root).";

fn needs_reset(message: &str) -> bool {
    message.contains("Resetting the Virtual Machine is required")
}

fn map_error_kind(kind: MappedKind, message: impl Into<String>) -> Error {
    let message = message.into();
    match kind {
        MappedKind::PermissionDenied => Error::PermissionDenied(message),
        MappedKind::NotFound => Error::NotFound(message),
        MappedKind::ConnectionFailed => Error::ConnectionFailed(message),
        MappedKind::Hypervisor => Error::Hypervisor(message),
        MappedKind::AlreadyExists => Error::AlreadyExists(message),
        MappedKind::InvalidState => Error::InvalidState(message),
    }
}

/// Classification used by mapping and by unit tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MappedKind {
    PermissionDenied,
    NotFound,
    ConnectionFailed,
    Hypervisor,
    AlreadyExists,
    InvalidState,
}

fn classify_libvirt_code(code: ErrorNumber, message: &str) -> MappedKind {
    match code {
        ErrorNumber::AccessDenied | ErrorNumber::AuthFailed => MappedKind::PermissionDenied,
        ErrorNumber::NoDomain
        | ErrorNumber::InvalidDomain
        | ErrorNumber::NoStoragePool
        | ErrorNumber::NoStorageVolume
        | ErrorNumber::NoNetwork => MappedKind::NotFound,
        ErrorNumber::OperationInvalid => MappedKind::InvalidState,
        ErrorNumber::StorageVolExist | ErrorNumber::NetworkExist => MappedKind::AlreadyExists,
        ErrorNumber::NoConnect | ErrorNumber::InvalidConn | ErrorNumber::UnknownHost => {
            MappedKind::ConnectionFailed
        }
        // Any failed system call, such as opening a disk or creating a bridge.
        ErrorNumber::SystemError
            if message.to_ascii_lowercase().contains("socket")
                && !looks_like_permission(message) =>
        {
            MappedKind::ConnectionFailed
        }
        _ if looks_like_permission(message) => MappedKind::PermissionDenied,
        _ if looks_like_connect_failure(message) => MappedKind::ConnectionFailed,
        _ => MappedKind::Hypervisor,
    }
}

fn looks_like_permission(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("permission denied")
        || lower.contains("access denied")
        || lower.contains("not authorized")
        || lower.contains("authentication failed")
        || lower.contains("operation not permitted")
}

fn looks_like_connect_failure(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("failed to connect")
        || lower.contains("no connection driver")
        || lower.contains("connection refused")
        || lower.contains("no such file")
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::error::Error;

    #[test]
    fn a_resume_that_needs_a_reset_is_explained() {
        assert!(needs_reset("internal error: unable to execute QEMU command 'cont': Resetting the Virtual Machine is required"));
        assert!(!needs_reset("domain is already running"));
        assert!(NEEDS_RESET.contains("Force Stop"));
        assert!(NEEDS_RESET.contains("/var/log/libvirt/qemu"));
    }

    #[test]
    fn permission_and_auth_codes_map_to_permission_denied() {
        assert_eq!(
            classify_libvirt_code(ErrorNumber::AccessDenied, "denied"),
            MappedKind::PermissionDenied
        );
        assert_eq!(
            classify_libvirt_code(ErrorNumber::AuthFailed, "auth"),
            MappedKind::PermissionDenied
        );
        assert!(matches!(
            map_error_kind(
                MappedKind::PermissionDenied,
                "qemu:///system: access denied"
            ),
            Error::PermissionDenied(_)
        ));
        assert!(looks_like_permission(
            "error creating bridge interface virbr1: Operation not permitted"
        ));
    }

    #[test]
    fn missing_socket_maps_to_connection_failed() {
        assert_eq!(
            classify_libvirt_code(ErrorNumber::NoConnect, "failed to connect to socket"),
            MappedKind::ConnectionFailed
        );
        assert_eq!(
            classify_libvirt_code(ErrorNumber::InternalError, "Failed to connect socket"),
            MappedKind::ConnectionFailed
        );
    }

    #[test]
    fn failed_system_calls_are_not_connection_problems() {
        let kind = |message| classify_libvirt_code(ErrorNumber::SystemError, message);
        assert_eq!(
            kind("error creating bridge interface virbr1: Operation not permitted"),
            MappedKind::PermissionDenied
        );
        assert_eq!(
            kind("cannot write '/pool/a.qcow2': No space left on device"),
            MappedKind::Hypervisor
        );
    }

    #[test]
    fn missing_domain_maps_to_not_found() {
        assert_eq!(
            classify_libvirt_code(ErrorNumber::NoDomain, "Domain not found"),
            MappedKind::NotFound
        );
    }

    #[test]
    fn missing_network_maps_to_not_found() {
        assert_eq!(
            classify_libvirt_code(ErrorNumber::NoNetwork, "Network not found"),
            MappedKind::NotFound
        );
        assert_eq!(
            classify_libvirt_code(ErrorNumber::NetworkExist, "Network already exists"),
            MappedKind::AlreadyExists
        );
    }

    #[test]
    fn invalid_operation_maps_to_invalid_state() {
        assert_eq!(
            classify_libvirt_code(ErrorNumber::OperationInvalid, "domain is not running"),
            MappedKind::InvalidState
        );
        assert!(matches!(
            map_error_kind(
                MappedKind::InvalidState,
                "pause virtual machine: domain is not running"
            ),
            Error::InvalidState(_)
        ));
    }
}
