use veyron_core::error::{Error, Result};
use veyron_core::vm::config::{Chipset, DiskFormat, StorageControllerKind};

use crate::domain_xml::escape;
use crate::xml::ParsedDomain;

/// Attach a virtual disk to inactive domain XML.
pub fn attach_disk(
    xml: &str,
    path: &str,
    format: DiskFormat,
    bus: StorageControllerKind,
) -> Result<String> {
    require_domain_xml(xml)?;
    if path.trim().is_empty() {
        return Err(Error::InvalidConfig(
            "attaching a disk requires a volume path".into(),
        ));
    }
    if disk_path_in_use(xml, path) {
        return Err(Error::AlreadyExists(format!(
            "volume {path} is already attached to this virtual machine"
        )));
    }
    require_disk_bus(xml, bus)?;
    let mut devices = devices_block(xml)?;
    devices = ensure_controller(&devices, bus)?;
    if bus == StorageControllerKind::Nvme {
        devices = ensure_nvme_controller(&devices, &ParsedDomain::parse(xml).uuid)?;
    }
    let target = next_target(&devices, bus, false)?;
    let block = disk_block(path, format, "disk", &target, bus_name(bus), false);
    let devices = insert_into_devices(&devices, &block)?;
    let updated = replace_devices(xml, &devices)?;
    preserve_storage_edit(xml, &updated, &[])?;
    Ok(updated)
}

/// Detach a disk by target device. The volume file is left in place.
pub fn detach_disk(xml: &str, target: &str) -> Result<(String, String)> {
    require_domain_xml(xml)?;
    let devices = devices_block(xml)?;
    let disks = file_disks(&devices);
    let disk_count = disks
        .iter()
        .filter(|disk| attr_of(disk, "device").as_deref() != Some("cdrom"))
        .count();
    if disk_count <= 1 {
        return Err(Error::InvalidConfig(
            "a virtual machine must keep at least one virtual disk".into(),
        ));
    }
    let block = find_device(&devices, target, "disk")?;
    let path = disk_path(block).unwrap_or_default();
    let devices = devices.replacen(block, "", 1);
    let updated = replace_devices(xml, &devices)?;
    preserve_storage_edit(xml, &updated, &[path.as_str()])?;
    Ok((updated, path))
}

/// Add an empty CD/DVD drive.
pub fn add_cdrom(xml: &str, bus: StorageControllerKind) -> Result<String> {
    require_domain_xml(xml)?;
    require_optical_bus(xml, bus)?;
    let mut devices = devices_block(xml)?;
    devices = ensure_controller(&devices, bus)?;
    let target = next_target(&devices, bus, true)?;
    let block = format!(
        "    <disk type='file' device='cdrom'>\n      <driver name='qemu' type='raw'/>\n      <target dev='{target}' bus='{}'/>\n      <readonly/>\n    </disk>\n",
        bus_name(bus)
    );
    let devices = insert_into_devices(&devices, &block)?;
    let updated = replace_devices(xml, &devices)?;
    preserve_storage_edit(xml, &updated, &[])?;
    Ok(updated)
}

/// Remove a CD/DVD drive. ISO files are not deleted.
pub fn remove_cdrom(xml: &str, target: &str) -> Result<String> {
    require_domain_xml(xml)?;
    let devices = devices_block(xml)?;
    let block = find_device(&devices, target, "cdrom")?;
    let devices = devices.replacen(block, "", 1);
    let updated = replace_devices(xml, &devices)?;
    preserve_storage_edit(xml, &updated, &[])?;
    Ok(updated)
}

/// Attach or replace installation media on a CD/DVD drive.
pub fn attach_iso(xml: &str, target: &str, iso_path: &str) -> Result<String> {
    require_domain_xml(xml)?;
    let devices = devices_block(xml)?;
    let block = find_device(&devices, target, "cdrom")?.to_string();
    let updated_block = set_cdrom_source(&plain_drive(&block), Some(iso_path))?;
    let devices = devices.replacen(&block, &updated_block, 1);
    let updated = replace_devices(xml, &devices)?;
    preserve_storage_edit(xml, &updated, &[])?;
    Ok(updated)
}

/// Eject installation media while keeping the CD/DVD drive.
pub fn detach_iso(xml: &str, target: &str) -> Result<String> {
    require_domain_xml(xml)?;
    let devices = devices_block(xml)?;
    let block = find_device(&devices, target, "cdrom")?.to_string();
    let updated_block = set_cdrom_source(&plain_drive(&block), None)?;
    let devices = devices.replacen(&block, &updated_block, 1);
    let updated = replace_devices(xml, &devices)?;
    preserve_storage_edit(xml, &updated, &[])?;
    Ok(updated)
}

