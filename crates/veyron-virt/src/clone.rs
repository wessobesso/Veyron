use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use veyron_core::clone::{
    require_cloneable_state, CloneControl, CloneKind, CloneProgress, CloneVmOutcome, CloneVmRequest,
};
use veyron_core::error::{Error, Result};
use veyron_core::ids::VmId;
use veyron_core::storage::validate_volume_name;
use veyron_core::vm::config::DiskFormat;
use veyron_core::vm::create::fresh_vm_id;
use veyron_core::vm::state::{VmPowerState, VmSummary};
use virt::connect::Connect;
use virt::domain::Domain;
use virt::storage_vol::StorageVol;
use virt::sys;

use crate::domain_xml::escape;
use crate::error::map_virt_error;
use crate::firmware::existing_nvram_path;
use crate::portability::run_cancellable;
use crate::report::if_absent;
use crate::state::map_domain_state;
use crate::storage::{
    activate_storage_pool, inspect_path, pool_directory, refresh_storage_pool,
    resolve_pool_by_name, volume_file_name_for,
};
use crate::xml::ParsedDomain;

struct CreatedResource {
    pool: String,
    name: String,
    path: String,
}

struct CloneRollback {
    volumes: Vec<CreatedResource>,
    nvram: Option<String>,
    defined: Option<String>,
}

impl CloneRollback {
    fn new() -> Self {
        Self {
            volumes: Vec::new(),
            nvram: None,
            defined: None,
        }
    }

    fn rollback(&mut self, conn: &Connect) {
        if let Some(name) = self.defined.take() {
            if let Ok(domain) = if_absent(|| conn.lookup_domain_by_name(&name)) {
                if domain.is_active().unwrap_or(false) {
                    let _ = domain.destroy();
                }
                let _ = domain.undefine_flags(sys::VIR_DOMAIN_UNDEFINE_NVRAM);
                let _ = domain.undefine();
            }
        }
        if let Some(path) = self.nvram.take() {
            let _ = fs::remove_file(path);
        }
        for volume in self.volumes.drain(..) {
            if let Ok(pool) = if_absent(|| conn.lookup_storage_pool_by_name(&volume.pool)) {
                if let Ok(found) = if_absent(|| pool.lookup_storage_vol_by_name(&volume.name)) {
                    let _ = found.delete(0);
                    continue;
                }
            }
            let _ = fs::remove_file(&volume.path);
        }
    }
}

