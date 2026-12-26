use crate::error::{Error, Result};
use crate::vm::state::VmPowerState;

/// Lifecycle operations Veyron can request from a hypervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleOp {
    Start,
    Pause,
    Resume,
    Shutdown,
    ForceStop,
}

impl LifecycleOp {
    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Shutdown => "shut down",
            Self::ForceStop => "force stop",
        }
    }
}

impl VmPowerState {
    /// Whether this power state accepts the requested lifecycle operation.
    pub fn allows(self, op: LifecycleOp) -> bool {
        match op {
            LifecycleOp::Start => {
                matches!(self, Self::ShutOff | Self::Saved | Self::Crashed)
            }
            LifecycleOp::Pause => matches!(self, Self::Running),
            LifecycleOp::Resume => matches!(self, Self::Paused | Self::Asleep),
            LifecycleOp::Shutdown => matches!(self, Self::Running),
            LifecycleOp::ForceStop => self.is_active() || self == Self::Crashed,
        }
    }
}

pub fn require_transition(state: VmPowerState, op: LifecycleOp) -> Result<()> {
    if state.allows(op) {
        Ok(())
    } else {
        Err(Error::InvalidState(format!(
            "cannot {} a virtual machine that is {}",
            op.label(),
            state_phrase(state)
        )))
    }
}

pub fn require_force_stop_confirmation(confirmed: bool) -> Result<()> {
    if confirmed {
        Ok(())
    } else {
        Err(Error::ForceStopConfirmationRequired)
    }
}

fn state_phrase(state: VmPowerState) -> &'static str {
    match state {
        VmPowerState::Undefined => "undefined",
        VmPowerState::ShutOff => "powered off",
        VmPowerState::Running => "running",
        VmPowerState::Paused => "paused",
        VmPowerState::Asleep => "asleep",
        VmPowerState::Saved => "saved",
        VmPowerState::Crashed => "crashed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_is_allowed_from_powered_off_saved_and_crashed() {
        assert!(VmPowerState::ShutOff.allows(LifecycleOp::Start));
        assert!(VmPowerState::Saved.allows(LifecycleOp::Start));
        assert!(VmPowerState::Crashed.allows(LifecycleOp::Start));
        assert!(!VmPowerState::Running.allows(LifecycleOp::Start));
        assert!(!VmPowerState::Paused.allows(LifecycleOp::Start));
    }

    #[test]
    fn pause_resume_and_shutdown_follow_running_state() {
        assert!(VmPowerState::Running.allows(LifecycleOp::Pause));
        assert!(VmPowerState::Running.allows(LifecycleOp::Shutdown));
        assert!(!VmPowerState::Paused.allows(LifecycleOp::Pause));
        assert!(!VmPowerState::Paused.allows(LifecycleOp::Shutdown));
        assert!(VmPowerState::Paused.allows(LifecycleOp::Resume));
        assert!(!VmPowerState::Running.allows(LifecycleOp::Resume));
    }

    #[test]
    fn force_stop_requires_an_active_or_crashed_guest() {
        assert!(VmPowerState::Running.allows(LifecycleOp::ForceStop));
        assert!(VmPowerState::Paused.allows(LifecycleOp::ForceStop));
        assert!(VmPowerState::Crashed.allows(LifecycleOp::ForceStop));
        assert!(!VmPowerState::ShutOff.allows(LifecycleOp::ForceStop));
        assert!(!VmPowerState::Saved.allows(LifecycleOp::ForceStop));
    }

    #[test]
    fn invalid_transition_reports_the_current_state() {
        let error = require_transition(VmPowerState::ShutOff, LifecycleOp::Pause).unwrap_err();
        assert!(matches!(error, Error::InvalidState(_)));
        assert!(error.to_string().contains("powered off"));
    }

    #[test]
    fn force_stop_without_confirmation_is_rejected() {
        assert!(matches!(
            require_force_stop_confirmation(false),
            Err(Error::ForceStopConfirmationRequired)
        ));
        require_force_stop_confirmation(true).unwrap();
    }

    #[test]
    fn a_sleeping_guest_can_only_be_woken_or_forced_off() {
        let asleep = VmPowerState::Asleep;
        assert!(asleep.is_active());
        assert!(asleep.allows(LifecycleOp::Resume));
        assert!(asleep.allows(LifecycleOp::ForceStop));
        assert!(!asleep.allows(LifecycleOp::Start));
        assert!(!asleep.allows(LifecycleOp::Pause));
        assert!(!asleep.allows(LifecycleOp::Shutdown));
    }
}
