use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use std::process::Command;

use veyron_core::error::{Error, Result};
use veyron_core::storage::{
    CreateVolumeRequest, DeleteVolumeRequest, ResizeVolumeRequest, StoragePoolState,
    StoragePoolSummary, StorageVolumeSummary,
};
use veyron_core::vm::config::DiskFormat;
use virt::connect::Connect;
use virt::storage_pool::StoragePool;
use virt::storage_vol::StorageVol;
use virt::sys;

use crate::domain_xml::escape;
use crate::error::map_virt_error;
use crate::report::if_absent;

const POOL_FLAGS: sys::virConnectListAllStoragePoolsFlags =
    sys::VIR_CONNECT_LIST_STORAGE_POOLS_ACTIVE
        | sys::VIR_CONNECT_LIST_STORAGE_POOLS_INACTIVE
        | sys::VIR_CONNECT_LIST_STORAGE_POOLS_DIR;

const LIST_ALL_POOLS: sys::virConnectListAllStoragePoolsFlags =
    sys::VIR_CONNECT_LIST_STORAGE_POOLS_ACTIVE | sys::VIR_CONNECT_LIST_STORAGE_POOLS_INACTIVE;

const VEYRON_POOL: &str = "veyron";
const VEYRON_VOLUME_OWNER: &str = "veyron-managed:";
static STORAGE_LOCK: Mutex<()> = Mutex::new(());

pub struct CreatedVolume {
    pub path: String,
    #[allow(dead_code)]
    name: String,
}

pub fn ensure_disk_volume(
    conn: &Connect,
    uri: &str,
    volume_name: &str,
    format: DiskFormat,
    size_gib: u32,
    owner_uuid: &str,
) -> Result<CreatedVolume> {
    let _guard = STORAGE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let pool = ensure_pool(conn, uri)?;
    refresh_pool(&pool)?;

    if if_absent(|| pool.lookup_storage_vol_by_name(volume_name)).is_ok() {
        return Err(Error::AlreadyExists(format!(
            "storage volume {volume_name} already exists"
        )));
    }

    let capacity = u64::from(size_gib) * 1024 * 1024 * 1024;
    let format_name = match format {
        DiskFormat::Qcow2 => "qcow2",
        DiskFormat::Raw => "raw",
        DiskFormat::Iso => {
            return Err(Error::InvalidConfig(
                "ISO images are attached as media and are not created as new disks".into(),
            ))
        }
    };
    let xml = format!(
        "<volume>\n  <name>{}</name>\n  <capacity unit='bytes'>{capacity}</capacity>\n  <target>\n    <format type='{format_name}'/>\n  </target>\n  <description>{VEYRON_VOLUME_OWNER}{}</description>\n</volume>\n",
        escape(volume_name),
        escape(owner_uuid)
    );
    let volume = StorageVol::create_xml(&pool, &xml, 0)
        .map_err(|err| map_virt_error(err, "create storage volume"))?;
    let path = volume
        .path()
        .map_err(|err| map_virt_error(err, "read volume path"))?;
    Ok(CreatedVolume {
        path,
        name: volume_name.to_string(),
    })
}

pub fn resolve_pool_by_name(conn: &Connect, uri: &str, name: &str) -> Result<StoragePool> {
    resolve_pool(conn, uri, name)
}

pub fn pool_directory(pool: &StoragePool) -> Result<String> {
    pool_target_path(pool)
}

pub fn volume_file_name_for(name: &str, format: DiskFormat) -> String {
    volume_file_name(name, format)
}

pub fn refresh_storage_pool(pool: &StoragePool) -> Result<()> {
    refresh_pool(pool)
}

pub fn activate_storage_pool(pool: &StoragePool) -> Result<()> {
    activate_pool(pool)
}

pub fn volume_exists(conn: &Connect, uri: &str, volume_name: &str) -> Result<bool> {
    let _guard = STORAGE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let pool = ensure_pool(conn, uri)?;
    Ok(if_absent(|| pool.lookup_storage_vol_by_name(volume_name)).is_ok())
}

