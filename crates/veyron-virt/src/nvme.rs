use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use veyron_core::error::{Error, Result};
use veyron_core::storage::HostNvmeNamespace;
use virt::connect::Connect;

use crate::error::map_virt_error;

/// Read-only discovery of host NVMe namespaces. This does not inspect or bind
/// controllers through VFIO and does not make any namespace assignable.
pub fn list_host_nvme_namespaces() -> Result<Vec<HostNvmeNamespace>> {
    discover_host_nvme_namespaces(
        Path::new("/sys/class/block"),
        Path::new("/sys/class/nvme"),
        Path::new("/sys/dev/block"),
        Path::new("/proc/self/mountinfo"),
    )
}

pub fn require_emulated_nvme_support(conn: &Connect) -> Result<()> {
    let capabilities = conn
        .domain_capabilities(None, None, None, None, 0)
        .map_err(|err| map_virt_error(err, "check virtual NVMe support"))?;
    if capabilities_advertise_nvme_bus(&capabilities) {
        Ok(())
    } else {
        Err(Error::InvalidConfig(
            "this QEMU/libvirt connection does not advertise emulated NVMe disk support".into(),
        ))
    }
}

fn capabilities_advertise_nvme_bus(capabilities: &str) -> bool {
    let bus_enum = capabilities
        .find("<enum name='bus'>")
        .or_else(|| capabilities.find("<enum name=\"bus\">"))
        .and_then(|start| {
            let rest = &capabilities[start..];
            rest.find("</enum>").map(|end| &rest[..end])
        });
    bus_enum.is_some_and(|enumeration| enumeration.contains("<value>nvme</value>"))
}

fn discover_host_nvme_namespaces(
    block_root: &Path,
    controller_root: &Path,
    dev_block_root: &Path,
    mountinfo_path: &Path,
) -> Result<Vec<HostNvmeNamespace>> {
    if !block_root.is_dir() {
        return Ok(Vec::new());
    }
    let mountinfo = fs::read_to_string(mountinfo_path).unwrap_or_default();
    let mounts = parse_mountinfo(&mountinfo);
    let mut rows = Vec::new();
    let entries = fs::read_dir(block_root)
        .map_err(|err| Error::Hypervisor(format!("could not inspect host NVMe devices: {err}")))?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            Error::Hypervisor(format!("could not inspect host NVMe devices: {err}"))
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_nvme_namespace_name(&name) || entry.path().join("partition").exists() {
            continue;
        }
        let controller = name
            .strip_prefix("nvme")
            .and_then(|rest| rest.split_once('n'))
            .map(|(index, _)| format!("nvme{index}"))
            .unwrap_or_default();
        let namespace_dir = entry.path();
        let size_sectors = read_value(&namespace_dir.join("size"))
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        let dev = read_value(&namespace_dir.join("dev")).unwrap_or_default();
        let members = namespace_members(&namespace_dir, &name, &dev);
        let mounted = mounts.iter().any(|mount| {
            members.contains(&mount.device)
                || device_depends_on_namespace(
                    dev_block_root,
                    &mount.device,
                    &name,
                    &mut HashSet::new(),
                )
        });
        let host_critical = mounts.iter().any(|mount| {
            (mount.mountpoint == "/"
                || mount.mountpoint == "/boot"
                || mount.mountpoint.starts_with("/boot/"))
                && device_depends_on_namespace(
                    dev_block_root,
                    &mount.device,
                    &name,
                    &mut HashSet::new(),
                )
        });
        rows.push(HostNvmeNamespace {
            device_path: format!("/dev/{name}"),
            controller: controller.clone(),
            model: read_value(&controller_root.join(&controller).join("model")).unwrap_or_default(),
            serial: read_value(&controller_root.join(&controller).join("serial"))
                .unwrap_or_default(),
            capacity_bytes: size_sectors.saturating_mul(512),
            host_critical,
            mounted,
        });
    }
    rows.sort_by(|left, right| left.device_path.cmp(&right.device_path));
    Ok(rows)
}

struct MountInfo {
    device: String,
    mountpoint: String,
}

fn parse_mountinfo(contents: &str) -> Vec<MountInfo> {
    contents
        .lines()
        .filter_map(|line| {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            Some(MountInfo {
                device: fields.get(2)?.to_string(),
                mountpoint: fields.get(4)?.replace("\\040", " "),
            })
        })
        .collect()
}