pub fn clone_vm(
    conn: &Connect,
    request: &CloneVmRequest,
    control: &dyn CloneControl,
) -> Result<CloneVmOutcome> {
    request.validate()?;
    control.report(CloneProgress::new(4, "Checking the source virtual machine"));
    if control.cancelled() {
        return Err(Error::Interrupted(
            "clone was cancelled before any disks were copied".into(),
        ));
    }
    let source = lookup_domain(conn, &request.source_id)?;
    let state = domain_state(&source)?;
    require_cloneable_state(state)?;
    if source.has_managed_save(0).unwrap_or(false) {
        return Err(Error::InvalidState(
            "saved virtual machines cannot be cloned until the saved state is discarded".into(),
        ));
    }
    let source_name = source
        .name()
        .map_err(|err| map_virt_error(err, "read source domain name"))?;
    let source_uuid = source
        .uuid_string()
        .map_err(|err| map_virt_error(err, "read source domain UUID"))?;
    // Includes the console password, which the clone keeps. Never log it.
    let source_xml = secure_xml(&source)?;
    let parsed = ParsedDomain::parse(&source_xml);

    if if_absent(|| conn.lookup_domain_by_name(request.name.trim())).is_ok() {
        return Err(Error::AlreadyExists(format!(
            "virtual machine {} already exists",
            request.name.trim()
        )));
    }

    let writable: Vec<_> = parsed
        .disks
        .iter()
        .filter(|disk| disk.device != "cdrom" && !disk.readonly)
        .cloned()
        .collect();
    if writable.is_empty() {
        return Err(Error::InvalidConfig(
            "cloning requires at least one writable virtual disk".into(),
        ));
    }
    if request.disks.len() != writable.len() {
        return Err(Error::InvalidConfig(
            "each source disk needs a destination volume name".into(),
        ));
    }

    let uri = conn
        .uri()
        .map_err(|err| map_virt_error(err, "read connection URI"))?;
    let pool = resolve_pool_by_name(conn, &uri, request.pool.trim())?;
    activate_storage_pool(&pool)?;
    refresh_storage_pool(&pool)?;
    let pool_name = pool
        .name()
        .unwrap_or_else(|_| request.pool.trim().to_string());

    if matches!(request.kind, CloneKind::Linked) {
        refuse_unsupported_linked(conn, &writable)?;
    }

    let source_fingerprints = disk_fingerprints(&writable);
    control.report(CloneProgress::new(
        12,
        format!(
            "Preparing {} clone in pool {pool_name}",
            request.kind.label()
        ),
    ));

    let mut rollback = CloneRollback::new();
    let result = (|| {
        let mut path_map = HashMap::new();
        let mut disk_paths = Vec::new();
        let total = writable.len().max(1);
        for (index, (disk, target)) in writable.iter().zip(request.disks.iter()).enumerate() {
            check_cancelled(control)?;
            let percent = 18 + ((index as u8).saturating_mul(50) / total as u8);
            control.report(CloneProgress::new(
                percent,
                format!(
                    "Copying disk {} of {} ({})",
                    index + 1,
                    total,
                    target.target_name.trim()
                ),
            ));
            if disk.path != target.source_path && !target.source_path.is_empty() {
                let matched = writable.iter().any(|item| item.path == target.source_path);
                if !matched {
                    return Err(Error::InvalidConfig(format!(
                        "clone disk source {} is not attached to the source virtual machine",
                        target.source_path
                    )));
                }
            }
            let source_path = if target.source_path.trim().is_empty() {
                disk.path.clone()
            } else {
                target.source_path.clone()
            };
            let format = match request.kind {
                CloneKind::Linked => DiskFormat::Qcow2,
                // The clone keeps the driver type of the definition.
                CloneKind::Full => writable
                    .iter()
                    .find(|item| item.path == source_path)
                    .map_or(disk.format, |item| item.format),
            };
            let volume_name = volume_file_name_for(&target.target_name, format);
            validate_volume_name(&volume_name)?;
            if if_absent(|| pool.lookup_storage_vol_by_name(&volume_name)).is_ok() {
                return Err(Error::AlreadyExists(format!(
                    "storage volume {volume_name} already exists"
                )));
            }
            if let Ok(dir) = pool_directory(&pool) {
                let candidate = Path::new(&dir).join(&volume_name);
                if candidate.exists() {
                    return Err(Error::AlreadyExists(format!(
                        "storage volume {} already exists",
                        candidate.display()
                    )));
                }
            }
            let created = match request.kind {
                CloneKind::Full => {
                    copy_volume_full(conn, &pool, &volume_name, &source_path, format, control)?
                }
                CloneKind::Linked => create_linked_volume(conn, &pool, &volume_name, &source_path)?,
            };
            rollback.volumes.push(CreatedResource {
                pool: pool_name.clone(),
                name: volume_name,
                path: created.clone(),
            });
            path_map.insert(source_path, created.clone());
            disk_paths.push(created);
        }

        check_cancelled(control)?;
        control.report(CloneProgress::new(
            74,
            "Generating a new UUID, MAC addresses, and firmware files",
        ));
        let new_uuid = unique_uuid(conn)?;
        let macs = allocate_macs(conn, parsed.networks.len().max(count_macs(&source_xml)))?;
        let nvram = clone_nvram(
            &source_xml,
            disk_paths.first().map(String::as_str),
            &mut rollback,
        )?;
        let xml = rewrite_clone_xml(
            &source_xml,
            request.name.trim(),
            &new_uuid,
            &path_map,
            nvram.as_deref(),
            &macs,
        )?;
        check_cancelled(control)?;
        if xml.contains(&source_uuid) {
            return Err(Error::Hypervisor(
                "cloned domain XML still contains the source UUID".into(),
            ));
        }
        control.report(CloneProgress::new(
            88,
            "Defining the cloned virtual machine",
        ));
        let defined = conn
            .define_domain_xml_flags(&xml, sys::VIR_DOMAIN_DEFINE_VALIDATE)
            .or_else(|_| conn.define_domain_xml(&xml))
            .map_err(|err| map_virt_error(err, "define cloned virtual machine"))?;
        rollback.defined = Some(request.name.trim().to_string());
        if defined.is_active().unwrap_or(false) {
            return Err(Error::Hypervisor(
                "cloned virtual machine was defined in an active state".into(),
            ));
        }

        let after_source = secure_xml(&source)?;
        if after_source != source_xml {
            return Err(Error::Hypervisor(
                "cloning changed the source virtual machine definition".into(),
            ));
        }
        if disk_fingerprints(&writable) != source_fingerprints {
            return Err(Error::Hypervisor(
                "cloning changed a source disk volume".into(),
            ));
        }
        control.report(CloneProgress::new(100, "Clone complete"));
        let summary = summary_from_domain(&defined)?;
        rollback.defined = None;
        rollback.nvram = None;
        rollback.volumes.clear();
        let _ = source_name;
        Ok(CloneVmOutcome {
            summary,
            disk_paths,
            kind: request.kind,
        })
    })();

    match result {
        Ok(outcome) => Ok(outcome),
        Err(error) => {
            rollback.rollback(conn);
            Err(error)
        }
    }
}

