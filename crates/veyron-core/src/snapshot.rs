use crate::error::{Error, Result};
use crate::ids::VmId;
use crate::vm::create::validate_machine_name;
use crate::vm::state::VmPowerState;

const MAX_SNAPSHOT_NAME: usize = 64;
const MAX_SNAPSHOT_DESCRIPTION: usize = 1024;

/// Whether snapshot disk state is stored inside the original images or in overlays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotKind {
    Internal,
    External,
}

impl SnapshotKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::External => "external",
        }
    }
}

/// Memory capture recorded with a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotMemory {
    None,
    Internal,
    External,
}

impl SnapshotMemory {
    pub fn included(self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "disk only",
            Self::Internal => "memory included",
            Self::External => "external memory",
        }
    }
}

/// Guest power state captured by a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotGuestState {
    ShutOff,
    Running,
    Paused,
    DiskOnly,
    Unknown,
}

impl SnapshotGuestState {
    pub fn from_label(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "shutoff" | "shutdown" => Self::ShutOff,
            "running" => Self::Running,
            "paused" => Self::Paused,
            "disk-snapshot" | "disk_snapshot" => Self::DiskOnly,
            _ => Self::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ShutOff => "powered off",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::DiskOnly => "disk snapshot",
            Self::Unknown => "unknown",
        }
    }
}

/// Disk or memory file associated with a snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotDiskInfo {
    pub name: String,
    pub snapshot: String,
    pub source: String,
    pub capacity_bytes: u64,
    pub allocation_bytes: u64,
}

/// One snapshot in a parent/child tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotSummary {
    pub name: String,
    pub description: String,
    pub created_unix: i64,
    pub created_label: String,
    pub state: SnapshotGuestState,
    pub kind: SnapshotKind,
    pub memory: SnapshotMemory,
    pub parent: Option<String>,
    pub current: bool,
    pub depth: u32,
    pub child_count: u32,
    pub disks: Vec<SnapshotDiskInfo>,
    pub memory_file: String,
    pub memory_bytes: u64,
}

impl SnapshotSummary {
    /// Whether changing the snapshot name keeps the snapshot usable.
    ///
    /// libvirt renames only its own metadata. Internal snapshots are found by
    /// the tag inside the disk image, which cannot be renamed, so a renamed
    /// one could no longer be restored. External overlay and memory files may
    /// carry the name as well.
    pub fn rename_supported(&self) -> bool {
        self.kind == SnapshotKind::External
            && !self.memory_file.contains(&self.name)
            && self
                .disks
                .iter()
                .all(|disk| disk.snapshot != "internal" && !disk.source.contains(&self.name))
    }

    pub fn tree_label(&self) -> String {
        let indent = "    ".repeat(self.depth as usize);
        let current = if self.current { " · active" } else { "" };
        format!(
            "{indent}{} · {} · {}{current}",
            self.name,
            self.state.label(),
            self.memory.label()
        )
    }

    pub fn disk_summary(&self) -> String {
        if self.disks.is_empty() {
            return "No disk information recorded.".into();
        }
        self.disks
            .iter()
            .map(|disk| {
                let source = if disk.source.is_empty() {
                    "no source path".to_string()
                } else {
                    disk.source.clone()
                };
                format!(
                    "{} · {} · {} · {}",
                    disk.name,
                    if disk.snapshot.is_empty() {
                        "unspecified"
                    } else {
                        disk.snapshot.as_str()
                    },
                    source,
                    crate::storage::format_bytes(disk.allocation_bytes)
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

/// Snapshot operations the current VM and storage can accept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotCapabilities {
    pub internal: bool,
    pub external: bool,
    pub memory: bool,
    pub reason: String,
}

impl SnapshotCapabilities {
    pub fn unsupported(reason: impl Into<String>) -> Self {
        Self {
            internal: false,
            external: false,
            memory: false,
            reason: reason.into(),
        }
    }
}

/// Snapshot inventory for one virtual machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotInventory {
    pub vm_id: VmId,
    pub vm_state: VmPowerState,
    pub current: Option<String>,
    pub snapshots: Vec<SnapshotSummary>,
    pub capabilities: SnapshotCapabilities,
}

/// Request to create a VM snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateSnapshotRequest {
    pub vm_id: VmId,
    pub name: String,
    pub description: String,
    pub kind: SnapshotKind,
    pub include_memory: bool,
}

/// Request to restore a VM to a snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreSnapshotRequest {
    pub vm_id: VmId,
    pub name: String,
    pub confirmed: bool,
}

/// Request to rename a snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameSnapshotRequest {
    pub vm_id: VmId,
    pub current_name: String,
    pub new_name: String,
}