pub fn disk_paths(xml: &str) -> Vec<String> {
    ParsedDomain::parse(xml)
        .disks
        .into_iter()
        .filter(|disk| disk.path != "unspecified")
        .map(|disk| disk.path)
        .collect()
}

fn require_disk_bus(xml: &str, bus: StorageControllerKind) -> Result<()> {
    match bus {
        StorageControllerKind::Virtio
        | StorageControllerKind::Sata
        | StorageControllerKind::Scsi => Ok(()),
        StorageControllerKind::Ide => {
            if ParsedDomain::parse(xml).chipset == Chipset::I440fx {
                Ok(())
            } else {
                Err(Error::InvalidConfig(
                    "IDE disks are available on i440fx guests".into(),
                ))
            }
        }
        StorageControllerKind::Nvme if ParsedDomain::parse(xml).chipset == Chipset::Q35 => Ok(()),
        StorageControllerKind::Nvme => Err(Error::InvalidConfig(
            "virtual NVMe disks require a Q35 guest chipset".into(),
        )),
    }
}

fn require_optical_bus(xml: &str, bus: StorageControllerKind) -> Result<()> {
    match bus {
        StorageControllerKind::Sata | StorageControllerKind::Scsi => Ok(()),
        StorageControllerKind::Ide => {
            if ParsedDomain::parse(xml).chipset == Chipset::I440fx {
                Ok(())
            } else {
                Err(Error::InvalidConfig(
                    "IDE CD/DVD drives are available on i440fx guests".into(),
                ))
            }
        }
        StorageControllerKind::Virtio | StorageControllerKind::Nvme => Err(Error::InvalidConfig(
            "CD/DVD drives use SATA, SCSI, or IDE buses".into(),
        )),
    }
}

pub(crate) fn ensure_controller(devices: &str, bus: StorageControllerKind) -> Result<String> {
    let needed = match bus {
        StorageControllerKind::Scsi => Some(("scsi", "virtio-scsi")),
        StorageControllerKind::Sata => Some(("sata", "")),
        _ => None,
    };
    let Some((kind, model)) = needed else {
        return Ok(devices.to_string());
    };
    let present = elements(devices, "controller")
        .into_iter()
        .any(|block| attr_of(block, "type").as_deref() == Some(kind));
    if present {
        return Ok(devices.to_string());
    }
    let block = if model.is_empty() {
        format!("    <controller type='{kind}' index='0'/>\n")
    } else {
        format!("    <controller type='{kind}' index='0' model='{model}'/>\n")
    };
    insert_into_devices(devices, &block)
}

pub(crate) fn ensure_nvme_controller(devices: &str, vm_uuid: &str) -> Result<String> {
    if vm_uuid.is_empty() {
        return Err(Error::InvalidConfig(
            "a VM UUID is required to configure its virtual NVMe controller".into(),
        ));
    }
    let existing = elements(devices, "controller")
        .into_iter()
        .find(|block| {
            attr_of(block, "type").as_deref() == Some("nvme")
                && attr_of(block, "index").as_deref() == Some("0")
        })
        .map(str::to_string);
    if let Some(controller) = existing {
        if first_element(&controller, "serial").is_some() {
            return Ok(devices.to_string());
        }
        let serial = crate::domain_xml::nvme_controller_serial(vm_uuid);
        let patched = controller.replace(
            "</controller>",
            &format!(
                "      <serial>{}</serial>\n    </controller>",
                escape(&serial)
            ),
        );
        return Ok(devices.replacen(&controller, &patched, 1));
    }
    let serial = crate::domain_xml::nvme_controller_serial(vm_uuid);
    insert_into_devices(
        devices,
        &format!(
            "    <controller type='nvme' index='0'>\n      <serial>{}</serial>\n    </controller>\n",
            escape(&serial)
        ),
    )
}

pub(crate) fn next_target(
    devices: &str,
    bus: StorageControllerKind,
    cdrom: bool,
) -> Result<String> {
    let used: Vec<String> = elements(devices, "disk")
        .into_iter()
        .filter_map(|disk| first_element(disk, "target").and_then(|target| attr_of(target, "dev")))
        .collect();
    let prefix = match (bus, cdrom) {
        (StorageControllerKind::Virtio, _) => "vd",
        (StorageControllerKind::Ide, _) => "hd",
        (StorageControllerKind::Nvme, _) => "nvme0n",
        _ => "sd",
    };
    let limit = if bus == StorageControllerKind::Ide {
        4
    } else if bus == StorageControllerKind::Nvme {
        255
    } else {
        26
    };
    for index in 0..limit {
        let target = if bus == StorageControllerKind::Nvme {
            format!("{prefix}{}", index + 1)
        } else {
            format!("{prefix}{}", (b'a' + index as u8) as char)
        };
        if !used.iter().any(|item| item == &target) {
            return Ok(target);
        }
    }
    Err(Error::InvalidConfig(format!(
        "no free {prefix}* target device is available on this bus"
    )))
}

