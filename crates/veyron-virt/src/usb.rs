use std::fs;
use std::path::Path;

use veyron_core::error::{Error, Result};
use veyron_core::ids::VmId;
use veyron_core::usb::{
    display_usb_id, refuse_conflicting_usb_assignment, AssignedUsbDevice, HostUsbDevice,
    UsbAssignmentOwner, UsbSafety,
};
use virt::connect::Connect;
use virt::sys;

use crate::error::map_virt_error;

const USB_FLAGS: sys::virConnectListAllNodeDeviceFlags =
    sys::VIR_CONNECT_LIST_NODE_DEVICES_CAP_USB_DEV;
const DOMAIN_FLAGS: sys::virConnectListAllDomainsFlags =
    sys::VIR_CONNECT_LIST_DOMAINS_ACTIVE | sys::VIR_CONNECT_LIST_DOMAINS_INACTIVE;

/// Discover host USB devices. Host USB configuration is never modified.
pub fn list_host_usb_devices(conn: &Connect) -> Result<Vec<HostUsbDevice>> {
    match conn.list_all_node_devices(USB_FLAGS) {
        Ok(devices) => {
            let mut rows = Vec::new();
            for device in devices {
                let xml = device
                    .xml_desc(0)
                    .map_err(|err| map_virt_error(err, "read USB node device XML"))?;
                if let Some(parsed) = parse_nodedev_usb(&xml) {
                    rows.push(parsed);
                }
            }
            if rows.is_empty() {
                rows = list_sysfs_usb_devices()?;
            }
            sort_usb_devices(&mut rows);
            Ok(rows)
        }
        Err(err) => {
            let mapped = map_virt_error(err, "list host USB devices");
            match mapped {
                Error::PermissionDenied(_) => Err(mapped),
                _ => list_sysfs_usb_devices().map_err(|_| mapped),
            }
        }
    }
}

pub fn usb_assignment_owners(conn: &Connect) -> Result<Vec<UsbAssignmentOwner>> {
    let domains = conn
        .list_all_domains(DOMAIN_FLAGS)
        .map_err(|err| map_virt_error(err, "list domains for USB assignment"))?;
    let mut owners = Vec::new();
    for domain in domains {
        let name = domain
            .name()
            .map_err(|err| map_virt_error(err, "read domain name"))?;
        let uuid = domain.uuid_string().unwrap_or_else(|_| name.clone());
        let xml = domain
            .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
            .or_else(|_| domain.xml_desc(0))
            .map_err(|err| map_virt_error(err, "read domain XML for USB assignment"))?;
        for device in parse_assigned_usb(&xml) {
            owners.push(UsbAssignmentOwner {
                vm_id: VmId::new(uuid.clone()),
                vm_name: name.clone(),
                device,
            });
        }
    }
    Ok(owners)
}

pub fn validate_usb_conflicts(
    conn: &Connect,
    vm_id: &VmId,
    devices: &[AssignedUsbDevice],
) -> Result<()> {
    let owners = usb_assignment_owners(conn)?;
    for device in devices {
        refuse_conflicting_usb_assignment(vm_id, device, &owners)?;
    }
    Ok(())
}

pub fn enrich_assigned_usb(devices: &mut [AssignedUsbDevice], host: &[HostUsbDevice]) {
    for device in devices.iter_mut() {
        if let Some(found) = host
            .iter()
            .find(|item| item.identity().matches(&device.identity()))
        {
            if device.manufacturer.trim().is_empty() {
                device.manufacturer = found.manufacturer.clone();
            }
            if device.product.trim().is_empty() {
                device.product = found.product.clone();
            }
        }
    }
}

