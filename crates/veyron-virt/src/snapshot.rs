use std::fs;

use veyron_core::error::{Error, Result};
use veyron_core::ids::VmId;
use veyron_core::snapshot::{
    order_snapshot_tree, require_snapshotable_state, CreateSnapshotRequest, DeleteSnapshotRequest,
    RenameSnapshotRequest, RestoreSnapshotRequest, SnapshotCapabilities, SnapshotInventory,
    SnapshotKind, SnapshotMemory, SnapshotSummary,
};
use veyron_core::vm::config::DiskFormat;
use veyron_core::vm::state::VmPowerState;
use virt::connect::Connect;
use virt::domain::Domain;
use virt::domain_snapshot::DomainSnapshot;
use virt::sys;

use crate::error::map_virt_error;
use crate::report::if_absent;
use crate::snapshot_xml::{
    parse_snapshot_xml, render_snapshot_xml, rewrite_snapshot_name, rewrite_snapshot_parent,
    snapshot_parent,
};
use crate::storage::inspect_path;
use crate::xml::ParsedDomain;

pub fn list_snapshots(conn: &Connect, id: &VmId, state: VmPowerState) -> Result<SnapshotInventory> {
    let domain = lookup_domain(conn, id)?;
    inventory_for(conn, id, &domain, state)
}

pub fn create_snapshot(
    conn: &Connect,
    request: &CreateSnapshotRequest,
    state: VmPowerState,
) -> Result<SnapshotInventory> {
    request.validate()?;
    require_snapshotable_state(state)?;
    let domain = lookup_domain(conn, &request.vm_id)?;
    if if_absent(|| Domain::lookup_snapshot_by_name(&domain, request.name.trim(), 0)).is_ok() {
        return Err(Error::AlreadyExists(format!(
            "snapshot {} already exists",
            request.name.trim()
        )));
    }
    let xml = inactive_xml(&domain)?;
    let parsed = ParsedDomain::parse(&xml);
    let capabilities = capabilities_for(conn, &parsed, state);
    refuse_unsupported_create(request, state, &capabilities)?;

    let include_memory =
        request.include_memory && matches!(state, VmPowerState::Running | VmPowerState::Paused);
    let snapshot_mode = request.kind.label();
    let disks = parsed
        .disks
        .iter()
        .filter(|disk| disk.device != "cdrom")
        .map(|disk| {
            let mode = if disk.readonly { "no" } else { snapshot_mode };
            (disk.target.clone(), mode.to_string())
        })
        .collect::<Vec<_>>();
    let snapshot_xml = render_snapshot_xml(
        request.name.trim(),
        request.description.trim(),
        request.kind,
        include_memory,
        &disks,
    );
    let mut flags = sys::VIR_DOMAIN_SNAPSHOT_CREATE_ATOMIC;
    if !include_memory && matches!(state, VmPowerState::Running | VmPowerState::Paused) {
        flags |= sys::VIR_DOMAIN_SNAPSHOT_CREATE_DISK_ONLY;
    }
    create_snapshot_with_fallback(&domain, &snapshot_xml, flags)?;
    inventory_for(conn, &request.vm_id, &domain, current_state(&domain)?)
}

fn create_snapshot_with_fallback(domain: &Domain, snapshot_xml: &str, flags: u32) -> Result<()> {
    match domain.create_snapshot_xml(snapshot_xml, flags) {
        Ok(_) => Ok(()),
        Err(first) => {
            let validated = flags | sys::VIR_DOMAIN_SNAPSHOT_CREATE_VALIDATE;
            if validated != flags {
                if domain.create_snapshot_xml(snapshot_xml, validated).is_ok() {
                    return Ok(());
                }
            }
            let without_atomic = flags & !sys::VIR_DOMAIN_SNAPSHOT_CREATE_ATOMIC;
            if without_atomic != flags
                && domain
                    .create_snapshot_xml(snapshot_xml, without_atomic)
                    .is_ok()
            {
                return Ok(());
            }
            Err(map_virt_error(first, "create virtual machine snapshot"))
        }
    }
}