pub fn delete_created_volume(conn: &Connect, uri: &str, volume_name: &str) -> Result<()> {
    let _guard = STORAGE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let pool = ensure_pool(conn, uri)?;
    if let Ok(volume) = if_absent(|| pool.lookup_storage_vol_by_name(volume_name)) {
        volume
            .delete(0)
            .map_err(|err| map_virt_error(err, "roll back storage volume"))?;
    }
    Ok(())
}

pub fn list_pools(conn: &Connect) -> Result<Vec<StoragePoolSummary>> {
    let pools = conn
        .list_all_storage_pools(LIST_ALL_POOLS)
        .map_err(|err| map_virt_error(err, "list storage pools"))?;
    let mut summaries = Vec::with_capacity(pools.len());
    for pool in pools {
        summaries.push(summarize_pool(&pool)?);
    }
    summaries.sort_by(|left, right| left.name.to_lowercase().cmp(&right.name.to_lowercase()));
    Ok(summaries)
}

pub fn list_volumes(conn: &Connect, pool_name: &str) -> Result<Vec<StorageVolumeSummary>> {
    let pool = lookup_pool(conn, pool_name)?;
    if !pool.is_active().unwrap_or(false) {
        return Ok(Vec::new());
    }
    let _ = refresh_pool(&pool);
    let volumes = pool
        .list_all_volumes(0)
        .map_err(|err| map_virt_error(err, "list storage volumes"))?;
    let mut summaries = Vec::with_capacity(volumes.len());
    for volume in volumes {
        summaries.push(summarize_volume(pool_name, &volume)?);
    }
    summaries.sort_by(|left, right| left.name.to_lowercase().cmp(&right.name.to_lowercase()));
    Ok(summaries)
}

pub fn create_volume(
    conn: &Connect,
    uri: &str,
    request: &CreateVolumeRequest,
) -> Result<StorageVolumeSummary> {
    create_volume_with_owner(conn, uri, request, None)
}

pub fn create_volume_for_vm(
    conn: &Connect,
    uri: &str,
    request: &CreateVolumeRequest,
    owner_uuid: &str,
) -> Result<StorageVolumeSummary> {
    create_volume_with_owner(conn, uri, request, Some(owner_uuid))
}

fn create_volume_with_owner(
    conn: &Connect,
    uri: &str,
    request: &CreateVolumeRequest,
    owner_uuid: Option<&str>,
) -> Result<StorageVolumeSummary> {
    request.validate()?;
    let _guard = STORAGE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let pool = resolve_pool(conn, uri, &request.pool)?;
    refresh_pool(&pool)?;
    let request_name = owner_uuid
        .map(|owner| format!("veyron-{owner}-{}", request.name))
        .unwrap_or_else(|| request.name.clone());
    let name = volume_file_name(&request_name, request.format);
    if if_absent(|| pool.lookup_storage_vol_by_name(&name)).is_ok() {
        return Err(Error::AlreadyExists(format!(
            "storage volume {name} already exists"
        )));
    }
    if let Ok(pool_path) = pool_target_path(&pool) {
        let candidate = Path::new(&pool_path).join(&name);
        if candidate.exists() {
            return Err(Error::AlreadyExists(format!(
                "storage volume {} already exists",
                candidate.display()
            )));
        }
    }
    let capacity = veyron_core::storage::gib_to_bytes(request.size_gib);
    let format_name = match request.format {
        DiskFormat::Qcow2 => "qcow2",
        DiskFormat::Raw => "raw",
        DiskFormat::Iso => {
            return Err(Error::InvalidConfig(
                "ISO images are attached as media and are not created as new disks".into(),
            ))
        }
    };
    let description = owner_uuid
        .map(|owner| {
            format!(
                "  <description>{VEYRON_VOLUME_OWNER}{}</description>\n",
                escape(owner)
            )
        })
        .unwrap_or_default();
    let xml = format!(
        "<volume>\n  <name>{}</name>\n  <capacity unit='bytes'>{capacity}</capacity>\n  <target>\n    <format type='{format_name}'/>\n  </target>\n{description}</volume>\n",
        escape(&name)
    );
    let volume = StorageVol::create_xml(&pool, &xml, 0)
        .map_err(|err| map_virt_error(err, "create storage volume"))?;
    let pool_name = pool.name().unwrap_or_else(|_| request.pool.clone());
    summarize_volume(&pool_name, &volume)
}

