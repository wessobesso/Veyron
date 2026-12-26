use veyron_core::vm::StateReason;
use veyron_core::vm::VmPowerState;
use virt::domain::{
    DomainPausedReason, DomainRunningReason, DomainShutoffReason, DomainState, DomainStateEnum,
    DomainStateReason, DomainStateReasonEnum,
};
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
        Enum::Known(DomainState::Paused) => VmPowerState::Paused,
        Enum::Known(DomainState::PMSuspended) => VmPowerState::Asleep,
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

/// Why libvirt says the domain is in its state.
pub fn map_state_reason(reason: &DomainStateReasonEnum) -> StateReason {
    let Enum::Known(reason) = reason else {
        return StateReason::Ordinary;
    };
    match reason {
        DomainStateReason::PMSuspended(_) => StateReason::GuestSleeps,
        DomainStateReason::Crashed(_) => StateReason::GuestCrashed,
        DomainStateReason::Paused(Enum::Known(reason)) => match reason {
            DomainPausedReason::User => StateReason::PausedByUser,
            DomainPausedReason::IOError => StateReason::DiskError,
            DomainPausedReason::Watchdog => StateReason::Watchdog,
            DomainPausedReason::Crashed => StateReason::GuestCrashed,
            DomainPausedReason::Unknown | DomainPausedReason::APIError => StateReason::Unexplained,
            DomainPausedReason::ShuttingDown => StateReason::GuestShutdown,
            _ => StateReason::Working,
        },
        DomainStateReason::Paused(Enum::Unknown(_)) => StateReason::Unexplained,
        DomainStateReason::Running(Enum::Known(reason)) => match reason {
            DomainRunningReason::Wakeup => StateReason::WokeUp,
            DomainRunningReason::Unpaused => StateReason::Resumed,
            DomainRunningReason::Crashed => StateReason::GuestCrashed,
            _ => StateReason::Ordinary,
        },
        DomainStateReason::Shutoff(Enum::Known(reason)) => match reason {
            DomainShutoffReason::Shutdown => StateReason::GuestShutdown,
            DomainShutoffReason::Destroyed => StateReason::ForcedOff,
            DomainShutoffReason::Crashed => StateReason::QemuEnded,
            DomainShutoffReason::Failed => StateReason::StartFailed,
            _ => StateReason::Ordinary,
        },
        _ => StateReason::Ordinary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sleeping_guest_is_not_a_paused_machine() {
        assert_eq!(
            map_domain_state(Enum::Known(DomainState::PMSuspended), false),
            VmPowerState::Asleep
        );
    }

    #[test]
    fn a_pause_keeps_its_reason() {
        let paused =
            |reason| map_state_reason(&Enum::Known(DomainStateReason::Paused(Enum::Known(reason))));
        assert_eq!(paused(DomainPausedReason::User), StateReason::PausedByUser);
        assert_eq!(paused(DomainPausedReason::IOError), StateReason::DiskError);
        assert_eq!(paused(DomainPausedReason::Watchdog), StateReason::Watchdog);
        assert_eq!(paused(DomainPausedReason::Snapshot), StateReason::Working);
        for unwanted in [
            DomainPausedReason::Unknown,
            DomainPausedReason::IOError,
            DomainPausedReason::Watchdog,
            DomainPausedReason::Crashed,
        ] {
            assert!(paused(unwanted).is_problem());
            assert!(!paused(unwanted).describe().is_empty());
        }
        assert!(!paused(DomainPausedReason::User).is_problem());
    }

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