pub fn restore_snapshot(
    conn: &Connect,
    request: &RestoreSnapshotRequest,
) -> Result<SnapshotInventory> {
    request.validate()?;
    let domain = lookup_domain(conn, &request.vm_id)?;
    let xml = inactive_xml(&domain)?;
    let parsed = ParsedDomain::parse(&xml);
    let state = current_state(&domain)?;
    let capabilities = capabilities_for(conn, &parsed, state);
    if !capabilities.internal && !capabilities.external {
        return Err(Error::InvalidConfig(if capabilities.reason.is_empty() {
            "snapshot consistency cannot be guaranteed for this virtual machine".into()
        } else {
            capabilities.reason
        }));
    }
    let snapshot = Domain::lookup_snapshot_by_name(&domain, request.name.trim(), 0)
        .map_err(|err| map_virt_error(err, "lookup snapshot"))?;
    let summary = summarize_snapshot(conn, &snapshot)?;
    let mut flags = 0;
    if !summary.memory.included() && matches!(state, VmPowerState::Running | VmPowerState::Paused) {
        flags |= sys::VIR_DOMAIN_SNAPSHOT_REVERT_FORCE;
    }
    snapshot
        .revert(flags)
        .map_err(|err| map_virt_error(err, "restore virtual machine snapshot"))?;
    inventory_for(conn, &request.vm_id, &domain, current_state(&domain)?)
}

pub fn rename_snapshot(
    conn: &Connect,
    request: &RenameSnapshotRequest,
) -> Result<SnapshotInventory> {
    request.validate()?;
    let domain = lookup_domain(conn, &request.vm_id)?;
    if if_absent(|| Domain::lookup_snapshot_by_name(&domain, request.new_name.trim(), 0)).is_ok() {
        return Err(Error::AlreadyExists(format!(
            "snapshot {} already exists",
            request.new_name.trim()
        )));
    }
    let snapshot = Domain::lookup_snapshot_by_name(&domain, request.current_name.trim(), 0)
        .map_err(|err| map_virt_error(err, "lookup snapshot"))?;
    let xml = snapshot
        .xml_desc(0)
        .map_err(|err| map_virt_error(err, "read snapshot XML"))?;
    if !parse_snapshot_xml(&xml, false, None).rename_supported() {
        return Err(Error::InvalidConfig(
            "this snapshot cannot be renamed: its disk image data is stored under the current name and could no longer be restored".into(),
        ));
    }
    let current = snapshot.is_current(0).unwrap_or(false);
    let children = snapshot
        .list_all_children(0)
        .map_err(|err| map_virt_error(err, "list snapshot children"))?;
    let renamed = rewrite_snapshot_name(&xml, request.new_name.trim());
    let mut flags = sys::VIR_DOMAIN_SNAPSHOT_CREATE_REDEFINE;
    if current {
        flags |= sys::VIR_DOMAIN_SNAPSHOT_CREATE_CURRENT;
    }
    domain
        .create_snapshot_xml(&renamed, flags)
        .map_err(|err| map_virt_error(err, "rename snapshot metadata"))?;
    for child in &children {
        let child_xml = child
            .xml_desc(0)
            .map_err(|err| map_virt_error(err, "read child snapshot XML"))?;
        let updated = rewrite_snapshot_parent(&child_xml, request.new_name.trim());
        let child_current = child.is_current(0).unwrap_or(false);
        let mut child_flags = sys::VIR_DOMAIN_SNAPSHOT_CREATE_REDEFINE;
        if child_current {
            child_flags |= sys::VIR_DOMAIN_SNAPSHOT_CREATE_CURRENT;
        }
        if let Err(err) = domain.create_snapshot_xml(&updated, child_flags) {
            let _ = Domain::lookup_snapshot_by_name(&domain, request.new_name.trim(), 0)
                .and_then(|created| created.delete(sys::VIR_DOMAIN_SNAPSHOT_DELETE_METADATA_ONLY));
            return Err(map_virt_error(err, "update child snapshot parent"));
        }
    }
    snapshot
        .delete(sys::VIR_DOMAIN_SNAPSHOT_DELETE_METADATA_ONLY)
        .map_err(|err| map_virt_error(err, "remove previous snapshot name"))?;
    inventory_for(conn, &request.vm_id, &domain, current_state(&domain)?)
}

pub fn delete_snapshot(
    conn: &Connect,
    request: &DeleteSnapshotRequest,
) -> Result<SnapshotInventory> {
    request.validate()?;
    let domain = lookup_domain(conn, &request.vm_id)?;
    let snapshot = Domain::lookup_snapshot_by_name(&domain, request.name.trim(), 0)
        .map_err(|err| map_virt_error(err, "lookup snapshot"))?;
    let children = snapshot.num_children(0).unwrap_or(0);
    if children > 0 && !request.delete_children {
        return Err(Error::InvalidConfig(
            "this snapshot has child snapshots; confirm child deletion or delete the children first"
                .into(),
        ));
    }
    if children > 0 {
        delete_descendants(&snapshot)?;
    }
    snapshot
        .delete(0)
        .map_err(|err| map_virt_error(err, "delete virtual machine snapshot"))?;
    inventory_for(conn, &request.vm_id, &domain, current_state(&domain)?)
}

