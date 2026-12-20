use veyron_core::error::{Error, Result};
use veyron_core::network::VmNicInfo;
use veyron_core::vm::config::{NetworkAttachment, NetworkModel};

use crate::domain_xml::escape;
use crate::xml::ParsedDomain;

/// Parse every interface attached to a domain.
pub fn parse_nics(xml: &str) -> Vec<VmNicInfo> {
    require_domain_xml(xml).ok();
    elements(xml, "interface")
        .into_iter()
        .enumerate()
        .map(|(index, block)| parse_nic(index, block))
        .collect()
}

/// Attach an additional interface to inactive domain XML.
pub fn attach_nic(
    xml: &str,
    attachment: NetworkAttachment,
    source: &str,
    model: NetworkModel,
    mac_address: &str,
    session: bool,
) -> Result<String> {
    require_domain_xml(xml)?;
    require_unique_mac(xml, mac_address, None)?;
    let mut devices = devices_block(xml)?;
    let block = render_interface(attachment, source, model, mac_address, session)?;
    devices = insert_into_devices(&devices, &block)?;
    let updated = replace_devices(xml, &devices)?;
    preserve_nic_edit(xml, &updated)?;
    Ok(updated)
}

/// Detach an interface by index. Disks and host devices stay unchanged.
pub fn detach_nic(xml: &str, index: usize) -> Result<String> {
    require_domain_xml(xml)?;
    let devices = devices_block(xml)?;
    let nics = elements(&devices, "interface");
    let block = nics.get(index).copied().ok_or_else(|| {
        Error::NotFound(format!(
            "network interface {index} is not attached to this virtual machine"
        ))
    })?;
    let devices = devices.replacen(block, "", 1);
    let updated = replace_devices(xml, &devices)?;
    preserve_nic_edit(xml, &updated)?;
    Ok(updated)
}

/// Replace one interface while keeping its position.
pub fn update_nic(
    xml: &str,
    index: usize,
    attachment: NetworkAttachment,
    source: &str,
    model: NetworkModel,
    mac_address: &str,
    session: bool,
) -> Result<String> {
    require_domain_xml(xml)?;
    require_unique_mac(xml, mac_address, Some(index))?;
    let devices = devices_block(xml)?;
    let nics = elements(&devices, "interface");
    let block = nics.get(index).copied().ok_or_else(|| {
        Error::NotFound(format!(
            "network interface {index} is not attached to this virtual machine"
        ))
    })?;
    let replacement = render_interface(attachment, source, model, mac_address, session)?;
    let devices = devices.replacen(block, replacement.trim_end(), 1);
    let updated = replace_devices(xml, &devices)?;
    preserve_nic_edit(xml, &updated)?;
    Ok(updated)
}

/// Replace the full interface list after a reviewed edit.
pub fn apply_nics(xml: &str, nics: &[VmNicInfo], session: bool) -> Result<String> {
    require_domain_xml(xml)?;
    let mut seen = Vec::new();
    for nic in nics {
        if !nic.mac_address.trim().is_empty() {
            if seen.iter().any(|mac| mac == nic.mac_address.trim()) {
                return Err(Error::InvalidConfig(
                    "network interfaces on one virtual machine must use unique MAC addresses"
                        .into(),
                ));
            }
            seen.push(nic.mac_address.trim().to_string());
        }
    }
    let mut devices = devices_block(xml)?;
    let existing: Vec<String> = elements(&devices, "interface")
        .into_iter()
        .map(ToString::to_string)
        .collect();
    for block in existing {
        devices = devices.replacen(&block, "", 1);
    }
    for nic in nics {
        let block = render_interface(
            nic.attachment,
            &nic.source,
            nic.model,
            &nic.mac_address,
            session,
        )?;
        devices = insert_into_devices(&devices, &block)?;
    }
    let updated = replace_devices(xml, &devices)?;
    preserve_nic_edit(xml, &updated)?;
    Ok(updated)
}

fn parse_nic(index: usize, block: &str) -> VmNicInfo {
    let kind = attr_of(block, "type").unwrap_or_default();
    let source = first_element(block, "source")
        .and_then(|source| {
            attr_of(source, "network")
                .or_else(|| attr_of(source, "bridge"))
                .or_else(|| attr_of(source, "dev"))
        })
        .unwrap_or_default();
    let attachment = match kind.as_str() {
        "bridge" => NetworkAttachment::Bridged,
        "direct" => NetworkAttachment::Macvtap,
        "user" => NetworkAttachment::Isolated,
        "network" if source == "default" || source.is_empty() => NetworkAttachment::Nat,
        "network" => NetworkAttachment::HostOnly,
        _ => NetworkAttachment::Nat,
    };
    let model = first_element(block, "model")
        .and_then(|model| attr_of(model, "type"))
        .map(|model| match model.as_str() {
            "e1000" | "e1000e" => NetworkModel::E1000,
            "rtl8139" => NetworkModel::Rtl8139,
            _ => NetworkModel::Virtio,
        })
        .unwrap_or(NetworkModel::Virtio);
    let mac_address = first_element(block, "mac")
        .and_then(|mac| attr_of(mac, "address"))
        .unwrap_or_default();
    VmNicInfo {
        index,
        mac_address,
        model,
        attachment,
        source,
    }
}