pub fn volume_owned_by(volume: &StorageVol, owner_uuid: &str) -> bool {
    let marked_description = volume
        .xml_desc(0)
        .ok()
        .and_then(|xml| first_xml_text(&xml, "description"))
        .is_some_and(|description| description == format!("{VEYRON_VOLUME_OWNER}{owner_uuid}"));
    // File-backed libvirt pools commonly discard volume descriptions. New Veyron
    // VM disks therefore also carry a UUID-qualified volume name, which survives
    // domain undefinition and can be checked without guessing from a path.
    let name_marker = volume
        .name()
        .ok()
        .is_some_and(|name| name.starts_with(&format!("veyron-{owner_uuid}-")));
    marked_description || name_marker
}

fn first_xml_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim().to_string())
}

pub fn resize_volume(
    conn: &Connect,
    request: &ResizeVolumeRequest,
) -> Result<StorageVolumeSummary> {
    let _guard = STORAGE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let pool = lookup_pool(conn, &request.pool)?;
    activate_pool(&pool)?;
    refresh_pool(&pool)?;
    let volume = pool
        .lookup_storage_vol_by_name(&request.name)
        .map_err(|err| map_virt_error(err, "lookup storage volume"))?;
    let info = volume
        .info()
        .map_err(|err| map_virt_error(err, "inspect storage volume"))?;
    let requested = request.validate(info.capacity)?;
    volume
        .resize(requested, 0)
        .map_err(|err| map_virt_error(err, "resize storage volume"))?;
    summarize_volume(&request.pool, &volume)
}

pub fn delete_volume(conn: &Connect, request: &DeleteVolumeRequest) -> Result<()> {
    request.validate()?;
    let _guard = STORAGE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let pool = lookup_pool(conn, &request.pool)?;
    activate_pool(&pool)?;
    let volume = pool
        .lookup_storage_vol_by_name(&request.name)
        .map_err(|err| map_virt_error(err, "lookup storage volume"))?;
    volume
        .delete(0)
        .map_err(|err| map_virt_error(err, "delete storage volume"))
}

pub fn inspect_path(conn: &Connect, path: &str) -> (DiskFormat, u64, u64) {
    if path.is_empty() || path == "unspecified" {
        return (DiskFormat::Raw, 0, 0);
    }
    if let Ok(volume) = if_absent(|| conn.lookup_storage_vol_by_path(path)) {
        let format = volume_format(&volume).unwrap_or(DiskFormat::Raw);
        if let Ok(info) = volume.info() {
            return (format, info.capacity, info.allocation);
        }
    }
    inspect_image(path)
}

pub fn volume_used_by_any_domain(conn: &Connect, path: &str) -> Result<Option<(String, bool)>> {
    Ok(volume_domain_owners(conn, path)?.into_iter().next())
}

pub fn volume_domain_owners(conn: &Connect, path: &str) -> Result<Vec<(String, bool)>> {
    let flags = sys::VIR_CONNECT_LIST_DOMAINS_ACTIVE | sys::VIR_CONNECT_LIST_DOMAINS_INACTIVE;
    let domains = conn
        .list_all_domains(flags)
        .map_err(|err| map_virt_error(err, "list domains"))?;
    let mut owners = Vec::new();
    for domain in domains {
        let xml = domain
            .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
            .or_else(|_| domain.xml_desc(0))
            .map_err(|err| map_virt_error(err, "inspect volume usage"))?;
        if crate::storage_xml::disk_paths(&xml)
            .iter()
            .any(|item| item == path)
        {
            let name = domain.name().unwrap_or_else(|_| "unknown".into());
            let active = domain.is_active().unwrap_or(false);
            owners.push((name, active));
        }
    }
    Ok(owners)
}

