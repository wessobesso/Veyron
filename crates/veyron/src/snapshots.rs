use veyron_core::snapshot::{
    restore_effect_summary, SnapshotInventory, SnapshotKind, SnapshotSummary,
};
use veyron_core::storage::format_bytes;
use veyron_core::vm::state::VmPowerState;

pub fn snapshot_entries(inventory: &SnapshotInventory) -> Vec<(String, String)> {
    inventory
        .snapshots
        .iter()
        .map(|snapshot| (snapshot.tree_label(), snapshot_subtitle(snapshot)))
        .collect()
}

pub fn snapshot_subtitle(snapshot: &SnapshotSummary) -> String {
    let description = if snapshot.description.trim().is_empty() {
        "No description".to_string()
    } else {
        snapshot.description.clone()
    };
    format!(
        "{} · {} · {} · {}",
        snapshot.created_label,
        snapshot.kind.label(),
        snapshot.memory.label(),
        description
    )
}

pub fn snapshot_details(snapshot: &SnapshotSummary) -> Vec<(String, String)> {
    let mut entries = vec![
        ("Name".into(), snapshot.name.clone()),
        (
            "Description".into(),
            if snapshot.description.is_empty() {
                "None".into()
            } else {
                snapshot.description.clone()
            },
        ),
        ("Created".into(), snapshot.created_label.clone()),
        ("State".into(), snapshot.state.label().into()),
        ("Kind".into(), snapshot.kind.label().into()),
        ("Memory".into(), memory_text(snapshot)),
        (
            "Active".into(),
            if snapshot.current {
                "Yes".into()
            } else {
                "No".into()
            },
        ),
        (
            "Parent".into(),
            snapshot.parent.clone().unwrap_or_else(|| "None".into()),
        ),
        ("Children".into(), snapshot.child_count.to_string()),
        ("Disks".into(), snapshot.disk_summary()),
    ];
    if snapshot.memory_bytes > 0 {
        entries.push(("Memory size".into(), format_bytes(snapshot.memory_bytes)));
    }
    entries
}

pub fn inventory_banner(inventory: &SnapshotInventory) -> String {
    let current = inventory.current.clone().unwrap_or_else(|| "none".into());
    if inventory.snapshots.is_empty() {
        if inventory.capabilities.reason.is_empty() {
            format!(
                "No snapshots yet. Active snapshot: {current}. Internal snapshots: {}. External snapshots: {}.",
                yes_no(inventory.capabilities.internal),
                yes_no(inventory.capabilities.external)
            )
        } else {
            inventory.capabilities.reason.clone()
        }
    } else {
        format!(
            "{} snapshot(s). Active snapshot: {current}.",
            inventory.snapshots.len()
        )
    }
}

pub fn restore_confirmation(vm_state: VmPowerState, snapshot: &SnapshotSummary) -> String {
    restore_effect_summary(vm_state, snapshot)
}

pub fn kind_from_index(index: i32) -> SnapshotKind {
    if index == 1 {
        SnapshotKind::External
    } else {
        SnapshotKind::Internal
    }
}

fn memory_text(snapshot: &SnapshotSummary) -> String {
    if !snapshot.memory.included() {
        return "No memory state stored.".into();
    }
    if snapshot.memory_file.is_empty() {
        format!("{} ({})", snapshot.memory.label(), snapshot.state.label())
    } else if snapshot.memory_bytes > 0 {
        format!(
            "{} · {} · {}",
            snapshot.memory.label(),
            snapshot.memory_file,
            format_bytes(snapshot.memory_bytes)
        )
    } else {
        format!("{} · {}", snapshot.memory.label(), snapshot.memory_file)
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "available"
    } else {
        "unavailable"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::ids::VmId;
    use veyron_core::snapshot::{
        SnapshotCapabilities, SnapshotGuestState, SnapshotInventory, SnapshotKind, SnapshotMemory,
    };

    fn summary() -> SnapshotSummary {
        SnapshotSummary {
            name: "before-upgrade".into(),
            description: "clean install".into(),
            created_unix: 1_704_067_200,
            created_label: "2024-01-01 00:00:00 UTC".into(),
            state: SnapshotGuestState::ShutOff,
            kind: SnapshotKind::Internal,
            memory: SnapshotMemory::None,
            parent: None,
            current: true,
            depth: 0,
            child_count: 0,
            disks: Vec::new(),
            memory_file: String::new(),
            memory_bytes: 0,
        }
    }

    #[test]
    fn snapshot_rows_include_tree_and_restore_effects() {
        let snapshot = summary();
        let inventory = SnapshotInventory {
            vm_id: VmId::new("vm-1"),
            vm_state: VmPowerState::ShutOff,
            current: Some("before-upgrade".into()),
            snapshots: vec![snapshot.clone()],
            capabilities: SnapshotCapabilities {
                internal: true,
                external: true,
                memory: false,
                reason: String::new(),
            },
        };
        let rows = snapshot_entries(&inventory);
        assert!(rows[0].0.contains("before-upgrade"));
        assert!(inventory_banner(&inventory).contains("Active snapshot"));
        assert!(snapshot_details(&snapshot)
            .iter()
            .any(|(label, _)| label == "Disks"));
        assert!(restore_confirmation(VmPowerState::Running, &snapshot).contains("disk contents"));
        assert_eq!(kind_from_index(1), SnapshotKind::External);
    }
}
