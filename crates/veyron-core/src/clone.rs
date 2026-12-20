use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::error::{Error, Result};
use crate::ids::VmId;
use crate::storage::validate_volume_name;
use crate::vm::create::validate_machine_name;
use crate::vm::state::{VmPowerState, VmSummary};

/// Full copies disks independently. Linked clones use overlays when the backend supports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneKind {
    Full,
    Linked,
}

impl CloneKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Linked => "linked",
        }
    }
}

/// Destination name for one cloned disk volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneDiskTarget {
    pub source_path: String,
    pub target_name: String,
}

/// Confirmed request to clone a virtual machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneVmRequest {
    pub source_id: VmId,
    pub name: String,
    pub kind: CloneKind,
    pub pool: String,
    pub disks: Vec<CloneDiskTarget>,
    pub confirmed: bool,
}

/// Outcome of a successful clone. The new VM is defined and powered off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneVmOutcome {
    pub summary: VmSummary,
    pub disk_paths: Vec<String>,
    pub kind: CloneKind,
}

/// Disk names suggested for a clone destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneDiskSuggestion {
    pub source_path: String,
    pub source_name: String,
    pub suggested_name: String,
}

/// Progress reported while a clone copies disks and defines the new guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneProgress {
    pub percent: u8,
    pub message: String,
}

impl CloneProgress {
    pub fn new(percent: u8, message: impl Into<String>) -> Self {
        Self {
            percent: percent.min(100),
            message: message.into(),
        }
    }
}

/// Shared cancellation and progress for clone workers.
pub trait CloneControl: Send + Sync {
    fn cancelled(&self) -> bool {
        false
    }

    fn report(&self, progress: CloneProgress);
}

/// Control handle that never cancels and ignores progress.
#[derive(Debug, Default)]
pub struct NoopCloneControl;

impl CloneControl for NoopCloneControl {
    fn report(&self, _progress: CloneProgress) {}
}

/// Control handle that records the latest clone progress.
#[derive(Clone, Default)]
pub struct SharedCloneControl {
    cancelled: Arc<AtomicBool>,
    progress: Arc<Mutex<CloneProgress>>,
}

impl Default for CloneProgress {
    fn default() -> Self {
        Self {
            percent: 0,
            message: String::new(),
        }
    }
}

impl SharedCloneControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn progress(&self) -> CloneProgress {
        self.progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl CloneControl for SharedCloneControl {
    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn report(&self, progress: CloneProgress) {
        *self
            .progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = progress;
    }
}

impl CloneVmRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::CloneConfirmationRequired);
        }
        validate_machine_name(&self.name)?;
        if self.pool.trim().is_empty() {
            return Err(Error::InvalidConfig(
                "a storage pool is required for the cloned disks".into(),
            ));
        }
        if self.disks.is_empty() {
            return Err(Error::InvalidConfig(
                "cloning requires at least one destination disk name".into(),
            ));
        }
        let mut seen = Vec::new();
        for disk in &self.disks {
            if disk.source_path.trim().is_empty() {
                return Err(Error::InvalidConfig(
                    "each cloned disk must identify its source volume".into(),
                ));
            }
            validate_volume_name(&disk.target_name)?;
            let key = disk.target_name.trim().to_ascii_lowercase();
            if seen.iter().any(|existing| existing == &key) {
                return Err(Error::InvalidConfig(
                    "cloned disk names must be unique".into(),
                ));
            }
            seen.push(key);
        }
        Ok(())
    }
}

pub fn require_cloneable_state(state: VmPowerState) -> Result<()> {
    if matches!(state, VmPowerState::ShutOff) {
        Ok(())
    } else {
        Err(Error::InvalidState(
            "virtual machines can be cloned only while powered off so disk contents stay consistent"
                .into(),
        ))
    }
}

pub fn suggested_clone_name(source_name: &str) -> String {
    let base = source_name.trim();
    if base.is_empty() {
        "clone".into()
    } else {
        format!("{base}-clone")
    }
}

pub fn suggested_disk_name(
    clone_name: &str,
    source_name: &str,
    index: usize,
    total: usize,
) -> String {
    let extension = source_name
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .filter(|ext| matches!(*ext, "qcow2" | "img" | "raw"))
        .unwrap_or("qcow2");
    if total <= 1 {
        format!("{clone_name}.{extension}")
    } else {
        format!("{clone_name}-disk{}.{extension}", index + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> CloneVmRequest {
        CloneVmRequest {
            source_id: VmId::new("vm-1"),
            name: "guest-clone".into(),
            kind: CloneKind::Full,
            pool: "veyron".into(),
            disks: vec![CloneDiskTarget {
                source_path: "/tmp/guest.qcow2".into(),
                target_name: "guest-clone.qcow2".into(),
            }],
            confirmed: true,
        }
    }

    #[test]
    fn clone_requires_confirmation_and_valid_names() {
        let mut clone = request();
        clone.confirmed = false;
        assert!(matches!(
            clone.validate(),
            Err(Error::CloneConfirmationRequired)
        ));
        clone = request();
        clone.name = "bad name".into();
        assert!(matches!(clone.validate(), Err(Error::InvalidConfig(_))));
        clone = request();
        clone.disks[0].target_name = "bad/name".into();
        assert!(matches!(clone.validate(), Err(Error::InvalidConfig(_))));
        request().validate().unwrap();
    }

    #[test]
    fn clone_requires_a_powered_off_source() {
        assert!(require_cloneable_state(VmPowerState::ShutOff).is_ok());
        assert!(require_cloneable_state(VmPowerState::Running).is_err());
        assert!(require_cloneable_state(VmPowerState::Paused).is_err());
    }

    #[test]
    fn suggested_names_stay_unique_for_multiple_disks() {
        assert_eq!(suggested_clone_name("guest"), "guest-clone");
        assert_eq!(
            suggested_disk_name("guest-clone", "guest.qcow2", 0, 1),
            "guest-clone.qcow2"
        );
        assert_eq!(
            suggested_disk_name("guest-clone", "data.qcow2", 1, 2),
            "guest-clone-disk2.qcow2"
        );
    }
}