fn refuse_unsupported_linked(conn: &Connect, disks: &[crate::xml::DiskSummary]) -> Result<()> {
    for disk in disks {
        let (format, _, _) = inspect_path(conn, &disk.path);
        if !matches!(format, DiskFormat::Qcow2) {
            return Err(Error::InvalidConfig(
                "linked clones require qcow2 source disks".into(),
            ));
        }
        if disk.path.is_empty() {
            return Err(Error::InvalidConfig(
                "linked clones require file-backed qcow2 disks".into(),
            ));
        }
    }
    Ok(())
}

fn check_cancelled(control: &dyn CloneControl) -> Result<()> {
    if control.cancelled() {
        return Err(cancelled_error());
    }
    Ok(())
}

fn cancelled_error() -> Error {
    Error::Interrupted("the clone was cancelled; the disks it had created were removed".into())
}

/// Claim the destination, when this process can do the copy itself.
///
/// That is normal for `qemu:///session`. Files of `qemu:///system` usually
/// belong to other users, so libvirt has to copy those.
fn can_copy_directly(source: &str, destination: &Path) -> bool {
    fs::File::open(source).is_ok()
        && fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)
            .is_ok()
}

fn copy_volume_full(
    conn: &Connect,
    pool: &virt::storage_pool::StoragePool,
    name: &str,
    source_path: &str,
    format: DiskFormat,
    control: &dyn CloneControl,
) -> Result<String> {
    let (capacity, _) = volume_capacity(conn, source_path);
    let format_name = match format {
        DiskFormat::Raw => "raw",
        _ => "qcow2",
    };
    if let Ok(directory) = pool_directory(pool) {
        let path = Path::new(&directory).join(name);
        if can_copy_directly(source_path, &path) {
            let path = path.display().to_string();
            // Never guess the source format: a guest controls what a raw disk contains.
            let copied = run_cancellable(
                Command::new("qemu-img").args([
                    "convert",
                    "-f",
                    format_name,
                    "-O",
                    format_name,
                    source_path,
                    &path,
                ]),
                &|| control.cancelled(),
            );
            if let Err(error) = copied {
                let _ = fs::remove_file(&path);
                return Err(match error {
                    Error::Interrupted(_) => cancelled_error(),
                    other => {
                        Error::Hypervisor(format!("could not copy disk {source_path}: {other}"))
                    }
                });
            }
            let _ = refresh_storage_pool(pool);
            return Ok(path);
        }
    }
    // libvirt cannot abort a copy, so a cancelled clone stops after this disk.
    let xml = format!(
        "<volume>\n  <name>{}</name>\n  <capacity unit='bytes'>{capacity}</capacity>\n  <target>\n    <format type='{format_name}'/>\n  </target>\n</volume>\n",
        escape(name)
    );
    if let Ok(source) = if_absent(|| conn.lookup_storage_vol_by_path(source_path)) {
        match StorageVol::create_xml_from(pool, &xml, &source, 0) {
            Ok(volume) => {
                return volume
                    .path()
                    .map_err(|err| map_virt_error(err, "read cloned volume path"));
            }
            Err(_) => {}
        }
    }
    let volume = StorageVol::create_xml(pool, &xml, 0)
        .map_err(|err| map_virt_error(err, "create cloned storage volume"))?;
    let path = volume
        .path()
        .map_err(|err| map_virt_error(err, "read cloned volume path"))?;
    let copied = run_cancellable(
        Command::new("qemu-img").args([
            "convert",
            "-f",
            format_name,
            "-O",
            format_name,
            source_path,
            &path,
        ]),
        &|| control.cancelled(),
    );
    if let Err(error) = copied {
        let _ = volume.delete(0);
        return Err(match error {
            Error::Interrupted(_) => cancelled_error(),
            other => Error::Hypervisor(format!(
                "full clone could not copy disk {source_path}: {other}"
            )),
        });
    }
    Ok(path)
}