fn render_interface(
    attachment: NetworkAttachment,
    source: &str,
    model: NetworkModel,
    mac_address: &str,
    session: bool,
) -> Result<String> {
    let model = match model {
        NetworkModel::Virtio => "virtio",
        NetworkModel::E1000 => "e1000",
        NetworkModel::Rtl8139 => "rtl8139",
    };
    let mac = if mac_address.trim().is_empty() {
        String::new()
    } else {
        format!("      <mac address='{}'/>\n", escape(mac_address.trim()))
    };
    let xml = match attachment {
        NetworkAttachment::Isolated if source.trim().is_empty() => {
            format!("    <interface type='user'>\n{mac}      <model type='{model}'/>\n    </interface>\n")
        }
        NetworkAttachment::Isolated => format!(
            "    <interface type='network'>\n{mac}      <source network='{}'/>\n      <model type='{model}'/>\n    </interface>\n",
            escape(source.trim())
        ),
        NetworkAttachment::Bridged | NetworkAttachment::Macvtap => format!(
            "    <interface type='bridge'>\n{mac}      <source bridge='{}'/>\n      <model type='{model}'/>\n    </interface>\n",
            escape(source.trim())
        ),
        NetworkAttachment::HostOnly | NetworkAttachment::Nat if !source.trim().is_empty() => format!(
            "    <interface type='network'>\n{mac}      <source network='{}'/>\n      <model type='{model}'/>\n    </interface>\n",
            escape(source.trim())
        ),
        NetworkAttachment::Nat if session => {
            format!("    <interface type='user'>\n{mac}      <model type='{model}'/>\n    </interface>\n")
        }
        NetworkAttachment::Nat | NetworkAttachment::HostOnly => format!(
            "    <interface type='network'>\n{mac}      <source network='default'/>\n      <model type='{model}'/>\n    </interface>\n"
        ),
    };
    Ok(xml)
}

fn require_unique_mac(xml: &str, mac: &str, skip: Option<usize>) -> Result<()> {
    if mac.trim().is_empty() {
        return Ok(());
    }
    for nic in parse_nics(xml) {
        if Some(nic.index) == skip {
            continue;
        }
        if nic.mac_address.eq_ignore_ascii_case(mac.trim()) {
            return Err(Error::AlreadyExists(format!(
                "MAC address {mac} is already used by this virtual machine"
            )));
        }
    }
    Ok(())
}

pub fn preserve_nic_edit(original: &str, updated: &str) -> Result<()> {
    if child_text(original, "uuid") != child_text(updated, "uuid") {
        return Err(preservation_error("the domain UUID changed"));
    }
    if child_text(original, "name") != child_text(updated, "name") {
        return Err(preservation_error("the domain name changed"));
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
        if let Some(source) = first_element(disk, "source") {
            if !updated.contains(source) {
                return Err(preservation_error(
                    "an existing disk volume path would change",
                ));
            }
        }
        if let Some(target) = first_element(disk, "target") {
            if !updated.contains(target) {
                return Err(preservation_error(
                    "an existing disk target identity would change",
                ));
            }
        }
    }
    let original_disks = ParsedDomain::parse(original).disks;
    let updated_disks = ParsedDomain::parse(updated).disks;
    if original_disks.len() != updated_disks.len() {
        return Err(preservation_error("disk identities would change"));
    }
    for (left, right) in original_disks.iter().zip(updated_disks.iter()) {
        if left.path != right.path || left.target != right.target {
            return Err(preservation_error("disk identities would change"));
        }
    }
    Ok(())
}

fn require_domain_xml(xml: &str) -> Result<()> {
    if !xml.contains("<domain") || !xml.contains("<devices") {
        return Err(Error::InvalidConfig(
            "domain XML is incomplete, so network interfaces cannot be edited safely".into(),
        ));
    }
    Ok(())
}

fn devices_block(xml: &str) -> Result<String> {
    first_element(xml, "devices")
        .map(ToString::to_string)
        .ok_or_else(|| Error::InvalidConfig("domain XML is missing a devices section".into()))
}

fn replace_devices(xml: &str, devices: &str) -> Result<String> {
    let current = devices_block(xml)?;
    Ok(xml.replacen(&current, devices, 1))
}

fn insert_into_devices(devices: &str, block: &str) -> Result<String> {
    let close = devices
        .rfind("</devices>")
        .ok_or_else(|| Error::InvalidConfig("domain XML is missing a devices section".into()))?;
    let mut updated = String::from(&devices[..close]);
    if !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(block);
    updated.push_str(&devices[close..]);
    Ok(updated)
}