pub fn parse_nodedev_usb(xml: &str) -> Option<HostUsbDevice> {
    if !xml.contains("usb_device") && !xml.contains("capability type='usb_device'") {
        return None;
    }
    let name = inner_text(xml, "name").unwrap_or_default();
    if name.contains(':') {
        return None;
    }
    let capability = first_capability(xml, "usb_device").unwrap_or(xml);
    let sysfs_path = inner_text(xml, "path");
    let vendor_block = first_element(capability, "vendor").unwrap_or("");
    let product_block = first_element(capability, "product").unwrap_or("");
    let vendor_id = attr_of(vendor_block, "id").unwrap_or_default();
    let product_id = attr_of(product_block, "id").unwrap_or_default();
    if vendor_id.is_empty() || product_id.is_empty() {
        return None;
    }
    Some(HostUsbDevice {
        name,
        vendor_id: display_usb_id(&vendor_id),
        product_id: display_usb_id(&product_id),
        manufacturer: inner_of(vendor_block).unwrap_or_default(),
        product: inner_of(product_block).unwrap_or_default(),
        bus: inner_text(capability, "bus").unwrap_or_default(),
        device: inner_text(capability, "device").unwrap_or_default(),
        connected: true,
        safety: sysfs_path
            .as_deref()
            .map(Path::new)
            .map(classify_sysfs_usb)
            .unwrap_or(UsbSafety::Unknown),
    })
}

pub fn parse_assigned_usb(xml: &str) -> Vec<AssignedUsbDevice> {
    elements(xml, "hostdev")
        .into_iter()
        .filter(|block| attr_of(block, "type").as_deref() == Some("usb"))
        .filter_map(parse_usb_hostdev)
        .collect()
}

fn parse_usb_hostdev(block: &str) -> Option<AssignedUsbDevice> {
    let source = first_element(block, "source")?;
    let vendor = first_element(source, "vendor")
        .and_then(|item| attr_of(item, "id"))
        .unwrap_or_default();
    let product = first_element(source, "product")
        .and_then(|item| attr_of(item, "id"))
        .unwrap_or_default();
    if vendor.is_empty() || product.is_empty() {
        return None;
    }
    let address = first_element(source, "address");
    Some(AssignedUsbDevice {
        vendor_id: display_usb_id(&vendor),
        product_id: display_usb_id(&product),
        bus: address
            .and_then(|item| attr_of(item, "bus"))
            .unwrap_or_default(),
        device: address
            .and_then(|item| attr_of(item, "device"))
            .unwrap_or_default(),
        manufacturer: String::new(),
        product: String::new(),
    })
}

fn list_sysfs_usb_devices() -> Result<Vec<HostUsbDevice>> {
    let dir = Path::new("/sys/bus/usb/devices");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    let entries = fs::read_dir(dir)
        .map_err(|err| Error::Hypervisor(format!("could not inspect host USB devices: {err}")))?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            Error::Hypervisor(format!("could not inspect host USB devices: {err}"))
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(':') || name.starts_with("usb") {
            continue;
        }
        let path = entry.path();
        let Some(vendor_id) = read_sysfs(&path.join("idVendor")) else {
            continue;
        };
        let Some(product_id) = read_sysfs(&path.join("idProduct")) else {
            continue;
        };
        rows.push(HostUsbDevice {
            name: format!("usb_{name}"),
            vendor_id: display_usb_id(&vendor_id),
            product_id: display_usb_id(&product_id),
            manufacturer: read_sysfs(&path.join("manufacturer")).unwrap_or_default(),
            product: read_sysfs(&path.join("product")).unwrap_or_default(),
            bus: read_sysfs(&path.join("busnum")).unwrap_or_default(),
            device: read_sysfs(&path.join("devnum")).unwrap_or_default(),
            connected: true,
            safety: classify_sysfs_usb(&path),
        });
    }
    sort_usb_devices(&mut rows);
    Ok(rows)
}

fn classify_sysfs_usb(path: &Path) -> UsbSafety {
    let mut classes = Vec::new();
    if let Some(class) = read_sysfs(&path.join("bDeviceClass")) {
        classes.push(class);
    }
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.contains(':') {
                if let Some(class) = read_sysfs(&entry.path().join("bInterfaceClass")) {
                    classes.push(class);
                }
            }
        }
    }
    classify_usb_classes(&classes)
}

fn classify_usb_classes(classes: &[String]) -> UsbSafety {
    if classes.is_empty() {
        return UsbSafety::Unknown;
    }
    if classes.iter().any(|class| {
        matches!(
            class.to_ascii_lowercase().as_str(),
            "03" | "08" | "09" | "02" | "0a" | "e0"
        )
    }) {
        UsbSafety::HostCritical
    } else {
        UsbSafety::Safe
    }
}