fn create_linked_volume(
    conn: &Connect,
    pool: &virt::storage_pool::StoragePool,
    name: &str,
    source_path: &str,
) -> Result<String> {
    let (capacity, _) = volume_capacity(conn, source_path);
    let xml = format!(
        "<volume>\n  <name>{}</name>\n  <capacity unit='bytes'>{capacity}</capacity>\n  <target>\n    <format type='qcow2'/>\n  </target>\n  <backingStore>\n    <path>{}</path>\n    <format type='qcow2'/>\n  </backingStore>\n</volume>\n",
        escape(name),
        escape(source_path)
    );
    match StorageVol::create_xml(pool, &xml, 0) {
        Ok(volume) => volume
            .path()
            .map_err(|err| map_virt_error(err, "read linked volume path")),
        Err(err) => {
            let mapped = map_virt_error(err, "create linked clone volume");
            let dir = pool_directory(pool)?;
            let path = Path::new(&dir).join(name);
            if path.exists() {
                return Err(Error::AlreadyExists(format!(
                    "storage volume {} already exists",
                    path.display()
                )));
            }
            let status = Command::new("qemu-img")
                .args([
                    "create",
                    "-f",
                    "qcow2",
                    "-F",
                    "qcow2",
                    "-b",
                    source_path,
                    path.to_str().unwrap_or(name),
                ])
                .stdin(std::process::Stdio::null())
                .status()
                .map_err(|qemu| {
                    Error::Hypervisor(format!(
                        "{mapped}; linked clone overlay could not be created: {qemu}"
                    ))
                })?;
            if !status.success() {
                return Err(Error::InvalidConfig(
                    "the selected storage backend does not support linked clones".into(),
                ));
            }
            let _ = refresh_storage_pool(pool);
            Ok(path.display().to_string())
        }
    }
}

fn clone_nvram(
    source_xml: &str,
    first_disk: Option<&str>,
    rollback: &mut CloneRollback,
) -> Result<Option<String>> {
    let Some(source_nvram) = existing_nvram_path(source_xml) else {
        return Ok(None);
    };
    let Some(disk_path) = first_disk else {
        return Ok(None);
    };
    let destination = nvram_path_for(disk_path);
    if Path::new(&destination).exists() {
        return Err(Error::AlreadyExists(format!(
            "firmware variable file {destination} already exists"
        )));
    }
    if Path::new(&source_nvram).is_file() {
        if let Some(parent) = Path::new(&destination).parent() {
            fs::create_dir_all(parent).map_err(|err| {
                Error::Hypervisor(format!("could not prepare firmware directory: {err}"))
            })?;
        }
        fs::copy(&source_nvram, &destination).map_err(|err| {
            Error::Hypervisor(format!("could not copy firmware variable file: {err}"))
        })?;
        rollback.nvram = Some(destination.clone());
    }
    Ok(Some(destination))
}

fn rewrite_clone_xml(
    xml: &str,
    name: &str,
    uuid: &str,
    disks: &HashMap<String, String>,
    nvram: Option<&str>,
    macs: &[String],
) -> Result<String> {
    let mut updated = replace_first_child(xml, "name", name);
    updated = replace_first_child(&updated, "uuid", uuid);
    for (source, target) in disks {
        updated = replace_disk_source(&updated, source, target)?;
    }
    if let Some(nvram) = nvram {
        if let Some(current) = existing_nvram_path(&updated) {
            updated = updated.replacen(&current, nvram, 1);
        }
    }
    updated = replace_macs(&updated, macs);
    // Two machines cannot own the same GPU. It stays with the original.
    updated = crate::gpu_xml::without_host_pci(&updated);
    if !updated.contains(&format!("<name>{}</name>", escape(name)))
        && !updated.contains(&format!("<name>{}</name>", name))
    {
        return Err(Error::Hypervisor(
            "cloned domain XML is missing the new virtual machine name".into(),
        ));
    }
    Ok(updated)
}