fn preservation_error(reason: &str) -> Error {
    Error::InvalidConfig(format!("refusing network interface edit because {reason}"))
}

fn child_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let start = xml.find(&open)?;
    let after = &xml[start..];
    let gt = after.find('>')?;
    if after.as_bytes().get(gt.saturating_sub(1)) == Some(&b'/') {
        return Some(String::new());
    }
    let rest = &after[gt + 1..];
    let close = format!("</{tag}>");
    let end = rest.find(&close)?;
    Some(rest[..end].trim().to_string())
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

fn attr_of(block: &str, attr: &str) -> Option<String> {
    for quote in ['\'', '"'] {
        let needle = format!("{attr}={quote}");
        if let Some(start) = block.find(&needle) {
            let rest = &block[start + needle.len()..];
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

    const GUEST: &str = r#"
<domain type='kvm'>
  <name>demo</name>
  <uuid>11111111-1111-1111-1111-111111111111</uuid>
  <metadata>
    <veyron:assignment xmlns:veyron='https://veyron.local/ns/assignment/1.0'>keep</veyron:assignment>
  </metadata>
  <devices>
    <disk type='file' device='disk'>
      <source file='/var/lib/libvirt/images/demo.qcow2'/>
      <target dev='vda' bus='virtio'/>
    </disk>
    <interface type='network'>
      <mac address='52:54:00:11:22:33'/>
      <source network='default'/>
      <model type='virtio'/>
    </interface>
    <hostdev mode='subsystem' type='pci' managed='yes'>
      <source>
        <address domain='0x0000' bus='0x02' slot='0x00' function='0x0'/>
      </source>
    </hostdev>
  </devices>
</domain>
"#;

    #[test]
    fn parse_reports_every_interface() {
        let nics = parse_nics(GUEST);
        assert_eq!(nics.len(), 1);
        assert_eq!(nics[0].mac_address, "52:54:00:11:22:33");
        assert_eq!(nics[0].source, "default");
    }

    #[test]
    fn attach_second_interface_preserves_disk_and_hostdev() {
        let updated = attach_nic(
            GUEST,
            NetworkAttachment::Isolated,
            "",
            NetworkModel::E1000,
            "52:54:00:aa:bb:cc",
            false,
        )
        .unwrap();
        let nics = parse_nics(&updated);
        assert_eq!(nics.len(), 2);
        assert_eq!(nics[1].model, NetworkModel::E1000);
        assert!(updated.contains("/var/lib/libvirt/images/demo.qcow2"));
        assert!(updated.contains("hostdev"));
        assert!(updated.contains("veyron:assignment"));
        preserve_nic_edit(GUEST, &updated).unwrap();
    }

    #[test]
    fn update_and_detach_keep_remaining_identity() {
        let updated = update_nic(
            GUEST,
            0,
            NetworkAttachment::Bridged,
            "br0",
            NetworkModel::Rtl8139,
            "52:54:00:11:22:33",
            false,
        )
        .unwrap();
        let nics = parse_nics(&updated);
        assert_eq!(nics[0].attachment, NetworkAttachment::Bridged);
        assert_eq!(nics[0].source, "br0");
        let with_second = attach_nic(
            &updated,
            NetworkAttachment::Nat,
            "default",
            NetworkModel::Virtio,
            "",
            false,
        )
        .unwrap();
        let detached = detach_nic(&with_second, 1).unwrap();
        assert_eq!(parse_nics(&detached).len(), 1);
        preserve_nic_edit(GUEST, &detached).unwrap();
    }

    #[test]
    fn apply_nics_supports_multiple_interfaces() {
        let nics = vec![
            VmNicInfo {
                index: 0,
                mac_address: "52:54:00:11:22:33".into(),
                model: NetworkModel::Virtio,
                attachment: NetworkAttachment::Nat,
                source: "default".into(),
            },
            VmNicInfo {
                index: 1,
                mac_address: "52:54:00:44:55:66".into(),
                model: NetworkModel::E1000,
                attachment: NetworkAttachment::Isolated,
                source: String::new(),
            },
        ];
        let updated = apply_nics(GUEST, &nics, false).unwrap();
        assert_eq!(parse_nics(&updated).len(), 2);
        assert!(updated.contains("/var/lib/libvirt/images/demo.qcow2"));
        assert!(updated.contains("hostdev"));
    }

    #[test]
    fn duplicate_mac_is_refused() {
        let err = attach_nic(
            GUEST,
            NetworkAttachment::Isolated,
            "",
            NetworkModel::Virtio,
            "52:54:00:11:22:33",
            false,
        )
        .unwrap_err();
        assert!(matches!(err, Error::AlreadyExists(_)));
    }
}