fn find_device<'a>(devices: &'a str, target: &str, device: &str) -> Result<&'a str> {
    elements(devices, "disk")
        .into_iter()
        .find(|block| {
            attr_of(block, "device").as_deref() == Some(device)
                && first_element(block, "target")
                    .and_then(|item| attr_of(item, "dev"))
                    .as_deref()
                    == Some(target)
        })
        .ok_or_else(|| {
            Error::NotFound(format!(
                "{device} target {target} is not attached to this virtual machine"
            ))
        })
}

/// A drive whose disc is changed by hand is no longer the one for the drivers.
fn plain_drive(block: &str) -> String {
    match first_element(block, "alias") {
        Some(alias)
            if attr_of(alias, "name").as_deref() == Some(crate::domain_xml::DRIVER_DRIVE) =>
        {
            block.replacen(alias, "", 1)
        }
        _ => block.to_string(),
    }
}

fn set_cdrom_source(block: &str, iso_path: Option<&str>) -> Result<String> {
    match (first_element(block, "source"), iso_path) {
        (Some(source), Some(path)) => {
            let rewritten = if attr_of(source, "file").is_some() {
                set_attr_on_open(source, "file", path)
            } else {
                format!("<source file='{}'/>", escape(path))
            };
            Ok(block.replacen(source, &rewritten, 1))
        }
        (Some(source), None) => Ok(block.replacen(source, "", 1)),
        (None, Some(path)) => Ok(block.replace(
            "</disk>",
            &format!("      <source file='{}'/>\n    </disk>", escape(path)),
        )),
        (None, None) => Ok(block.to_string()),
    }
}

fn disk_block(
    path: &str,
    format: DiskFormat,
    device: &str,
    target: &str,
    bus: &str,
    readonly: bool,
) -> String {
    let format = match format {
        DiskFormat::Qcow2 => "qcow2",
        DiskFormat::Raw | DiskFormat::Iso => "raw",
    };
    let readonly = if readonly { "      <readonly/>\n" } else { "" };
    format!(
        "    <disk type='file' device='{device}'>\n      <driver name='qemu' type='{format}'/>\n      <source file='{}'/>\n      <target dev='{target}' bus='{bus}'/>\n{readonly}    </disk>\n",
        escape(path)
    )
}

fn disk_path_in_use(xml: &str, path: &str) -> bool {
    ParsedDomain::parse(xml)
        .disks
        .iter()
        .any(|disk| disk.path == path)
}

fn disk_path(block: &str) -> Option<String> {
    first_element(block, "source").and_then(|source| {
        attr_of(source, "file")
            .or_else(|| attr_of(source, "dev"))
            .or_else(|| attr_of(source, "name"))
    })
}

fn file_disks<'a>(devices: &'a str) -> Vec<&'a str> {
    elements(devices, "disk")
}

fn devices_block(xml: &str) -> Result<String> {
    first_element(xml, "devices")
        .map(str::to_string)
        .ok_or_else(|| Error::InvalidConfig("domain XML is missing <devices>".into()))
}

fn replace_devices(xml: &str, devices: &str) -> Result<String> {
    let original = first_element(xml, "devices")
        .ok_or_else(|| Error::InvalidConfig("domain XML is missing <devices>".into()))?;
    Ok(xml.replacen(original, devices, 1))
}

fn require_domain_xml(xml: &str) -> Result<()> {
    if !xml.contains("<domain") || !xml.contains("<devices") {
        return Err(Error::InvalidConfig(
            "domain XML is incomplete, so storage cannot be edited safely".into(),
        ));
    }
    Ok(())
}

