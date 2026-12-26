//! GPU assignment in domain XML.
//!
//! Devices are added with `managed='no'`. libvirt then refuses to start the
//! machine while a host driver still owns the GPU, and never detaches it.

use std::hash::{DefaultHasher, Hash, Hasher};

use veyron_core::error::{Error, Result};
use veyron_core::gpu::device::GpuRole;
use veyron_core::gpu::passthrough::{AssignedPciDevice, AssignmentMode};
use veyron_core::ids::PciAddress;

use crate::domain_xml::VEYRON_NS;
use crate::settings_xml::{
    attr_of, elements, first_element, insert_before_close, insert_into_devices,
};
use crate::xml::parse_hostdev_source;

const PERMANENT: &str = "permanent-passthrough";
const RUNTIME: &str = "dynamic-handoff";

/// Modes that Veyron writes itself.
fn is_own_mode(xml: &str) -> bool {
    matches!(stored_mode(xml).as_deref(), Some(PERMANENT | RUNTIME))
}

/// A changed definition and the parts that differ.
#[derive(Debug, PartialEq, Eq)]
pub struct GpuEdit {
    pub xml: String,
    pub added: String,
    pub removed: String,
}

/// Identify a definition without keeping it, because it may hold passwords.
pub fn fingerprint(xml: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    xml.hash(&mut hasher);
    hasher.finish()
}

pub fn role(xml: &str) -> GpuRole {
    match stored_mode(xml).as_deref() {
        Some(RUNTIME) => GpuRole::DynamicHandoff,
        Some(PERMANENT) => GpuRole::PermanentPassthrough,
        _ if !pci_hostdevs(xml).is_empty() => GpuRole::PermanentPassthrough,
        _ => GpuRole::Emulated,
    }
}

/// Veyron saved the devices that are in the definition.
pub fn saved_by_veyron(xml: &str) -> bool {
    let noted = noted_devices(xml);
    is_own_mode(xml)
        && pci_hostdevs(xml).iter().all(|block| {
            parse_hostdev_source(block).is_some_and(|address| noted.contains(&address))
        })
}

/// Host PCI devices in the definition, and those that are only noted.
pub fn assigned_devices(xml: &str) -> Vec<AssignedPciDevice> {
    let mut devices: Vec<AssignedPciDevice> = pci_hostdevs(xml)
        .into_iter()
        .filter_map(|block| {
            Some(AssignedPciDevice {
                address: parse_hostdev_source(block)?,
                in_definition: true,
                managed: attr_of(block, "managed").as_deref() == Some("yes"),
            })
        })
        .collect();
    for address in noted_devices(xml) {
        if !devices.iter().any(|device| device.address == address) {
            devices.push(AssignedPciDevice {
                address,
                in_definition: false,
                managed: false,
            });
        }
    }
    devices
}

/// The definition has exactly these devices, each once, and libvirt never
/// detaches them.
fn has_exactly(xml: &str, functions: &[PciAddress]) -> bool {
    pci_hostdevs(xml).len() == functions.len() && verify(xml, functions).is_ok()
}