fn is_nvme_namespace_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("nvme") else {
        return false;
    };
    let Some((controller, namespace)) = rest.split_once('n') else {
        return false;
    };
    !controller.is_empty()
        && controller.chars().all(|ch| ch.is_ascii_digit())
        && !namespace.is_empty()
        && namespace.chars().all(|ch| ch.is_ascii_digit())
}

fn namespace_members(namespace_dir: &Path, name: &str, dev: &str) -> HashSet<String> {
    let mut members = HashSet::new();
    if !dev.is_empty() {
        members.insert(dev.to_string());
    }
    members.insert(name.to_string());
    if let Ok(entries) = fs::read_dir(namespace_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.join("partition").exists() {
                if let Some(part_dev) = read_value(&path.join("dev")) {
                    members.insert(part_dev);
                }
                members.insert(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    members
}

fn device_depends_on_namespace(
    dev_block_root: &Path,
    device: &str,
    namespace: &str,
    visited: &mut HashSet<String>,
) -> bool {
    if !visited.insert(device.to_string()) {
        return false;
    }
    let device_path = dev_block_root.join(device);
    let resolved = fs::canonicalize(&device_path).unwrap_or(device_path);
    let name = resolved
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if name == namespace || name.starts_with(&format!("{namespace}p")) {
        return true;
    }
    let slaves = resolved.join("slaves");
    let Ok(entries) = fs::read_dir(slaves) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let slave = entry.file_name().to_string_lossy().into_owned();
        let dev = read_value(&entry.path().join("dev")).unwrap_or(slave);
        device_depends_on_namespace(dev_block_root, &dev, namespace, visited)
    })
}

fn read_value(path: &PathBuf) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempTree(PathBuf);

    impl TempTree {
        fn new() -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "veyron-nvme-discovery-{}-{unique}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn discovery_lists_namespaces_and_marks_root_backed_devices_host_critical() {
        let temp = TempTree::new();
        let block = temp.0.join("class/block");
        let controllers = temp.0.join("class/nvme");
        let dev_block = temp.0.join("dev/block");
        fs::create_dir_all(block.join("nvme0n1/nvme0n1p1")).unwrap();
        fs::create_dir_all(controllers.join("nvme0")).unwrap();
        fs::create_dir_all(dev_block.join("259:2/slaves")).unwrap();
        fs::write(block.join("nvme0n1/size"), "2048").unwrap();
        fs::write(block.join("nvme0n1/dev"), "259:0").unwrap();
        fs::write(block.join("nvme0n1/nvme0n1p1/partition"), "1").unwrap();
        fs::write(block.join("nvme0n1/nvme0n1p1/dev"), "259:1").unwrap();
        fs::write(controllers.join("nvme0/model"), "Example NVMe").unwrap();
        fs::write(controllers.join("nvme0/serial"), "SERIAL1").unwrap();
        std::os::unix::fs::symlink(block.join("nvme0n1/nvme0n1p1"), dev_block.join("259:1"))
            .unwrap();
        std::os::unix::fs::symlink(
            dev_block.join("259:1"),
            dev_block.join("259:2/slaves/nvme0n1p1"),
        )
        .unwrap();
        let mountinfo = temp.0.join("mountinfo");
        fs::write(&mountinfo, "1 0 259:2 / / rw - ext4 /dev/mapper/root rw\n").unwrap();

        let devices =
            discover_host_nvme_namespaces(&block, &controllers, &dev_block, &mountinfo).unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device_path, "/dev/nvme0n1");
        assert_eq!(devices[0].model, "Example NVMe");
        assert_eq!(devices[0].serial, "SERIAL1");
        assert_eq!(devices[0].capacity_bytes, 2048 * 512);
        assert!(devices[0].host_critical);
        assert_eq!(devices[0].safety_label(), "host critical · never assign");
    }

    #[test]
    fn namespace_name_parser_excludes_partitions_and_non_nvme_devices() {
        assert!(is_nvme_namespace_name("nvme12n3"));
        assert!(!is_nvme_namespace_name("nvme12n3p1"));
        assert!(!is_nvme_namespace_name("sda"));
    }

    #[test]
    fn capability_probe_requires_nvme_bus_in_disk_capabilities() {
        assert!(capabilities_advertise_nvme_bus(
            "<disk><enum name='bus'><value>virtio</value><value>nvme</value></enum></disk>"
        ));
        assert!(!capabilities_advertise_nvme_bus(
            "<disk><enum name='bus'><value>virtio</value></enum></disk>"
        ));
        assert!(!capabilities_advertise_nvme_bus(
            "<enum name='diskDevice'><value>nvme</value></enum>"
        ));
    }
}