fn sort_usb_devices(rows: &mut [HostUsbDevice]) {
    rows.sort_by(|left, right| {
        left.bus
            .cmp(&right.bus)
            .then(left.device.cmp(&right.device))
            .then(left.vendor_id.cmp(&right.vendor_id))
    });
}

fn read_sysfs(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn first_capability<'a>(xml: &'a str, kind: &str) -> Option<&'a str> {
    elements(xml, "capability")
        .into_iter()
        .find(|block| attr_of(block, "type").as_deref() == Some(kind))
}

fn inner_text(xml: &str, tag: &str) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    const NODEDEV: &str = r#"
<device>
  <name>usb_3_4</name>
  <path>/sys/devices/pci0000:00/usb3/3-10</path>
  <capability type='usb_device'>
    <bus>3</bus>
    <device>4</device>
    <vendor id='0x04d9'>E-Signal/A-One</vendor>
    <product id='0xa2d0'>USB Gaming Mouse</product>
  </capability>
</device>
"#;

    const DOMAIN: &str = r#"
<domain>
  <devices>
    <hostdev mode='subsystem' type='usb' managed='yes'>
      <source>
        <vendor id='0x04d9'/>
        <product id='0xa2d0'/>
        <address bus='3' device='4'/>
      </source>
    </hostdev>
    <hostdev mode='subsystem' type='pci' managed='yes'>
      <source>
        <address domain='0x0000' bus='0x02' slot='0x00' function='0x0'/>
      </source>
    </hostdev>
  </devices>
</domain>
"#;

    #[test]
    fn nodedev_xml_exposes_usb_identity() {
        let device = parse_nodedev_usb(NODEDEV).expect("usb device");
        assert_eq!(device.vendor_id, "0x04d9");
        assert_eq!(device.product_id, "0xa2d0");
        assert_eq!(device.manufacturer, "E-Signal/A-One");
        assert_eq!(device.product, "USB Gaming Mouse");
        assert_eq!(device.bus, "3");
        assert_eq!(device.device, "4");
        assert!(device.connected);
    }

    #[test]
    fn assigned_usb_ignores_pci_host_devices() {
        let devices = parse_assigned_usb(DOMAIN);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].vendor_id, "0x04d9");
        assert_eq!(devices[0].bus, "3");
        assert_eq!(devices[0].device, "4");
    }

    #[test]
    fn usb_interface_nodes_are_ignored() {
        let xml = NODEDEV
            .replace("usb_3_4", "usb_3_4_1_0")
            .replace("usb_device", "usb_interface");
        assert!(parse_nodedev_usb(&xml).is_none());
    }

    #[test]
    fn usb_classification_blocks_host_critical_and_unknown_classes() {
        assert_eq!(
            classify_usb_classes(&["03".into()]),
            UsbSafety::HostCritical
        );
        assert_eq!(
            classify_usb_classes(&["00".into(), "08".into()]),
            UsbSafety::HostCritical
        );
        assert_eq!(classify_usb_classes(&["ff".into()]), UsbSafety::Safe);
        assert_eq!(classify_usb_classes(&[]), UsbSafety::Unknown);
    }

    #[test]
    fn sysfs_usb_discovery_does_not_require_libvirt() {
        let devices = list_sysfs_usb_devices().expect("sysfs USB listing");
        for device in devices {
            assert!(!device.vendor_id.is_empty());
            assert!(!device.product_id.is_empty());
            assert!(device.connected);
        }
    }

    #[test]
    fn assigned_usb_names_are_filled_from_host_discovery() {
        let mut assigned = parse_assigned_usb(DOMAIN);
        let host = parse_nodedev_usb(NODEDEV).unwrap();
        enrich_assigned_usb(&mut assigned, &[host]);
        assert_eq!(assigned[0].manufacturer, "E-Signal/A-One");
        assert_eq!(assigned[0].product, "USB Gaming Mouse");
    }
}