/// Delete every descendant, leaves first. libvirt rejects deleting a tree in
/// one call when it contains external snapshots, but accepts each leaf.
fn delete_descendants(snapshot: &DomainSnapshot) -> Result<()> {
    let children = snapshot
        .list_all_children(0)
        .map_err(|err| map_virt_error(err, "list snapshot children"))?;
    for child in children {
        delete_descendants(&child)?;
        let name = child.name().unwrap_or_default();
        child
            .delete(0)
            .map_err(|err| map_virt_error(err, &format!("delete child snapshot {name}")))?;
    }
    Ok(())
}

pub fn capabilities_for(
    conn: &Connect,
    parsed: &ParsedDomain,
    state: VmPowerState,
) -> SnapshotCapabilities {
    if require_snapshotable_state(state).is_err() {
        return SnapshotCapabilities::unsupported(
            "snapshots are available only while the virtual machine is powered off, running, or paused",
        );
    }
    if !parsed.host_pci_devices.is_empty()
        || matches!(
            parsed.gpu_mode.as_str(),
            "permanent-passthrough" | "dynamic-handoff"
        )
    {
        return SnapshotCapabilities::unsupported(
            "snapshot consistency cannot be guaranteed while host PCI or GPU devices are assigned",
        );
    }
    let writable: Vec<_> = parsed
        .disks
        .iter()
        .filter(|disk| disk.device != "cdrom" && !disk.readonly)
        .collect();
    if writable.is_empty() {
        return SnapshotCapabilities::unsupported(
            "snapshots require at least one writable virtual disk",
        );
    }
    if writable.iter().any(|disk| disk.path.is_empty()) {
        return SnapshotCapabilities::unsupported("snapshots require file-backed virtual disks");
    }
    let formats: Vec<DiskFormat> = writable
        .iter()
        .map(|disk| inspect_path(conn, &disk.path).0)
        .collect();
    let internal = formats
        .iter()
        .all(|format| matches!(format, DiskFormat::Qcow2));
    let external = formats
        .iter()
        .all(|format| matches!(format, DiskFormat::Qcow2 | DiskFormat::Raw));
    let memory = matches!(state, VmPowerState::Running | VmPowerState::Paused);
    let reason = if internal || external {
        String::new()
    } else {
        "internal snapshots require qcow2 disks; external snapshots require qcow2 or raw file disks"
            .into()
    };
    SnapshotCapabilities {
        internal,
        external,
        memory,
        reason,
    }
}

fn refuse_unsupported_create(
    request: &CreateSnapshotRequest,
    state: VmPowerState,
    capabilities: &SnapshotCapabilities,
) -> Result<()> {
    match request.kind {
        SnapshotKind::Internal if !capabilities.internal => {
            return Err(Error::InvalidConfig(if capabilities.reason.is_empty() {
                "internal snapshots are not supported for this virtual machine".into()
            } else {
                capabilities.reason.clone()
            }));
        }
        SnapshotKind::External if !capabilities.external => {
            return Err(Error::InvalidConfig(if capabilities.reason.is_empty() {
                "external snapshots are not supported for this virtual machine".into()
            } else {
                capabilities.reason.clone()
            }));
        }
        _ => {}
    }
    if request.include_memory {
        if !matches!(state, VmPowerState::Running | VmPowerState::Paused) {
            return Err(Error::InvalidState(
                "memory snapshots can be taken only while the virtual machine is running or paused"
                    .into(),
            ));
        }
        if !capabilities.memory {
            return Err(Error::InvalidConfig(
                "this virtual machine cannot capture memory state".into(),
            ));
        }
    }
    Ok(())
}

fn inventory_for(
    conn: &Connect,
    id: &VmId,
    domain: &Domain,
    state: VmPowerState,
) -> Result<SnapshotInventory> {
    let xml = inactive_xml(domain)?;
    let parsed = ParsedDomain::parse(&xml);
    let snapshots = domain
        .list_all_snapshots(0)
        .map_err(|err| map_virt_error(err, "list snapshots"))?;
    let mut summaries = Vec::with_capacity(snapshots.len());
    for snapshot in snapshots {
        summaries.push(summarize_snapshot(conn, &snapshot)?);
    }
    // Asking for the current snapshot is an error if there is none. The list
    // already answers it.
    let current = summaries
        .iter()
        .find(|snapshot: &&SnapshotSummary| snapshot.current)
        .map(|snapshot| snapshot.name.clone());
    Ok(SnapshotInventory {
        vm_id: id.clone(),
        vm_state: state,
        current,
        snapshots: order_snapshot_tree(summaries),
        capabilities: capabilities_for(conn, &parsed, state),
    })
}