fn preserve_storage_edit(original: &str, updated: &str, removed_paths: &[&str]) -> Result<()> {
    if child_text(original, "uuid") != child_text(updated, "uuid") {
        return Err(preservation_error("the domain UUID changed"));
    }
    for block in elements(original, "hostdev") {
        if !updated.contains(block) {
            return Err(preservation_error(
                "a PCI host device assignment would be lost",
            ));
        }
    }
    if let Some(metadata) = first_element(original, "metadata") {
        if !updated.contains(metadata) {
            return Err(preservation_error("domain metadata would be lost"));
        }
    }
    for disk in elements(original, "disk") {
        if attr_of(disk, "device").as_deref() == Some("cdrom") {
            continue;
        }
        if let Some(source) = first_element(disk, "source") {
            let path = disk_path(disk).unwrap_or_default();
            if removed_paths.iter().any(|item| *item == path) {
                continue;
            }
            if !updated.contains(source) {
                return Err(preservation_error(
                    "an existing disk volume path would change",
                ));
            }
        }
    }
    Ok(())
}

fn preservation_error(reason: &str) -> Error {
    Error::InvalidConfig(format!(
        "storage cannot be saved because unsupported XML could not be preserved: {reason}"
    ))
}

fn insert_into_devices(devices: &str, insertion: &str) -> Result<String> {
    if let Some(index) = devices.rfind("</devices>") {
        let mut updated = devices.to_string();
        updated.insert_str(index, insertion);
        Ok(updated)
    } else {
        Err(Error::InvalidConfig(
            "domain XML has a malformed <devices> block".into(),
        ))
    }
}

fn set_attr_on_open(block: &str, attr: &str, value: &str) -> String {
    let Some(open_end) = block.find('>') else {
        return block.to_string();
    };
    let open = &block[..open_end];
    let rest = &block[open_end..];
    for quote in ['\'', '"'] {
        let key = format!("{attr}={quote}");
        if let Some(start) = find_attr(open, &key) {
            let value_start = start + key.len();
            if let Some(end) = open[value_start..].find(quote) {
                let mut updated = String::new();
                updated.push_str(&open[..value_start]);
                updated.push_str(&escape(value));
                updated.push_str(&open[value_start + end..]);
                updated.push_str(rest);
                return updated;
            }
        }
    }
    block.to_string()
}

fn child_text(xml: &str, tag: &str) -> Option<String> {
    first_element(xml, tag).and_then(inner_of)
}

fn inner_of(block: &str) -> Option<String> {
    let start = block.find('>')? + 1;
    let end = block.rfind("</")?;
    if end < start {
        return Some(String::new());
    }
    Some(block[start..end].trim().to_string())
}