/// Request to delete a snapshot after confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteSnapshotRequest {
    pub vm_id: VmId,
    pub name: String,
    pub delete_children: bool,
    pub confirmed: bool,
}

impl CreateSnapshotRequest {
    pub fn validate(&self) -> Result<()> {
        validate_snapshot_name(&self.name)?;
        validate_snapshot_description(&self.description)?;
        Ok(())
    }
}

impl RestoreSnapshotRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::SnapshotRestoreConfirmationRequired);
        }
        validate_snapshot_name(&self.name)
    }
}

impl RenameSnapshotRequest {
    pub fn validate(&self) -> Result<()> {
        validate_snapshot_name(&self.current_name)?;
        validate_snapshot_name(&self.new_name)?;
        if self.current_name.trim() == self.new_name.trim() {
            return Err(Error::InvalidConfig(
                "the new snapshot name must be different".into(),
            ));
        }
        Ok(())
    }
}

impl DeleteSnapshotRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::SnapshotDeleteConfirmationRequired);
        }
        validate_snapshot_name(&self.name)
    }
}

pub fn validate_snapshot_name(name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::InvalidConfig(
            "snapshot name must not be empty".into(),
        ));
    }
    if name.len() > MAX_SNAPSHOT_NAME {
        return Err(Error::InvalidConfig(format!(
            "snapshot name must be {MAX_SNAPSHOT_NAME} characters or fewer"
        )));
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Err(Error::InvalidConfig(
            "snapshot name may contain only letters, digits, '.', '-' and '_'".into(),
        ));
    }
    let _ = validate_machine_name;
    Ok(())
}

pub fn validate_snapshot_description(description: &str) -> Result<()> {
    if description.len() > MAX_SNAPSHOT_DESCRIPTION {
        return Err(Error::InvalidConfig(format!(
            "snapshot description must be {MAX_SNAPSHOT_DESCRIPTION} characters or fewer"
        )));
    }
    Ok(())
}

pub fn require_snapshotable_state(state: VmPowerState) -> Result<()> {
    match state {
        VmPowerState::ShutOff | VmPowerState::Running | VmPowerState::Paused => Ok(()),
        VmPowerState::Saved => Err(Error::InvalidState(
            "snapshots cannot be taken while a saved runtime state is present".into(),
        )),
        other => Err(Error::InvalidState(format!(
            "snapshots are not available while the virtual machine is {other:?}"
        ))),
    }
}

pub fn restore_effect_summary(vm_state: VmPowerState, snapshot: &SnapshotSummary) -> String {
    let mut parts: Vec<String> = vec![
        "Restoring a snapshot replaces the virtual machine disk contents with the selected snapshot.".into(),
    ];
    if snapshot.memory.included() {
        parts.push(
            "This snapshot includes memory state, so restoration also returns the guest to the captured running or paused state.".into(),
        );
    } else {
        parts.push(
            "This snapshot has no memory state. Restoration powers the virtual machine off and loads the snapshot disk contents.".into(),
        );
    }
    if matches!(vm_state, VmPowerState::Running | VmPowerState::Paused) {
        parts.push(
            "The virtual machine is currently active. Restoration discards the current unsaved guest state.".into(),
        );
    }
    parts.join(" ")
}

pub fn format_unix_time(unix: i64) -> String {
    if unix <= 0 {
        return "unknown".into();
    }
    let seconds = unix;
    let days = seconds.div_euclid(86_400);
    let tod = seconds.rem_euclid(86_400);
    let hour = tod / 3600;
    let minute = (tod % 3600) / 60;
    let second = tod % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y as i32, m as u32, d as u32)
}

pub fn order_snapshot_tree(mut snapshots: Vec<SnapshotSummary>) -> Vec<SnapshotSummary> {
    let names: Vec<String> = snapshots
        .iter()
        .map(|snapshot| snapshot.name.clone())
        .collect();
    let parents: Vec<Option<String>> = snapshots
        .iter()
        .map(|snapshot| snapshot.parent.clone())
        .collect();
    for (index, snapshot) in snapshots.iter_mut().enumerate() {
        snapshot.child_count = parents
            .iter()
            .filter(|parent| parent.as_deref() == Some(names[index].as_str()))
            .count() as u32;
    }
    let mut ordered = Vec::with_capacity(snapshots.len());
    let roots: Vec<String> = snapshots
        .iter()
        .filter(|snapshot| {
            snapshot
                .parent
                .as_ref()
                .map(|parent| !snapshots.iter().any(|other| other.name == *parent))
                .unwrap_or(true)
        })
        .map(|snapshot| snapshot.name.clone())
        .collect();
    for root in roots {
        walk_snapshot(&snapshots, &root, 0, &mut ordered);
    }
    for snapshot in snapshots {
        if !ordered.iter().any(|item| item.name == snapshot.name) {
            let mut leftover = snapshot;
            leftover.depth = 0;
            ordered.push(leftover);
        }
    }
    ordered
}

