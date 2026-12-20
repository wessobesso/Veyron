use veyron_core::vm::VmPowerState;
use virt::domain::{DomainState, DomainStateEnum};
use virt::enumutil::Enum;

/// Map a libvirt domain state onto Veyron's power-state model.
///
/// Managed save is applied separately: a shut-off domain with a saved runtime
/// is reported as [`VmPowerState::Saved`].
pub fn map_domain_state(state: DomainStateEnum, managed_save: bool) -> VmPowerState {
    match state {
        Enum::Known(DomainState::NoState) => VmPowerState::Undefined,
        Enum::Known(DomainState::Running | DomainState::Blocked | DomainState::Shutdown) => {
            VmPowerState::Running
        }
        Enum::Known(DomainState::Paused | DomainState::PMSuspended) => VmPowerState::Paused,
        Enum::Known(DomainState::Shutoff) => {
            if managed_save {
                VmPowerState::Saved
            } else {
                VmPowerState::ShutOff
            }
        }
        Enum::Known(DomainState::Crashed) => VmPowerState::Crashed,
        Enum::Unknown(_) => VmPowerState::Undefined,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutoff_without_save_is_powered_off() {
        assert_eq!(
            map_domain_state(Enum::Known(DomainState::Shutoff), false),
            VmPowerState::ShutOff
        );
    }

    #[test]
    fn shutoff_with_managed_save_is_saved() {
        assert_eq!(
            map_domain_state(Enum::Known(DomainState::Shutoff), true),
            VmPowerState::Saved
        );
    }

    #[test]
    fn paused_and_running_states_map_directly() {
        assert_eq!(
            map_domain_state(Enum::Known(DomainState::Running), false),
            VmPowerState::Running
        );
        assert_eq!(
            map_domain_state(Enum::Known(DomainState::Paused), false),
            VmPowerState::Paused
        );
        assert_eq!(
            map_domain_state(Enum::Known(DomainState::Crashed), false),
            VmPowerState::Crashed
        );
    }
}
