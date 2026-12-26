use crate::error::{Error, Result};
use crate::ids::VmId;
use crate::vm::state::VmPowerState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmStorageRemovalPath {
    pub path: String,
    pub deletable: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmRemovalPreview {
    pub id: VmId,
    pub name: String,
    pub state: VmPowerState,
    pub has_saved_state: bool,
    pub storage: Vec<VmStorageRemovalPath>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscardSavedStateRequest {
    pub vm_id: VmId,
    pub confirmed: bool,
}

impl DiscardSavedStateRequest {
    pub fn validate(&self) -> Result<()> {
        if self.confirmed {
            Ok(())
        } else {
            Err(Error::SavedStateDiscardConfirmationRequired)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveVmRequest {
    pub vm_id: VmId,
    /// Exact, preflighted Veyron-owned volume paths selected by the user.
    pub delete_storage_paths: Vec<String>,
    pub confirmed: bool,
}

impl RemoveVmRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::VmRemovalConfirmationRequired);
        }
        let mut paths = self.delete_storage_paths.clone();
        paths.sort();
        paths.dedup();
        if paths.len() != self.delete_storage_paths.len() {
            return Err(Error::InvalidConfig(
                "storage paths can be selected only once for removal".into(),
            ));
        }
        if self
            .delete_storage_paths
            .iter()
            .any(|path| !std::path::Path::new(path).is_absolute())
        {
            return Err(Error::InvalidConfig(
                "storage deletion requires absolute paths".into(),
            ));
        }
        Ok(())
    }
}

pub fn require_removable_state(state: VmPowerState) -> Result<()> {
    if state == VmPowerState::ShutOff {
        Ok(())
    } else {
        Err(Error::InvalidState(format!(
            "virtual machines can be removed only while powered off; this virtual machine is {}",
            match state {
                VmPowerState::Running => "running",
                VmPowerState::Paused => "paused",
                VmPowerState::Asleep => "asleep",
                VmPowerState::Saved => "saved; discard its saved state separately first",
                VmPowerState::Crashed => "crashed",
                VmPowerState::Undefined => "undefined",
                VmPowerState::ShutOff => "powered off",
            }
        )))
    }
}

pub fn require_saved_state(state: VmPowerState) -> Result<()> {
    if state == VmPowerState::Saved {
        Ok(())
    } else {
        Err(Error::InvalidState(
            "saved state can be discarded only for a virtual machine with saved state".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_requires_confirmation_and_only_shutoff_state() {
        let request = RemoveVmRequest {
            vm_id: VmId::new("vm"),
            delete_storage_paths: Vec::new(),
            confirmed: false,
        };
        assert!(matches!(
            request.validate(),
            Err(Error::VmRemovalConfirmationRequired)
        ));
        for state in [
            VmPowerState::Running,
            VmPowerState::Paused,
            VmPowerState::Saved,
        ] {
            assert!(require_removable_state(state).is_err());
        }
        assert!(require_removable_state(VmPowerState::ShutOff).is_ok());
    }

    #[test]
    fn storage_removal_paths_must_be_absolute_and_unique() {
        let base = RemoveVmRequest {
            vm_id: VmId::new("vm"),
            delete_storage_paths: vec!["/tmp/disk.qcow2".into()],
            confirmed: true,
        };
        assert!(base.validate().is_ok());
        let mut duplicate = base.clone();
        duplicate
            .delete_storage_paths
            .push("/tmp/disk.qcow2".into());
        assert!(duplicate.validate().is_err());
        let mut relative = base;
        relative.delete_storage_paths = vec!["disk.qcow2".into()];
        assert!(relative.validate().is_err());
    }

    #[test]
    fn saved_state_discard_requires_confirmation_and_saved_state() {
        assert!(matches!(
            DiscardSavedStateRequest {
                vm_id: VmId::new("vm"),
                confirmed: false,
            }
            .validate(),
            Err(Error::SavedStateDiscardConfirmationRequired)
        ));
        assert!(require_saved_state(VmPowerState::Saved).is_ok());
        assert!(require_saved_state(VmPowerState::ShutOff).is_err());
    }
}
