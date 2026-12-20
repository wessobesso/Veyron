use veyron_core::clone::{suggested_clone_name, suggested_disk_name, CloneDiskTarget, CloneKind};
use veyron_core::storage::VmDiskInfo;

pub fn suggested_name(source_name: &str) -> String {
    suggested_clone_name(source_name)
}

pub fn disk_lines(clone_name: &str, disks: &[VmDiskInfo]) -> String {
    let writable: Vec<&VmDiskInfo> = disks
        .iter()
        .filter(|disk| disk.device != "cdrom" && !disk.readonly)
        .collect();
    writable
        .iter()
        .enumerate()
        .map(|(index, disk)| {
            let source_name = std::path::Path::new(&disk.path)
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("disk.qcow2");
            suggested_disk_name(clone_name, source_name, index, writable.len())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn disk_entries(disks: &[VmDiskInfo]) -> Vec<(String, String)> {
    disks
        .iter()
        .filter(|disk| disk.device != "cdrom" && !disk.readonly)
        .map(|disk| {
            (
                disk.target.clone(),
                format!("{} · {}", disk.path, format_label(disk.format)),
            )
        })
        .collect()
}

pub fn disk_targets(disks: &[VmDiskInfo], names: &str) -> Result<Vec<CloneDiskTarget>, String> {
    let writable: Vec<&VmDiskInfo> = disks
        .iter()
        .filter(|disk| disk.device != "cdrom" && !disk.readonly)
        .collect();
    let mut lines: Vec<&str> = names
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() == 1 && writable.len() > 1 && lines[0].contains(',') {
        lines = lines[0]
            .split(',')
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
    }
    if lines.len() != writable.len() {
        return Err("Enter one destination disk name for each writable source disk.".into());
    }
    Ok(writable
        .into_iter()
        .zip(lines)
        .map(|(disk, name)| CloneDiskTarget {
            source_path: disk.path.clone(),
            target_name: name.to_string(),
        })
        .collect())
}

pub fn kind_from_index(index: i32) -> CloneKind {
    if index == 1 {
        CloneKind::Linked
    } else {
        CloneKind::Full
    }
}

pub fn linked_supported(disks: &[VmDiskInfo]) -> bool {
    let writable: Vec<&VmDiskInfo> = disks
        .iter()
        .filter(|disk| disk.device != "cdrom" && !disk.readonly)
        .collect();
    !writable.is_empty()
        && writable
            .iter()
            .all(|disk| matches!(disk.format, veyron_core::vm::config::DiskFormat::Qcow2))
}

fn format_label(format: veyron_core::vm::config::DiskFormat) -> &'static str {
    match format {
        veyron_core::vm::config::DiskFormat::Qcow2 => "qcow2",
        veyron_core::vm::config::DiskFormat::Raw => "raw",
        veyron_core::vm::config::DiskFormat::Iso => "iso",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::vm::config::{DiskFormat, StorageControllerKind};

    fn disk(path: &str, format: DiskFormat, readonly: bool, device: &str) -> VmDiskInfo {
        VmDiskInfo {
            path: path.into(),
            device: device.into(),
            target: "vda".into(),
            bus: StorageControllerKind::Virtio,
            format,
            capacity_bytes: 1024,
            allocation_bytes: 512,
            readonly,
        }
    }

    #[test]
    fn clone_disk_names_accept_lines_or_commas() {
        let disks = vec![
            disk("/tmp/a.qcow2", DiskFormat::Qcow2, false, "disk"),
            disk("/tmp/b.qcow2", DiskFormat::Qcow2, false, "disk"),
            disk("/tmp/install.iso", DiskFormat::Iso, true, "cdrom"),
        ];
        let from_lines = disk_targets(&disks, "clone-a.qcow2\nclone-b.qcow2").unwrap();
        assert_eq!(from_lines[1].target_name, "clone-b.qcow2");
        let from_commas = disk_targets(&disks, "clone-a.qcow2, clone-b.qcow2").unwrap();
        assert_eq!(from_commas[0].source_path, "/tmp/a.qcow2");
        assert!(disk_targets(&disks, "only-one.qcow2").is_err());
        assert!(linked_supported(&disks));
        assert_eq!(suggested_name("guest"), "guest-clone");
    }
}