/// Add every function of a GPU. If the definition has exactly these already, only
/// the note changes, and only from another kind of assignment to runtime
/// switching. Nothing is ever added a second time.
pub fn assign(xml: &str, functions: &[PciAddress], mode: AssignmentMode) -> Result<GpuEdit> {
    if functions.is_empty() {
        return Err(Error::InvalidConfig(
            "a GPU assignment needs at least one PCI function".into(),
        ));
    }
    if mode == AssignmentMode::Runtime
        && role(xml) != GpuRole::DynamicHandoff
        && has_exactly(xml, functions)
    {
        let (updated, old_note, new_note) = set_note(xml, RUNTIME, functions)?;
        return Ok(GpuEdit {
            xml: updated,
            added: new_note,
            removed: old_note,
        });
    }
    if !pci_hostdevs(xml).is_empty() || role(xml) == GpuRole::DynamicHandoff {
        return Err(Error::AlreadyExists(
            "this virtual machine already has host PCI devices or a dynamic GPU".into(),
        ));
    }
    let mut added = String::new();
    let placement = if is_q35(xml) {
        let (bus, controller) = root_port(xml)?;
        added.push_str(&controller);
        Some(bus)
    } else {
        None
    };
    // Function 0 has to exist for the guest to find the others.
    let keep_numbers = functions[0].function == 0
        && functions.iter().all(|item| {
            (item.domain, item.bus, item.slot)
                == (functions[0].domain, functions[0].bus, functions[0].slot)
        });
    for (index, function) in functions.iter().enumerate() {
        let number = if keep_numbers {
            usize::from(function.function)
        } else {
            index
        };
        let guest = placement.map_or_else(String::new, |bus| {
            let multifunction = if number == 0 && functions.len() > 1 {
                " multifunction='on'"
            } else {
                ""
            };
            format!(
                "      <address type='pci' domain='0x0000' bus='0x{bus:02x}' slot='0x00' function='0x{number:x}'{multifunction}/>\n"
            )
        });
        added.push_str(&format!(
            "    <hostdev mode='subsystem' type='pci' managed='no'>\n      <source>\n        <address domain='0x{:04x}' bus='0x{:02x}' slot='0x{:02x}' function='0x{:x}'/>\n      </source>\n{guest}    </hostdev>\n",
            function.domain, function.bus, function.slot, function.function
        ));
    }
    let devices = first_element(xml, "devices").ok_or_else(missing_devices)?;
    let updated = xml.replacen(devices, &insert_into_devices(devices, &added)?, 1);
    let (updated, old_note, new_note) = set_note(
        &updated,
        match mode {
            AssignmentMode::Permanent => PERMANENT,
            AssignmentMode::Runtime => RUNTIME,
        },
        functions,
    )?;
    Ok(GpuEdit {
        xml: updated,
        added: format!("{new_note}\n{added}"),
        removed: old_note,
    })
}

/// Remove a GPU that Veyron assigned. Other devices are never touched.
pub fn remove(xml: &str) -> Result<GpuEdit> {
    if !saved_by_veyron(xml) {
        return Err(Error::GpuRefused(
            "this GPU assignment was not saved by Veyron, so Veyron does not change it".into(),
        ));
    }
    let mut updated = xml.to_string();
    let mut removed = String::new();
    for block in pci_hostdevs(xml) {
        updated = cut(&updated, block);
        removed.push_str(&format!("    {block}\n"));
    }
    let (updated, old_note, new_note) = set_note(&updated, "emulated", &[])?;
    Ok(GpuEdit {
        xml: updated,
        added: new_note,
        removed: format!("{old_note}\n{removed}"),
    })
}

/// Make sure the saved definition has exactly the requested devices.
pub fn verify(xml: &str, expected: &[PciAddress]) -> Result<()> {
    let devices = assigned_devices(xml);
    let matches = devices.len() == expected.len()
        && devices.iter().all(|device| {
            device.in_definition && !device.managed && expected.contains(&device.address)
        });
    if matches {
        Ok(())
    } else {
        Err(Error::Hypervisor(
            "libvirt did not save the GPU assignment as requested".into(),
        ))
    }
}

/// A definition for another machine, without this machine's PCI devices.
pub fn without_host_pci(xml: &str) -> String {
    let mut updated = xml.to_string();
    for block in pci_hostdevs(xml) {
        updated = cut(&updated, block);
    }
    if is_own_mode(xml) {
        if let Ok((changed, _, _)) = set_note(&updated, "emulated", &[]) {
            updated = changed;
        }
    }
    updated
}

fn pci_hostdevs(xml: &str) -> Vec<&str> {
    elements(xml, "hostdev")
        .into_iter()
        .filter(|block| attr_of(block, "type").as_deref() == Some("pci"))
        .collect()
}

fn note(xml: &str) -> Option<&str> {
    first_element(first_element(xml, "veyron:assignment")?, "gpu")
}

fn stored_mode(xml: &str) -> Option<String> {
    attr_of(note(xml)?, "mode")
}

fn noted_devices(xml: &str) -> Vec<PciAddress> {
    note(xml)
        .map(|block| elements(block, "device"))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|device| {
            let text = device.split('>').nth(1)?.split('<').next()?;
            PciAddress::parse(text).ok()
        })
        .collect()
}

