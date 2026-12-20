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
use crate::snapshot_xml::{
    parse_snapshot_xml, render_snapshot_xml, rewrite_snapshot_name, rewrite_snapshot_parent,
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
    if Domain::lookup_snapshot_by_name(&domain, request.name.trim(), 0).is_ok() {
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
    if Domain::lookup_snapshot_by_name(&domain, request.new_name.trim(), 0).is_ok() {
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
    let current = domain
        .current_snapshot(0)
        .ok()
        .and_then(|snapshot| snapshot.name().ok());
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
    let current = snapshot.is_current(0).unwrap_or(false);
    let parent = snapshot
        .parent(0)
        .ok()
        .and_then(|parent| parent.name().ok());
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
    conn.lookup_domain_by_uuid_string(id.as_str())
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