fn replace_disk_source(xml: &str, source: &str, target: &str) -> Result<String> {
    if source.is_empty() {
        return Ok(xml.to_string());
    }
    let single = format!("file='{source}'");
    let double = format!("file=\"{source}\"");
    if xml.contains(&single) {
        return Ok(xml.replace(&single, &format!("file='{}'", escape(target))));
    }
    if xml.contains(&double) {
        return Ok(xml.replace(&double, &format!("file=\"{}\"", escape(target))));
    }
    Err(Error::Hypervisor(format!(
        "cloned domain XML is missing source disk {source}"
    )))
}

fn replace_macs(xml: &str, macs: &[String]) -> String {
    let mut updated = xml.to_string();
    let mut index = 0;
    while let Some(start) = updated.find("<mac ") {
        if index >= macs.len() {
            break;
        }
        let rest = &updated[start..];
        let Some(end) = rest.find('>') else {
            break;
        };
        let block = &rest[..=end];
        let replacement = format!("<mac address='{}'/>", macs[index]);
        updated = updated.replacen(block, &replacement, 1);
        index += 1;
    }
    updated
}

fn replace_first_child(xml: &str, tag: &str, value: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    if let Some(start) = xml.find(&open) {
        if let Some(end) = xml[start..].find(&close) {
            let end = start + end + close.len();
            let replacement = format!("<{tag}>{}</{tag}>", escape(value));
            let mut updated = String::new();
            updated.push_str(&xml[..start]);
            updated.push_str(&replacement);
            updated.push_str(&xml[end..]);
            return updated;
        }
    }
    xml.to_string()
}

fn allocate_macs(conn: &Connect, count: usize) -> Result<Vec<String>> {
    let mut used = existing_macs(conn)?;
    let mut macs = Vec::new();
    for _ in 0..count.max(1) {
        let mac = fresh_mac(&used)?;
        used.insert(mac.clone());
        macs.push(mac);
    }
    Ok(macs)
}

fn existing_macs(conn: &Connect) -> Result<HashSet<String>> {
    let flags = sys::VIR_CONNECT_LIST_DOMAINS_ACTIVE | sys::VIR_CONNECT_LIST_DOMAINS_INACTIVE;
    let domains = conn
        .list_all_domains(flags)
        .map_err(|err| map_virt_error(err, "list domains for MAC allocation"))?;
    let mut used = HashSet::new();
    for domain in domains {
        let xml = inactive_xml(&domain).unwrap_or_default();
        for mac in extract_macs(&xml) {
            used.insert(mac);
        }
    }
    Ok(used)
}

fn extract_macs(xml: &str) -> Vec<String> {
    let mut macs = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<mac ") {
        let block = &rest[start..];
        if let Some(end) = block.find('>') {
            let open = &block[..end];
            if let Some(mac) = attr_value(open, "address") {
                macs.push(mac.to_ascii_lowercase());
            }
            rest = &block[end + 1..];
        } else {
            break;
        }
    }
    macs
}

fn count_macs(xml: &str) -> usize {
    extract_macs(xml).len()
}

fn fresh_mac(used: &HashSet<String>) -> Result<String> {
    for _ in 0..64 {
        let id = fresh_vm_id();
        let hex: String = id
            .as_str()
            .chars()
            .filter(|ch| ch.is_ascii_hexdigit())
            .collect();
        if hex.len() < 6 {
            continue;
        }
        let mac =
            format!("52:54:00:{}:{}:{}", &hex[0..2], &hex[2..4], &hex[4..6]).to_ascii_lowercase();
        if !used.contains(&mac) {
            return Ok(mac);
        }
    }
    Err(Error::Hypervisor(
        "could not allocate a unique MAC address for the clone".into(),
    ))
}

fn unique_uuid(conn: &Connect) -> Result<String> {
    for _ in 0..16 {
        let id = fresh_vm_id();
        if if_absent(|| conn.lookup_domain_by_uuid_string(id.as_str())).is_err() {
            return Ok(id.as_str().to_string());
        }
    }
    Err(Error::Hypervisor(
        "could not allocate a unique UUID for the clone".into(),
    ))
}

fn volume_capacity(conn: &Connect, path: &str) -> (u64, u64) {
    let (_, capacity, allocation) = inspect_path(conn, path);
    (capacity.max(1024 * 1024), allocation)
}

fn nvram_path_for(disk_path: &str) -> String {
    let path = Path::new(disk_path);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("guest");
    path.with_file_name(format!("{stem}_VARS.fd"))
        .display()
        .to_string()
}