pub fn require_path_exists(path: &str) -> Result<()> {
    if !Path::new(path).is_file() {
        return Err(Error::NotFound(format!(
            "volume file was not found: {path}"
        )));
    }
    Ok(())
}

fn summarize_pool(pool: &StoragePool) -> Result<StoragePoolSummary> {
    let name = pool
        .name()
        .map_err(|err| map_virt_error(err, "read pool name"))?;
    let uuid = pool.uuid_string().unwrap_or_default();
    let active = pool.is_active().unwrap_or(false);
    if active {
        let _ = refresh_pool(pool);
    }
    let info = pool.info().ok();
    let volume_count = if active {
        pool.num_of_volumes().unwrap_or(0)
    } else {
        0
    };
    Ok(StoragePoolSummary {
        name,
        uuid,
        state: info
            .as_ref()
            .map(|info| StoragePoolState::from_raw(info.state))
            .unwrap_or(if active {
                StoragePoolState::Running
            } else {
                StoragePoolState::Inactive
            }),
        active,
        capacity_bytes: info.as_ref().map(|info| info.capacity).unwrap_or(0),
        allocation_bytes: info.as_ref().map(|info| info.allocation).unwrap_or(0),
        available_bytes: info.as_ref().map(|info| info.available).unwrap_or(0),
        volume_count,
    })
}

fn summarize_volume(pool: &str, volume: &StorageVol) -> Result<StorageVolumeSummary> {
    let name = volume
        .name()
        .map_err(|err| map_virt_error(err, "read volume name"))?;
    let path = volume.path().unwrap_or_default();
    let info = volume.info().ok();
    let format = volume_format(volume).unwrap_or_else(|| inspect_image(&path).0);
    Ok(StorageVolumeSummary {
        pool: pool.to_string(),
        name,
        path,
        format,
        capacity_bytes: info.as_ref().map(|info| info.capacity).unwrap_or(0),
        allocation_bytes: info.as_ref().map(|info| info.allocation).unwrap_or(0),
    })
}

fn volume_format(volume: &StorageVol) -> Option<DiskFormat> {
    let xml = volume.xml_desc(0).ok()?;
    if xml.contains("type='qcow2'") || xml.contains("type=\"qcow2\"") {
        Some(DiskFormat::Qcow2)
    } else if xml.contains("type='raw'") || xml.contains("type=\"raw\"") {
        if xml.contains(".iso") {
            Some(DiskFormat::Iso)
        } else {
            Some(DiskFormat::Raw)
        }
    } else {
        None
    }
}

fn inspect_image(path: &str) -> (DiskFormat, u64, u64) {
    if let Ok(output) = Command::new("qemu-img")
        .args(["info", "--force-share", path])
        .stdin(std::process::Stdio::null())
        .output()
    {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            let format = if text.contains("file format: qcow2") {
                DiskFormat::Qcow2
            } else if path.ends_with(".iso") {
                DiskFormat::Iso
            } else {
                DiskFormat::Raw
            };
            let capacity = parse_qemu_img_bytes(&text, "virtual size").unwrap_or(0);
            let allocation = parse_qemu_img_bytes(&text, "file length")
                .or_else(|| parse_qemu_img_bytes(&text, "disk size"))
                .or_else(|| fs::metadata(path).ok().map(|meta| meta.len()))
                .unwrap_or(0);
            let capacity = if capacity == 0 {
                fs::metadata(path).ok().map(|meta| meta.len()).unwrap_or(0)
            } else {
                capacity
            };
            return (format, capacity, allocation);
        }
    }
    let metadata = fs::metadata(path).ok();
    let allocation = metadata.as_ref().map(|meta| meta.len()).unwrap_or(0);
    let format = if path.ends_with(".iso") {
        DiskFormat::Iso
    } else if path.ends_with(".qcow2") {
        DiskFormat::Qcow2
    } else {
        DiskFormat::Raw
    };
    (format, allocation, allocation)
}