/// Store the assignment in the metadata. Returns the old and the new note.
fn set_note(xml: &str, mode: &str, devices: &[PciAddress]) -> Result<(String, String, String)> {
    let existing = note(xml);
    let adapter = existing
        .and_then(|block| attr_of(block, "adapter"))
        .unwrap_or_else(|| "virtio".into());
    let mut block = format!("<gpu mode='{mode}' adapter='{adapter}' binding='never'>\n");
    for device in devices {
        block.push_str(&format!("        <device>{device}</device>\n"));
    }
    block.push_str("      </gpu>");
    let old = existing.unwrap_or_default().to_string();
    let updated = if let Some(existing) = existing {
        xml.replacen(existing, &block, 1)
    } else {
        let assignment = format!(
            "    <veyron:assignment xmlns:veyron='{VEYRON_NS}'>\n      {block}\n    </veyron:assignment>\n"
        );
        if let Some(metadata) = first_element(xml, "metadata") {
            if !metadata.contains("</metadata>") {
                xml.replacen(
                    metadata,
                    &format!("<metadata>\n{assignment}  </metadata>"),
                    1,
                )
            } else {
                let changed = insert_before_close(metadata, "metadata", &assignment)?;
                xml.replacen(metadata, &changed, 1)
            }
        } else {
            let uuid = first_element(xml, "uuid").ok_or_else(|| {
                Error::InvalidConfig("the virtual machine definition has no UUID".into())
            })?;
            xml.replacen(
                uuid,
                &format!("{uuid}\n  <metadata>\n{assignment}  </metadata>"),
                1,
            )
        }
    };
    Ok((updated, old, block))
}

fn is_q35(xml: &str) -> bool {
    first_element(xml, "type")
        .and_then(|block| attr_of(block, "machine"))
        .is_some_and(|machine| machine.contains("q35"))
}

/// The guest bus for the GPU, and a new port if none can be spared.
fn root_port(xml: &str) -> Result<(u32, String)> {
    let controllers: Vec<(u32, bool)> = elements(xml, "controller")
        .into_iter()
        .filter(|block| attr_of(block, "type").as_deref() == Some("pci"))
        .filter_map(|block| {
            Some((
                attr_of(block, "index")?.parse().ok()?,
                attr_of(block, "model").as_deref() == Some("pcie-root-port"),
            ))
        })
        .collect();
    let used: Vec<u32> = elements(first_element(xml, "devices").unwrap_or_default(), "address")
        .into_iter()
        .filter(|block| attr_of(block, "type").as_deref() == Some("pci"))
        .filter_map(|block| {
            let bus = attr_of(block, "bus")?;
            u32::from_str_radix(bus.trim_start_matches("0x"), 16).ok()
        })
        .collect();
    let free: Vec<u32> = controllers
        .iter()
        .filter(|(index, port)| *port && !used.contains(index))
        .map(|(index, _)| *index)
        .collect();
    // Keep one port free, because live attachment needs it.
    if free.len() > 1 {
        return Ok((free[free.len() - 1], String::new()));
    }
    let index = controllers
        .iter()
        .map(|(index, _)| index + 1)
        .max()
        .unwrap_or(1);
    if index > 0xff {
        return Err(Error::InvalidConfig(
            "the virtual machine has no PCI Express port left".into(),
        ));
    }
    Ok((
        index,
        format!("    <controller type='pci' index='{index}' model='pcie-root-port'/>\n"),
    ))
}

/// Remove a block together with the rest of its line.
fn cut(xml: &str, block: &str) -> String {
    let Some(start) = xml.find(block) else {
        return xml.to_string();
    };
    let before = xml[..start].trim_end_matches([' ', '\t']);
    let after = &xml[start + block.len()..];
    format!("{before}{}", after.strip_prefix('\n').unwrap_or(after))
}