fn lookup_domain(conn: &Connect, id: &VmId) -> Result<Domain> {
    if_absent(|| conn.lookup_domain_by_uuid_string(id.as_str()))
        .or_else(|_| conn.lookup_domain_by_name(id.as_str()))
        .map_err(|err| map_virt_error(err, &format!("lookup {}", id.as_str())))
}

fn secure_xml(domain: &Domain) -> Result<String> {
    domain
        .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE | sys::VIR_DOMAIN_XML_SECURE)
        .map_err(|err| map_virt_error(err, "read inactive domain XML"))
}

fn inactive_xml(domain: &Domain) -> Result<String> {
    domain
        .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
        .or_else(|_| domain.xml_desc(0))
        .map_err(|err| map_virt_error(err, "read inactive domain XML"))
}

fn domain_state(domain: &Domain) -> Result<VmPowerState> {
    let managed_save = domain.has_managed_save(0).unwrap_or(false);
    if let Ok((state, _)) = domain.state() {
        return Ok(map_domain_state(state, managed_save));
    }
    let info = domain
        .info()
        .map_err(|err| map_virt_error(err, "read domain state"))?;
    Ok(map_domain_state(info.state, managed_save))
}

fn summary_from_domain(domain: &Domain) -> Result<VmSummary> {
    let name = domain
        .name()
        .map_err(|err| map_virt_error(err, "read domain name"))?;
    let uuid = domain
        .uuid_string()
        .map_err(|err| map_virt_error(err, "read domain UUID"))?;
    Ok(VmSummary {
        id: VmId::new(uuid),
        name,
        state: domain_state(domain)?,
        reason: Default::default(),
    })
}

fn disk_fingerprints(disks: &[crate::xml::DiskSummary]) -> Vec<(String, u64, u64)> {
    disks
        .iter()
        .map(|disk| {
            let meta = fs::metadata(&disk.path).ok();
            let len = meta.as_ref().map(|item| item.len()).unwrap_or(0);
            let modified = meta
                .and_then(|item| item.modified().ok())
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            (disk.path.clone(), len, modified)
        })
        .collect()
}

fn attr_value(open: &str, attr: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let key = format!("{attr}={quote}");
        if let Some(start) = open.find(&key) {
            let rest = &open[start + key.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_xml_rewrites_identity_disks_and_macs() {
        let xml = r#"
<domain type='kvm'>
  <name>source</name>
  <uuid>11111111-1111-1111-1111-111111111111</uuid>
  <metadata>
    <veyron:assignment>
      <gpu mode='permanent-passthrough' adapter='virtio' binding='deferred'>
        <device>0000:02:00.0</device>
      </gpu>
    </veyron:assignment>
  </metadata>
  <os>
    <nvram>/tmp/source_VARS.fd</nvram>
  </os>
  <devices>
    <disk type='file' device='disk'>
      <source file='/tmp/source.qcow2'/>
      <target dev='vda' bus='virtio'/>
    </disk>
    <interface type='user'>
      <mac address='52:54:00:11:22:33'/>
    </interface>
    <tpm model='tpm-crb'>
      <backend type='emulator' version='2.0'/>
    </tpm>
  </devices>
</domain>
"#;
        let mut disks = HashMap::new();
        disks.insert("/tmp/source.qcow2".into(), "/tmp/clone.qcow2".into());
        let updated = rewrite_clone_xml(
            xml,
            "clone",
            "22222222-2222-2222-2222-222222222222",
            &disks,
            Some("/tmp/clone_VARS.fd"),
            &["52:54:00:aa:bb:cc".into()],
        )
        .unwrap();
        assert!(updated.contains("<name>clone</name>"));
        assert!(updated.contains("22222222-2222-2222-2222-222222222222"));
        assert!(updated.contains("/tmp/clone.qcow2"));
        assert!(updated.contains("/tmp/clone_VARS.fd"));
        assert!(updated.contains("52:54:00:aa:bb:cc"));
        assert!(updated.contains("<gpu mode='emulated'"));
        assert!(!updated.contains("0000:02:00.0"));
        assert!(updated.contains("<tpm model='tpm-crb'>"));
        assert!(!updated.contains("11111111-1111-1111-1111-111111111111"));
        assert!(!updated.contains("/tmp/source.qcow2"));
        assert!(!updated.contains("52:54:00:11:22:33"));
    }
}