fn walk_snapshot(
    snapshots: &[SnapshotSummary],
    name: &str,
    depth: u32,
    ordered: &mut Vec<SnapshotSummary>,
) {
    let Some(current) = snapshots.iter().find(|snapshot| snapshot.name == name) else {
        return;
    };
    let mut node = current.clone();
    node.depth = depth;
    ordered.push(node);
    let mut children: Vec<String> = snapshots
        .iter()
        .filter(|snapshot| snapshot.parent.as_deref() == Some(name))
        .map(|snapshot| snapshot.name.clone())
        .collect();
    children.sort();
    for child in children {
        walk_snapshot(snapshots, &child, depth + 1, ordered);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_request() -> CreateSnapshotRequest {
        CreateSnapshotRequest {
            vm_id: VmId::new("vm-1"),
            name: "before-upgrade".into(),
            description: "clean install".into(),
            kind: SnapshotKind::Internal,
            include_memory: false,
        }
    }

    #[test]
    fn snapshot_names_and_descriptions_are_validated() {
        create_request().validate().unwrap();
        let mut request = create_request();
        request.name = "bad name".into();
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
        request = create_request();
        request.description = "x".repeat(2000);
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
    }

    #[test]
    fn restore_and_delete_require_confirmation() {
        let restore = RestoreSnapshotRequest {
            vm_id: VmId::new("vm-1"),
            name: "before-upgrade".into(),
            confirmed: false,
        };
        assert!(matches!(
            restore.validate(),
            Err(Error::SnapshotRestoreConfirmationRequired)
        ));
        let delete = DeleteSnapshotRequest {
            vm_id: VmId::new("vm-1"),
            name: "before-upgrade".into(),
            delete_children: false,
            confirmed: false,
        };
        assert!(matches!(
            delete.validate(),
            Err(Error::SnapshotDeleteConfirmationRequired)
        ));
    }

    #[test]
    fn rename_requires_a_different_valid_name() {
        let request = RenameSnapshotRequest {
            vm_id: VmId::new("vm-1"),
            current_name: "old".into(),
            new_name: "old".into(),
        };
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
        RenameSnapshotRequest {
            vm_id: VmId::new("vm-1"),
            current_name: "old".into(),
            new_name: "new".into(),
        }
        .validate()
        .unwrap();
    }

    #[test]
    fn snapshot_tree_orders_parents_before_children() {
        let parent = SnapshotSummary {
            name: "root".into(),
            description: String::new(),
            created_unix: 1,
            created_label: format_unix_time(1),
            state: SnapshotGuestState::ShutOff,
            kind: SnapshotKind::Internal,
            memory: SnapshotMemory::None,
            parent: None,
            current: false,
            depth: 0,
            child_count: 0,
            disks: Vec::new(),
            memory_file: String::new(),
            memory_bytes: 0,
        };
        let mut child = parent.clone();
        child.name = "child".into();
        child.parent = Some("root".into());
        let ordered = order_snapshot_tree(vec![child, parent]);
        assert_eq!(ordered[0].name, "root");
        assert_eq!(ordered[0].child_count, 1);
        assert_eq!(ordered[1].name, "child");
        assert_eq!(ordered[1].depth, 1);
    }

    #[test]
    fn restore_summary_explains_disk_and_memory_effects() {
        let snapshot = SnapshotSummary {
            name: "live".into(),
            description: String::new(),
            created_unix: 0,
            created_label: "unknown".into(),
            state: SnapshotGuestState::Running,
            kind: SnapshotKind::Internal,
            memory: SnapshotMemory::Internal,
            parent: None,
            current: true,
            depth: 0,
            child_count: 0,
            disks: Vec::new(),
            memory_file: String::new(),
            memory_bytes: 0,
        };
        let text = restore_effect_summary(VmPowerState::Running, &snapshot);
        assert!(text.contains("disk contents"));
        assert!(text.contains("memory state"));
        assert!(text.contains("currently active"));
    }

    #[test]
    fn unix_timestamps_format_as_utc() {
        assert_eq!(format_unix_time(0), "unknown");
        assert_eq!(format_unix_time(1_704_067_200), "2024-01-01 00:00:00 UTC");
    }

    #[test]
    fn saved_state_cannot_be_snapshotted() {
        assert!(require_snapshotable_state(VmPowerState::ShutOff).is_ok());
        assert!(require_snapshotable_state(VmPowerState::Saved).is_err());
    }
}