fn summarize_snapshot(conn: &Connect, snapshot: &DomainSnapshot) -> Result<SnapshotSummary> {
    let xml = snapshot
        .xml_desc(0)
        .map_err(|err| map_virt_error(err, "read snapshot XML"))?;
    let current = snapshot
        .is_current(0)
        .map_err(|err| map_virt_error(err, "find the current snapshot"))?;
    let parent = snapshot_parent(&xml);
    let mut summary = parse_snapshot_xml(&xml, current, parent);
    for disk in &mut summary.disks {
        if disk.source.is_empty() {
            continue;
        }
        let (_, capacity, allocation) = inspect_path(conn, &disk.source);
        disk.capacity_bytes = capacity;
        disk.allocation_bytes = allocation;
    }
    if !summary.memory_file.is_empty() {
        summary.memory_bytes = fs::metadata(&summary.memory_file)
            .map(|meta| meta.len())
            .unwrap_or(0);
    } else if matches!(summary.memory, SnapshotMemory::Internal) {
        summary.memory_bytes = 0;
    }
    Ok(summary)
}

fn lookup_domain(conn: &Connect, id: &VmId) -> Result<Domain> {
    if_absent(|| conn.lookup_domain_by_uuid_string(id.as_str()))
        .or_else(|_| conn.lookup_domain_by_name(id.as_str()))
        .map_err(|err| map_virt_error(err, &format!("lookup {}", id.as_str())))
}

fn inactive_xml(domain: &Domain) -> Result<String> {
    domain
        .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
        .or_else(|_| domain.xml_desc(0))
        .map_err(|err| map_virt_error(err, "read inactive domain XML"))
}

fn current_state(domain: &Domain) -> Result<VmPowerState> {
    let managed_save = domain.has_managed_save(0).unwrap_or(false);
    if let Ok((state, _)) = domain.state() {
        return Ok(crate::state::map_domain_state(state, managed_save));
    }
    let info = domain
        .info()
        .map_err(|err| map_virt_error(err, "read domain state"))?;
    Ok(crate::state::map_domain_state(info.state, managed_save))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{printed, simulated};

    fn list(conn: &Connect, domain: &Domain) -> Result<SnapshotInventory> {
        let id = VmId::new(domain.uuid_string().unwrap());
        list_snapshots(conn, &id, VmPowerState::Running)
    }

    fn create(domain: &Domain, name: &str) {
        let xml = format!("<domainsnapshot><name>{name}</name></domainsnapshot>");
        domain.create_snapshot_xml(&xml, 0).unwrap();
    }

    #[test]
    fn a_machine_without_a_current_snapshot_prints_nothing() {
        let (conn, domain) = simulated();
        // No snapshot at all.
        let count = printed(|| {
            let inventory = list(&conn, &domain).unwrap();
            assert!(inventory.snapshots.is_empty() && inventory.current.is_none());
        });
        assert_eq!(count, 0);
        // The first one has no parent, the second one is current.
        create(&domain, "first");
        create(&domain, "second");
        let count = printed(|| {
            let inventory = list(&conn, &domain).unwrap();
            assert_eq!(inventory.current.as_deref(), Some("second"));
            let parent = |name: &str| {
                let found = inventory.snapshots.iter().find(|item| item.name == name);
                found.unwrap().parent.clone()
            };
            assert_eq!(parent("first"), None);
            assert_eq!(parent("second").as_deref(), Some("first"));
        });
        assert_eq!(count, 0);
        // Snapshots, but none of them is current.
        let second = Domain::lookup_snapshot_by_name(&domain, "second", 0).unwrap();
        second.delete(0).unwrap();
        let first = Domain::lookup_snapshot_by_name(&domain, "first", 0).unwrap();
        first.delete(0).unwrap();
        assert_eq!(printed(|| drop(list(&conn, &domain).unwrap())), 0);
    }

    #[test]
    fn a_real_snapshot_failure_is_returned_and_printed() {
        let (conn, _) = simulated();
        let gone = VmId::new("11111111-2222-3333-4444-555555555555");
        let count = printed(|| {
            let error = list_snapshots(&conn, &gone, VmPowerState::Running).unwrap_err();
            assert!(matches!(error, Error::NotFound(_)), "{error}");
        });
        assert!(count > 0);

        let (conn, domain) = simulated();
        let id = VmId::new(domain.uuid_string().unwrap());
        let count = printed(|| {
            let request = DeleteSnapshotRequest {
                vm_id: id,
                name: "missing".into(),
                delete_children: false,
                confirmed: true,
            };
            assert!(delete_snapshot(&conn, &request).is_err());
        });
        assert!(count > 0);
    }
}