fn parse_qemu_img_bytes(text: &str, label: &str) -> Option<u64> {
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if !lower.contains(label) {
            continue;
        }
        if let Some(start) = line.find('(') {
            if let Some(end) = line[start + 1..].find(" bytes") {
                return line[start + 1..start + 1 + end].trim().parse().ok();
            }
        }
        if let Some((_, value)) = line.split_once(':') {
            if let Some(bytes) = parse_human_size(value.trim()) {
                return Some(bytes);
            }
        }
    }
    None
}

fn parse_human_size(value: &str) -> Option<u64> {
    let mut parts = value.split_whitespace();
    let amount: f64 = parts.next()?.parse().ok()?;
    let unit = parts.next().unwrap_or("B").to_ascii_lowercase();
    let factor = match unit.as_str() {
        "b" | "bytes" => 1.0,
        "kib" | "k" => 1024.0,
        "mib" | "m" => 1024.0 * 1024.0,
        "gib" | "g" => 1024.0 * 1024.0 * 1024.0,
        "tib" | "t" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((amount * factor) as u64)
}

fn lookup_pool(conn: &Connect, name: &str) -> Result<StoragePool> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::InvalidConfig(
            "a storage pool name is required".into(),
        ));
    }
    conn.lookup_storage_pool_by_name(name).map_err(|err| {
        let mapped = map_virt_error(err, &format!("lookup storage pool {name}"));
        if matches!(mapped, Error::NotFound(_)) {
            mapped
        } else if mapped
            .to_string()
            .to_ascii_lowercase()
            .contains("not found")
        {
            Error::NotFound(format!("storage pool {name} was not found"))
        } else {
            mapped
        }
    })
}

fn resolve_pool(conn: &Connect, uri: &str, name: &str) -> Result<StoragePool> {
    if name.trim().is_empty() {
        ensure_pool(conn, uri)
    } else {
        let pool = lookup_pool(conn, name)?;
        activate_pool(&pool)?;
        Ok(pool)
    }
}

fn pool_target_path(pool: &StoragePool) -> Result<String> {
    let xml = pool
        .xml_desc(0)
        .map_err(|err| map_virt_error(err, "read pool XML"))?;
    let start = xml
        .find("<path>")
        .ok_or_else(|| Error::Hypervisor("storage pool XML is missing a target path".into()))?;
    let rest = &xml[start + 6..];
    let end = rest
        .find("</path>")
        .ok_or_else(|| Error::Hypervisor("storage pool XML has a malformed target path".into()))?;
    Ok(rest[..end].trim().to_string())
}

fn volume_file_name(name: &str, format: DiskFormat) -> String {
    let name = name.trim();
    if name.contains('.') {
        name.to_string()
    } else {
        match format {
            DiskFormat::Qcow2 => format!("{name}.qcow2"),
            DiskFormat::Raw => format!("{name}.raw"),
            DiskFormat::Iso => format!("{name}.iso"),
        }
    }
}

fn ensure_pool(conn: &Connect, uri: &str) -> Result<StoragePool> {
    if let Ok(pool) = if_absent(|| conn.lookup_storage_pool_by_name(VEYRON_POOL)) {
        activate_pool(&pool)?;
        return Ok(pool);
    }
    if let Ok(pool) = if_absent(|| conn.lookup_storage_pool_by_name("default")) {
        activate_pool(&pool)?;
        return Ok(pool);
    }

    let pools = conn
        .list_all_storage_pools(POOL_FLAGS)
        .map_err(|err| map_virt_error(err, "list storage pools"))?;
    for pool in pools {
        if activate_pool(&pool).is_ok() {
            return Ok(pool);
        }
    }

    define_veyron_pool(conn, uri)
}