fn attr_of(block: &str, attr: &str) -> Option<String> {
    let open_end = block.find('>')?;
    let open = &block[..open_end];
    for quote in ['"', '\''] {
        let key = format!("{attr}={quote}");
        if let Some(start) = find_attr(open, &key) {
            let rest = &open[start + key.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

fn find_attr(open: &str, key: &str) -> Option<usize> {
    let mut search = open;
    let mut offset = 0;
    while let Some(index) = search.find(key) {
        let absolute = offset + index;
        let boundary = absolute == 0
            || open.as_bytes()[absolute - 1].is_ascii_whitespace()
            || open.as_bytes()[absolute - 1] == b'<';
        if boundary {
            return Some(absolute);
        }
        offset = absolute + 1;
        search = &open[offset..];
    }
    None
}

fn first_element<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    elements(xml, tag).into_iter().next()
}

fn elements<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let next = after.chars().next().unwrap_or('\0');
        if !(next == '>' || next == '/' || next.is_ascii_whitespace()) {
            rest = &rest[start + 1..];
            continue;
        }
        let from_tag = &rest[start..];
        if let Some(self_end) = from_tag.find("/>") {
            if from_tag.find('>').is_some_and(|gt| self_end < gt) {
                found.push(&from_tag[..=self_end + 1]);
                rest = &from_tag[self_end + 2..];
                continue;
            }
        }
        if let Some(end) = from_tag.find(&close) {
            found.push(&from_tag[..end + close.len()]);
            rest = &from_tag[end + close.len()..];
        } else {
            break;
        }
    }
    found
}

fn bus_name(bus: StorageControllerKind) -> &'static str {
    match bus {
        StorageControllerKind::Ide => "ide",
        StorageControllerKind::Sata => "sata",
        StorageControllerKind::Scsi => "scsi",
        StorageControllerKind::Nvme => "nvme",
        StorageControllerKind::Virtio => "virtio",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUEST: &str = r#"
<domain type='kvm'>
  <name>demo</name>
  <uuid>11111111-1111-1111-1111-111111111111</uuid>
  <metadata>
    <veyron:assignment xmlns:veyron='https://veyron.local/ns/assignment/1.0'>
      <gpu mode='emulated' adapter='virtio' binding='deferred'>
      </gpu>
    </veyron:assignment>
  </metadata>
  <os>
    <type arch='x86_64' machine='q35'>hvm</type>
  </os>
  <devices>
    <disk type='file' device='disk'>
      <driver name='qemu' type='qcow2'/>
      <source file='/var/lib/veyron/demo.qcow2'/>
      <target dev='vda' bus='virtio'/>
    </disk>
    <disk type='file' device='cdrom'>
      <driver name='qemu' type='raw'/>
      <target dev='sda' bus='sata'/>
      <readonly/>
    </disk>
    <hostdev mode='subsystem' type='pci' managed='yes'>
      <source>
        <address domain='0x0000' bus='0x02' slot='0x00' function='0x0'/>
      </source>
    </hostdev>
  </devices>
</domain>
"#;

    #[test]
    fn attach_and_detach_keep_existing_volume_and_hostdev() {
        let attached = attach_disk(
            GUEST,
            "/var/lib/veyron/extra.qcow2",
            DiskFormat::Qcow2,
            StorageControllerKind::Virtio,
        )
        .unwrap();
        assert!(attached.contains("/var/lib/veyron/demo.qcow2"));
        assert!(attached.contains("/var/lib/veyron/extra.qcow2"));
        assert!(attached.contains("dev='vdb'"));
        assert!(attached.contains("bus='0x02'"));
        assert!(attached.contains("veyron:assignment"));

        let (detached, path) = detach_disk(&attached, "vdb").unwrap();
        assert_eq!(path, "/var/lib/veyron/extra.qcow2");
        assert!(detached.contains("/var/lib/veyron/demo.qcow2"));
        assert!(!detached.contains("/var/lib/veyron/extra.qcow2"));
        assert!(detach_disk(GUEST, "vda").is_err());
    }

    #[test]
    fn virtual_nvme_attach_uses_emulated_controller_and_stable_namespace_targets() {
        let first = attach_disk(
            GUEST,
            "/var/lib/veyron/nvme-one.qcow2",
            DiskFormat::Qcow2,
            StorageControllerKind::Nvme,
        )
        .unwrap();
        let second = attach_disk(
            &first,
            "/var/lib/veyron/nvme-two.qcow2",
            DiskFormat::Raw,
            StorageControllerKind::Nvme,
        )
        .unwrap();
        assert!(second.contains("source file='/var/lib/veyron/demo.qcow2'"));
        assert!(second.contains("target dev='vda' bus='virtio'"));
        assert!(second.contains("target dev='nvme0n1' bus='nvme'"));
        assert!(second.contains("target dev='nvme0n2' bus='nvme'"));
        assert!(second.contains("<controller type='nvme' index='0'>"));
        assert!(second.contains("<serial>VY111111111111111111</serial>"));
        assert!(second.contains("bus='0x02'"));

        let (detached, path) = detach_disk(&second, "nvme0n2").unwrap();
        assert_eq!(path, "/var/lib/veyron/nvme-two.qcow2");
        assert!(detached.contains("/var/lib/veyron/demo.qcow2"));
        assert!(detached.contains("/var/lib/veyron/nvme-one.qcow2"));
        assert!(!detached.contains("/var/lib/veyron/nvme-two.qcow2"));
    }

    #[test]
    fn virtual_nvme_refuses_non_q35_and_physical_block_devices() {
        let i440fx = GUEST.replace("machine='q35'", "machine='pc'");
        assert!(attach_disk(
            &i440fx,
            "/var/lib/veyron/nvme.qcow2",
            DiskFormat::Qcow2,
            StorageControllerKind::Nvme,
        )
        .is_err());
    }

    #[test]
    fn cdrom_iso_attach_and_eject_keep_the_drive() {
        let with_iso = attach_iso(GUEST, "sda", "/tmp/install.iso").unwrap();
        assert!(with_iso.contains("/tmp/install.iso"));
        assert!(with_iso.contains("device='cdrom'"));
        let ejected = detach_iso(&with_iso, "sda").unwrap();
        assert!(!ejected.contains("/tmp/install.iso"));
        assert!(ejected.contains("device='cdrom'"));
        let extra = add_cdrom(GUEST, StorageControllerKind::Sata).unwrap();
        assert!(extra.contains("dev='sdb'"));
        let removed = remove_cdrom(&extra, "sdb").unwrap();
        assert!(!removed.contains("dev='sdb'"));
    }

    #[test]
    fn ide_is_refused_on_q35() {
        let error = attach_disk(
            GUEST,
            "/var/lib/veyron/ide.raw",
            DiskFormat::Raw,
            StorageControllerKind::Ide,
        )
        .unwrap_err();
        assert!(matches!(error, Error::InvalidConfig(_)));
    }
}
