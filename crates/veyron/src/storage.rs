use veyron_core::storage::{
    format_bytes, HostNvmeNamespace, StoragePoolSummary, StorageVolumeSummary, VmDiskInfo,
    VmStorageInventory,
};
use veyron_core::vm::config::{DiskFormat, StorageControllerKind};

pub fn pool_entries(pools: &[StoragePoolSummary]) -> Vec<(String, String)> {
    pools
        .iter()
        .map(|pool| {
            (
                format!("{} · {}", pool.name, pool.state.label()),
                format!(
                    "{} free of {} · {} used · {} volume(s) · {}",
                    format_bytes(pool.available_bytes),
                    format_bytes(pool.capacity_bytes),
                    format_bytes(pool.allocation_bytes),
                    pool.volume_count,
                    if pool.active { "active" } else { "inactive" }
                ),
            )
        })
        .collect()
}

pub fn volume_entries(volumes: &[StorageVolumeSummary]) -> Vec<(String, String)> {
    volumes
        .iter()
        .map(|volume| {
            (
                format!("{} · {}", volume.name, format_label(volume.format)),
                format!(
                    "virtual {} · allocated {} · {}",
                    format_bytes(volume.capacity_bytes),
                    format_bytes(volume.allocation_bytes),
                    volume.path
                ),
            )
        })
        .collect()
}

pub fn disk_entries(disks: &[VmDiskInfo]) -> Vec<(String, String)> {
    disks
        .iter()
        .map(|disk| {
            (
                format!(
                    "{} · {} · {}",
                    disk.target,
                    bus_label(disk.bus),
                    format_label(disk.format)
                ),
                format!(
                    "virtual {} · allocated {} · {}",
                    format_bytes(disk.capacity_bytes),
                    format_bytes(disk.allocation_bytes),
                    disk.path
                ),
            )
        })
        .collect()
}

pub fn host_nvme_entries(devices: &[HostNvmeNamespace]) -> Vec<(String, String)> {
    devices
        .iter()
        .map(|device| {
            (
                format!(
                    "{} · {}",
                    device.device_path,
                    if device.model.is_empty() {
                        "physical NVMe".to_string()
                    } else {
                        device.model.clone()
                    }
                ),
                format!(
                    "{} · {} · {}",
                    format_bytes(device.capacity_bytes),
                    if device.serial.is_empty() {
                        "serial unavailable"
                    } else {
                        device.serial.as_str()
                    },
                    device.safety_label()
                ),
            )
        })
        .collect()
}

pub fn attached_media(inventory: Option<&VmStorageInventory>) -> String {
    let Some(inventory) = inventory else {
        return "No virtual machine selected.".into();
    };
    let attached: Vec<String> = inventory
        .optical
        .iter()
        .filter(|disk| disk.path != "unspecified" && !disk.path.is_empty())
        .map(|disk| {
            let name = std::path::Path::new(&disk.path)
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or(disk.path.as_str());
            format!("{}: {}", disk.target, name)
        })
        .collect();
    if attached.is_empty() {
        "No installation media attached.".into()
    } else {
        attached.join(" · ")
    }
}

pub fn format_from_index(index: i32) -> DiskFormat {
    if index == 1 {
        DiskFormat::Raw
    } else {
        DiskFormat::Qcow2
    }
}

pub fn disk_bus_from_index(index: i32) -> StorageControllerKind {
    match index {
        1 => StorageControllerKind::Sata,
        2 => StorageControllerKind::Scsi,
        3 => StorageControllerKind::Ide,
        4 => StorageControllerKind::Nvme,
        _ => StorageControllerKind::Virtio,
    }
}

pub fn cd_bus_from_index(index: i32) -> StorageControllerKind {
    match index {
        1 => StorageControllerKind::Scsi,
        2 => StorageControllerKind::Ide,
        _ => StorageControllerKind::Sata,
    }
}

pub fn browse_iso() -> Option<String> {
    crate::portability_ui::pick_path(&[
        (
            "kdialog",
            &["--getopenfilename", ".", "*.iso *.ISO|ISO images"],
        ),
        (
            "zenity",
            &["--file-selection", "--file-filter=ISO images | *.iso *.ISO"],
        ),
    ])
}

fn format_label(format: DiskFormat) -> &'static str {
    match format {
        DiskFormat::Qcow2 => "qcow2",
        DiskFormat::Raw => "raw",
        DiskFormat::Iso => "iso",
    }
}

fn bus_label(bus: StorageControllerKind) -> &'static str {
    match bus {
        StorageControllerKind::Ide => "ide",
        StorageControllerKind::Sata => "sata",
        StorageControllerKind::Scsi => "scsi",
        StorageControllerKind::Nvme => "NVMe (virtual)",
        StorageControllerKind::Virtio => "virtio",
    }
}