fn missing_devices() -> Error {
    Error::InvalidConfig("the virtual machine definition has no devices".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const Q35: &str = "<domain type='kvm'>
  <name>guest</name>
  <uuid>11111111-1111-1111-1111-111111111111</uuid>
  <os>
    <type arch='x86_64' machine='pc-q35-9.0'>hvm</type>
  </os>
  <devices>
    <controller type='pci' index='0' model='pcie-root'/>
    <controller type='pci' index='1' model='pcie-root-port'>
      <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x0'/>
    </controller>
    <controller type='pci' index='2' model='pcie-root-port'>
      <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x1'/>
    </controller>
    <interface type='user'>
      <address type='pci' domain='0x0000' bus='0x01' slot='0x00' function='0x0'/>
    </interface>
    <hostdev mode='subsystem' type='usb' managed='yes'>
      <source><vendor id='0x1'/></source>
    </hostdev>
  </devices>
</domain>
";

    fn gpu() -> Vec<PciAddress> {
        vec![PciAddress::new(0, 2, 0, 0), PciAddress::new(0, 2, 0, 1)]
    }

    #[test]
    fn a_gpu_is_added_without_letting_libvirt_detach_it() {
        let edit = assign(Q35, &gpu(), AssignmentMode::Permanent).unwrap();
        verify(&edit.xml, &gpu()).unwrap();
        assert!(saved_by_veyron(&edit.xml));
        assert_eq!(role(&edit.xml), GpuRole::PermanentPassthrough);
        assert_eq!(edit.xml.matches("type='pci' managed='no'").count(), 2);
        // Both functions in one slot of a new port. The last free one is kept.
        assert!(edit.added.contains("index='3' model='pcie-root-port'"));
        assert!(edit
            .added
            .contains("bus='0x03' slot='0x00' function='0x0' multifunction='on'"));
        assert!(edit
            .added
            .contains("bus='0x03' slot='0x00' function='0x1'/>"));
        assert!(edit.xml.contains("type='usb' managed='yes'"));
        assert!(edit.removed.is_empty());
        assert!(assign(&edit.xml, &gpu(), AssignmentMode::Permanent).is_err());
    }

    #[test]
    fn removing_a_gpu_restores_the_devices() {
        let assigned = assign(Q35, &gpu(), AssignmentMode::Permanent).unwrap().xml;
        let edit = remove(&assigned).unwrap();
        verify(&edit.xml, &[]).unwrap();
        assert_eq!(role(&edit.xml), GpuRole::Emulated);
        assert!(edit.xml.contains("type='usb' managed='yes'"));
        assert!(edit.removed.contains("0000:02:00.1"));
        assert!(edit.removed.contains("managed='no'"));
        // The port that became free is used again instead of adding another.
        let again = assign(&edit.xml, &gpu(), AssignmentMode::Permanent).unwrap();
        assert!(!again.added.contains("<controller"));
        assert!(again.added.contains("bus='0x03'"));
    }

    #[test]
    fn assignments_of_other_tools_are_left_alone() {
        let foreign = Q35.replace(
            "  </devices>",
            "    <hostdev mode='subsystem' type='pci' managed='yes'>
      <source>
        <address domain='0x0000' bus='0x02' slot='0x00' function='0x0'/>
      </source>
    </hostdev>
  </devices>",
        );
        let devices = assigned_devices(&foreign);
        assert!(devices[0].managed && devices[0].in_definition);
        assert!(!saved_by_veyron(&foreign));
        assert!(remove(&foreign).is_err());
        assert!(assign(&foreign, &gpu(), AssignmentMode::Permanent).is_err());
        // Also when a note claims less than the definition contains.
        let mixed = set_note(&foreign, PERMANENT, &[PciAddress::new(0, 9, 0, 0)])
            .unwrap()
            .0;
        assert!(!saved_by_veyron(&mixed));
        assert!(remove(&mixed).is_err());
    }

    fn hostdevs(xml: &str) -> Vec<String> {
        pci_hostdevs(xml).into_iter().map(String::from).collect()
    }

    #[test]
    fn an_existing_gpu_is_adopted_by_its_note_alone() {
        let permanent = assign(Q35, &gpu(), AssignmentMode::Permanent).unwrap().xml;
        // As libvirt writes it, and as another tool would.
        let quoted = permanent.replace(
            "<gpu mode='permanent-passthrough' adapter='virtio' binding='never'>",
            "<gpu mode=\"permanent-passthrough\" adapter=\"virtio\" binding=\"never\">",
        );
        assert_ne!(quoted, permanent);
        let note = first_element(&permanent, "metadata").unwrap();
        let unmarked = permanent.replace(note, "");
        assert!(!saved_by_veyron(&unmarked));
        for xml in [&permanent, &quoted, &unmarked] {
            let edit = assign(xml, &gpu(), AssignmentMode::Runtime).unwrap();
            assert_eq!(role(&edit.xml), GpuRole::DynamicHandoff);
            assert!(saved_by_veyron(&edit.xml));
            verify(&edit.xml, &gpu()).unwrap();
            assert_eq!(hostdevs(&edit.xml), hostdevs(xml));
            // Everything outside the metadata is the same, byte for byte.
            let outside = |xml: &str| match first_element(xml, "metadata") {
                Some(block) => cut(xml, block),
                None => xml.to_string(),
            };
            assert_eq!(
                outside(&edit.xml).split_whitespace().collect::<Vec<_>>(),
                outside(xml).split_whitespace().collect::<Vec<_>>()
            );
            assert!(!edit.added.contains("hostdev") && !edit.removed.contains("hostdev"));
            // Once is enough, and it does not go back this way.
            for mode in [AssignmentMode::Runtime, AssignmentMode::Permanent] {
                assert!(assign(&edit.xml, &gpu(), mode).is_err());
            }
        }
    }

    #[test]
    fn nothing_is_assigned_twice_or_adopted_in_part() {
        let assigned = assign(Q35, &gpu(), AssignmentMode::Permanent).unwrap().xml;
        let refused = |xml: &str, functions: &[PciAddress]| {
            assert!(assign(xml, functions, AssignmentMode::Runtime).is_err());
        };
        assert!(assign(&assigned, &gpu(), AssignmentMode::Permanent).is_err());
        // Half of the GPU, more than the GPU, and another GPU.
        refused(&assigned, &gpu()[..1]);
        refused(
            &assigned,
            &[gpu(), vec![PciAddress::new(0, 9, 0, 0)]].concat(),
        );
        refused(
            &assigned,
            &[PciAddress::new(0, 9, 0, 0), PciAddress::new(0, 9, 0, 1)],
        );
        // One function twice.
        let first = pci_hostdevs(&assigned)[0].to_string();
        refused(
            &assigned.replacen(&first, &format!("{first}\n    {first}"), 1),
            &gpu(),
        );
        // libvirt would take these from the host.
        refused(
            &assigned.replace("type='pci' managed='no'", "type='pci' managed='yes'"),
            &gpu(),
        );
    }

    #[test]
    fn an_earlier_request_is_completed_or_withdrawn() {
        let requested = set_note(Q35, PERMANENT, &gpu()).unwrap().0;
        assert!(!assigned_devices(&requested)[0].in_definition);
        assert!(verify(&requested, &gpu()).is_err());
        let edit = assign(&requested, &gpu(), AssignmentMode::Permanent).unwrap();
        verify(&edit.xml, &gpu()).unwrap();
        assert_eq!(edit.xml.matches("<gpu ").count(), 1);
        verify(&remove(&requested).unwrap().xml, &[]).unwrap();
    }

    #[test]
    fn functions_without_function_zero_and_old_chipsets_work() {
        let spread = [PciAddress::new(0, 3, 0, 0), PciAddress::new(0, 4, 0, 0)];
        let edit = assign(Q35, &spread, AssignmentMode::Permanent).unwrap();
        assert!(edit.added.contains("function='0x0' multifunction='on'"));
        assert!(edit.added.contains("slot='0x00' function='0x1'/>"));
        let old = Q35.replace("pc-q35-9.0", "pc-i440fx-9.0");
        let edit = assign(&old, &gpu(), AssignmentMode::Permanent).unwrap();
        assert!(!edit.added.contains("multifunction"));
        assert!(!edit.added.contains("<controller"));
        verify(&edit.xml, &gpu()).unwrap();
    }

    #[test]
    fn copies_do_not_inherit_the_gpu() {
        let assigned = assign(Q35, &gpu(), AssignmentMode::Permanent).unwrap().xml;
        let copy = without_host_pci(&assigned);
        verify(&copy, &[]).unwrap();
        assert!(copy.contains("type='usb'"));
        assert_eq!(without_host_pci(Q35), Q35);
    }
}