fn refresh_pool(pool: &StoragePool) -> Result<()> {
    for attempt in 0..8 {
        match pool.refresh(0) {
            Ok(()) => return Ok(()),
            Err(err)
                if attempt < 7
                    && err
                        .message()
                        .to_ascii_lowercase()
                        .contains("asynchronous jobs") =>
            {
                thread::sleep(Duration::from_millis(150));
            }
            Err(err) => return Err(map_virt_error(err, "refresh storage pool")),
        }
    }
    Err(Error::Hypervisor(
        "refresh storage pool: storage pool stayed busy".into(),
    ))
}

fn activate_pool(pool: &StoragePool) -> Result<()> {
    match pool.is_active() {
        Ok(true) => Ok(()),
        Ok(false) => pool
            .create(0)
            .map_err(|err| map_virt_error(err, "start storage pool")),
        Err(err) => Err(map_virt_error(err, "inspect storage pool")),
    }
}

fn define_veyron_pool(conn: &Connect, uri: &str) -> Result<StoragePool> {
    let target = default_pool_path(uri)?;
    if !target.exists() {
        fs::create_dir_all(&target).map_err(|err| {
            Error::Hypervisor(format!(
                "create storage directory {}: {err}",
                target.display()
            ))
        })?;
    }
    if !is_writable(&target) {
        return Err(Error::PermissionDenied(format!(
            "storage directory {} is not writable",
            target.display()
        )));
    }

    let xml = format!(
        "<pool type='dir'>\n  <name>{VEYRON_POOL}</name>\n  <target>\n    <path>{}</path>\n  </target>\n</pool>\n",
        escape(&target.display().to_string())
    );
    let pool = conn
        .define_storage_pool_xml(&xml, 0)
        .map_err(|err| map_virt_error(err, "define storage pool"))?;
    if pool.build(0).is_err() {
        // Directory pools can already exist on disk; start still proceeds.
    }
    activate_pool(&pool)?;
    pool.set_autostart(true)
        .map_err(|err| map_virt_error(err, "autostart storage pool"))?;
    Ok(pool)
}

fn default_pool_path(uri: &str) -> Result<PathBuf> {
    if uri.contains("session") {
        Ok(session_storage_dir())
    } else {
        let system = PathBuf::from("/var/lib/libvirt/images");
        if system.is_dir() && is_writable(&system) {
            Ok(system)
        } else {
            Err(Error::PermissionDenied(
                "qemu:///system has no writable directory storage pool. Create or activate a pool this user can write to, such as a pool targeting a directory with write permission.".into(),
            ))
        }
    }
}

fn session_storage_dir() -> PathBuf {
    if let Ok(data) = std::env::var("XDG_DATA_HOME") {
        if !data.is_empty() {
            return PathBuf::from(data).join("veyron").join("storage");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home)
        .join(".local")
        .join("share")
        .join("veyron")
        .join("storage")
}

fn is_writable(path: &Path) -> bool {
    let probe = path.join(".veyron-write-test");
    match fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_storage_dir_is_under_user_data() {
        let path = session_storage_dir();
        assert!(path.ends_with("veyron/storage"));
    }

    #[test]
    fn qemu_img_sizes_parse_bytes_and_human_units() {
        let text = "virtual size: 70 GiB (75161927680 bytes)\ndisk size: 39.4 GiB\n    file length: 43.2 GiB (46386118656 bytes)\n";
        assert_eq!(
            parse_qemu_img_bytes(text, "virtual size"),
            Some(75161927680)
        );
        assert_eq!(parse_qemu_img_bytes(text, "file length"), Some(46386118656));
        assert_eq!(
            parse_qemu_img_bytes(text, "disk size"),
            Some((39.4 * 1024.0 * 1024.0 * 1024.0) as u64)
        );
    }
}
