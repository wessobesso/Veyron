use veyron_core::gpu::assignment::GpuAssignment;
use veyron_core::gpu::device::GpuRole;
use veyron_core::ids::{PciAddress, VmId};
use veyron_core::vm::config::{
    Chipset, CpuConfig, DiskConfig, DiskFormat, DisplayChannel, FirmwareKind, MemoryConfig,
    NetworkAttachment, NetworkConfig, NetworkModel, StorageControllerKind, UsbController, VmConfig,
};
use veyron_core::vm::state::{VmDetails, VmPowerState};

/// Read-only parse of a libvirt domain XML document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDomain {
    pub name: String,
    pub uuid: String,
    pub title: String,
    pub description: String,
    pub memory_mib: u32,
    pub vcpus: u32,
    pub os_type: String,
    pub firmware: FirmwareKind,
    pub chipset: Chipset,
    pub disks: Vec<DiskSummary>,
    pub networks: Vec<NetworkSummary>,
    pub display: DisplayChannel,
    pub video: String,
    pub audio: String,
    pub usb: UsbController,
    pub tpm: bool,
    pub guest_sleep: bool,
    pub host_pci_devices: Vec<PciAddress>,
    /// The definition contains host PCI devices. Otherwise they are only noted.
    pub has_pci_hostdev: bool,
    pub gpu_mode: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskSummary {
    pub path: String,
    pub device: String,
    pub target: String,
    pub bus: String,
    pub format: DiskFormat,
    pub readonly: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkSummary {
    pub attachment: NetworkAttachment,
    pub model: NetworkModel,
    pub source: String,
}

impl ParsedDomain {
    pub fn parse(xml: &str) -> Self {
        let os_block = first_element(xml, "os").unwrap_or("");
        let machine = attr_in(os_block, "type", "machine").unwrap_or_default();
        let os_type = inner_text(os_block, "type")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "hvm".to_string());
        let firmware = parse_firmware(os_block);

        let memory_mib = parse_memory_mib(xml).unwrap_or(0);
        let vcpus = first_element(xml, "vcpu")
            .and_then(inner_of)
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);

        let disks = elements(xml, "disk").into_iter().map(parse_disk).collect();
        let networks = elements(xml, "interface")
            .into_iter()
            .map(parse_network)
            .collect();
        let mut host_pci_devices = elements(xml, "hostdev")
            .into_iter()
            .filter(|block| attr_of(block, "type").as_deref() == Some("pci"))
            .filter_map(parse_hostdev_source)
            .collect::<Vec<_>>();
        let has_pci_hostdev = !host_pci_devices.is_empty();
        let gpu_mode = parse_stored_gpu_mode(xml);
        for address in parse_stored_gpu_devices(xml) {
            if !host_pci_devices.iter().any(|existing| existing == &address) {
                host_pci_devices.push(address);
            }
        }

        Self {
            name: first_child_text(xml, "name").unwrap_or_else(|| "unnamed".to_string()),
            uuid: first_child_text(xml, "uuid").unwrap_or_default(),
            title: first_child_text(xml, "title").unwrap_or_default(),
            description: first_child_text(xml, "description").unwrap_or_default(),
            memory_mib,
            vcpus,
            os_type,
            firmware,
            chipset: if machine.to_ascii_lowercase().contains("q35") {
                Chipset::Q35
            } else {
                Chipset::I440fx
            },
            disks,
            networks,
            display: parse_display(xml),
            video: parse_video(xml),
            audio: parse_audio(xml),
            usb: parse_usb(xml),
            tpm: xml.contains("<tpm"),
            guest_sleep: crate::settings_xml::guest_sleep(xml),
            host_pci_devices,
            has_pci_hostdev,
            gpu_mode,
        }
    }

    pub fn details(&self, id: VmId, state: VmPowerState) -> VmDetails {
        VmDetails {
            id,
            name: self.name.clone(),
            title: if self.title.is_empty() {
                self.name.clone()
            } else {
                self.title.clone()
            },
            description: self.description.clone(),
            state,
            reason: Default::default(),
            memory_mib: self.memory_mib,
            vcpus: self.vcpus,
            os_type: self.os_type.clone(),
            firmware: firmware_label(self.firmware).to_string(),
            chipset: chipset_label(self.chipset).to_string(),
            storage: format_disks(&self.disks),
            network: format_networks(&self.networks),
            display: format_display(self.display, &self.video),
            gpu_assignment: format_gpu(
                &self.gpu_mode,
                &self.host_pci_devices,
                self.has_pci_hostdev,
                &self.video,
            ),
            audio: self.audio.clone(),
            usb: usb_label(self.usb).to_string(),
            tpm: if self.tpm {
                "Present".into()
            } else {
                "None".into()
            },
            guest_sleep: self.guest_sleep,
        }
    }

    pub fn config(&self, id: VmId) -> VmConfig {
        let mut config = VmConfig::new(id, self.name.clone());
        config.description = self.description.clone();
        config.os_type = self.os_type.clone();
        config.firmware = self.firmware;
        config.chipset = self.chipset;
        config.cpu = CpuConfig {
            sockets: 1,
            cores: self.vcpus.max(1) as u16,
            threads: 1,
            host_passthrough: true,
        };
        config.memory = MemoryConfig {
            size_mib: self.memory_mib.max(1),
            ballooning: false,
        };
        config.disks = self
            .disks
            .iter()
            .map(|disk| DiskConfig {
                path: disk.path.clone(),
                format: disk.format,
                controller: controller_from_bus(&disk.bus),
                bootable: disk.device == "disk",
                readonly: disk.readonly || disk.device == "cdrom",
            })
            .collect();
        config.networks = self
            .networks
            .iter()
            .map(|net| NetworkConfig {
                attachment: net.attachment,
                model: net.model,
                bridge: if net.attachment == NetworkAttachment::Bridged {
                    Some(net.source.clone())
                } else {
                    None
                },
                mac_address: None,
            })
            .collect();
        config.display = self.display;
        config.usb = self.usb;
        config.audio = audio_enabled(&self.audio);
        config.tpm = self.tpm;
        config.host_pci_devices = self.host_pci_devices.clone();
        config.gpu = stored_gpu_assignment(&self.gpu_mode, &self.host_pci_devices);
        config
    }
}

fn firmware_label(firmware: FirmwareKind) -> &'static str {
    match firmware {
        FirmwareKind::Bios => "BIOS",
        FirmwareKind::Uefi => "UEFI",
        FirmwareKind::UefiSecureBoot => "UEFI with Secure Boot",
    }
}

fn chipset_label(chipset: Chipset) -> &'static str {
    match chipset {
        Chipset::I440fx => "i440FX",
        Chipset::Q35 => "Q35",
    }
}

fn usb_label(usb: UsbController) -> &'static str {
    match usb {
        UsbController::None => "None",
        UsbController::Usb2 => "USB 2",
        UsbController::Usb3 => "USB 3",
    }
}

fn format_disks(disks: &[DiskSummary]) -> String {
    if disks.is_empty() {
        return "None".into();
    }
    disks
        .iter()
        .map(|disk| {
            let name = disk
                .path
                .rsplit('/')
                .next()
                .filter(|value| !value.is_empty())
                .unwrap_or(disk.path.as_str());
            format!("{} ({}, {})", name, disk.device, disk.bus)
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn format_networks(networks: &[NetworkSummary]) -> String {
    if networks.is_empty() {
        return "None".into();
    }
    networks
        .iter()
        .map(|net| {
            let model = match net.model {
                NetworkModel::Virtio => "virtio",
                NetworkModel::E1000 => "e1000",
                NetworkModel::Rtl8139 => "rtl8139",
            };
            let attachment = match net.attachment {
                NetworkAttachment::Nat => "NAT",
                NetworkAttachment::Bridged => "bridged",
                NetworkAttachment::HostOnly => "host-only",
                NetworkAttachment::Isolated => "user-mode",
                NetworkAttachment::Macvtap => "macvtap",
            };
            if net.source.is_empty() {
                format!("{attachment} {model}")
            } else {
                format!("{attachment} {model} ({})", net.source)
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn format_display(display: DisplayChannel, video: &str) -> String {
    let channel = match display {
        DisplayChannel::None => "None",
        DisplayChannel::Spice => "SPICE",
        DisplayChannel::Vnc => "VNC",
    };
    if video.is_empty() {
        channel.to_string()
    } else {
        format!("{channel} · {video}")
    }
}

fn format_gpu(mode: &str, devices: &[PciAddress], in_definition: bool, video: &str) -> String {
    let list = devices
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    match mode {
        "permanent-passthrough" => {
            if list.is_empty() {
                "Permanent GPU passthrough requested, no device added".into()
            } else if in_definition {
                format!("Permanent GPU passthrough: {list} (saved in the definition)")
            } else {
                format!("Permanent GPU passthrough requested, not in the definition: {list}")
            }
        }
        "dynamic-handoff" => {
            if list.is_empty() {
                "Runtime GPU switching requested, no device added".into()
            } else if in_definition {
                format!("Runtime GPU switching: {list} (saved in the definition)")
            } else {
                format!("Runtime GPU switching requested, not in the definition: {list}")
            }
        }
        _ if devices.is_empty() => {
            if video.is_empty() {
                "Emulated display".into()
            } else {
                format!("Emulated display ({video})")
            }
        }
        _ => format!("Host PCI passthrough: {list}"),
    }
}

fn parse_stored_gpu_mode(xml: &str) -> String {
    first_element(xml, "gpu")
        .and_then(|gpu| attr_of(gpu, "mode"))
        .unwrap_or_default()
}

fn parse_stored_gpu_devices(xml: &str) -> Vec<PciAddress> {
    let Some(gpu) = first_element(xml, "gpu") else {
        return Vec::new();
    };
    elements(gpu, "device")
        .into_iter()
        .filter_map(inner_of)
        .filter_map(|value| PciAddress::parse(&value).ok())
        .collect()
}

fn stored_gpu_assignment(mode: &str, devices: &[PciAddress]) -> GpuAssignment {
    let role = match mode {
        "permanent-passthrough" => GpuRole::PermanentPassthrough,
        "dynamic-handoff" => GpuRole::DynamicHandoff,
        _ if !devices.is_empty() => GpuRole::PermanentPassthrough,
        _ => GpuRole::Emulated,
    };
    if role == GpuRole::Emulated {
        GpuAssignment::default()
    } else {
        GpuAssignment {
            role,
            host_devices: devices.to_vec(),
            ..GpuAssignment::default()
        }
    }
}

fn parse_firmware(os_block: &str) -> FirmwareKind {
    if let Some(loader) = first_element(os_block, "loader") {
        if attr_of(loader, "secure").as_deref() == Some("yes") {
            FirmwareKind::UefiSecureBoot
        } else {
            FirmwareKind::Uefi
        }
    } else {
        FirmwareKind::Bios
    }
}

pub(crate) fn parse_memory_mib(xml: &str) -> Option<u32> {
    let block = first_element(xml, "memory")?;
    let value: u64 = inner_of(block)?.parse().ok()?;
    let unit = attr_of(block, "unit").unwrap_or_else(|| "KiB".to_string());
    let kib = match unit.as_str() {
        "b" | "bytes" => value / 1024,
        "KB" | "k" => value * 1000 / 1024,
        "KiB" | "K" => value,
        "MB" | "M" => value * 1000 * 1000 / 1024,
        "MiB" => value * 1024,
        "GB" | "G" => value * 1000 * 1000 * 1000 / 1024,
        "GiB" => value * 1024 * 1024,
        _ => value,
    };
    Some((kib / 1024) as u32)
}

pub(crate) fn parse_disk(block: &str) -> DiskSummary {
    let device = attr_of(block, "device").unwrap_or_else(|| "disk".to_string());
    let path = first_element(block, "source")
        .and_then(|source| {
            attr_of(source, "file")
                .or_else(|| attr_of(source, "dev"))
                .or_else(|| attr_of(source, "name"))
        })
        .unwrap_or_else(|| "unspecified".to_string());
    let target = first_element(block, "target")
        .and_then(|target| attr_of(target, "dev"))
        .unwrap_or_default();
    let bus = first_element(block, "target")
        .and_then(|target| attr_of(target, "bus"))
        .unwrap_or_else(|| "virtio".to_string());
    let format = first_element(block, "driver")
        .and_then(|driver| attr_of(driver, "type"))
        .map(|kind| match kind.as_str() {
            "raw" => DiskFormat::Raw,
            "iso" => DiskFormat::Iso,
            _ => DiskFormat::Qcow2,
        })
        .unwrap_or(DiskFormat::Qcow2);
    DiskSummary {
        path,
        device: device.clone(),
        target,
        bus,
        format: if device == "cdrom" {
            DiskFormat::Iso
        } else {
            format
        },
        readonly: block.contains("<readonly"),
    }
}

fn parse_network(block: &str) -> NetworkSummary {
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
    NetworkSummary {
        attachment,
        model,
        source,
    }
}

fn parse_display(xml: &str) -> DisplayChannel {
    for graphics in elements(xml, "graphics") {
        match attr_of(graphics, "type").as_deref() {
            Some("spice") => return DisplayChannel::Spice,
            Some("vnc") => return DisplayChannel::Vnc,
            _ => {}
        }
    }
    DisplayChannel::None
}

fn parse_video(xml: &str) -> String {
    first_element(xml, "video")
        .and_then(|video| first_element(video, "model"))
        .and_then(|model| attr_of(model, "type"))
        .unwrap_or_default()
}

/// Whether an audio backend type produces sound. libvirt lists a backend of
/// type `none` for guests without audio.
pub(crate) fn audio_enabled(backend: &str) -> bool {
    !backend.eq_ignore_ascii_case("none")
}

/// The sound card that suits a machine type.
pub(crate) fn sound_model(chipset: Chipset) -> &'static str {
    match chipset {
        Chipset::Q35 => "ich9",
        Chipset::I440fx => "ich6",
    }
}

/// The audio backend of a guest with a sound card. libvirt adds a backend to
/// every guest with a SPICE display, so the backend alone says nothing.
fn parse_audio(xml: &str) -> String {
    if first_element(xml, "sound").is_none() {
        return "None".into();
    }
    match first_element(xml, "audio").and_then(|audio| attr_of(audio, "type")) {
        Some(backend) if !audio_enabled(&backend) => "None".into(),
        Some(backend) => backend,
        None => "default".into(),
    }
}

fn parse_usb(xml: &str) -> UsbController {
    for controller in elements(xml, "controller") {
        if attr_of(controller, "type").as_deref() != Some("usb") {
            continue;
        }
        let model = attr_of(controller, "model").unwrap_or_default();
        if model.contains("xhci") || model.contains("usb3") {
            return UsbController::Usb3;
        }
        return UsbController::Usb2;
    }
    UsbController::None
}

pub(crate) fn parse_hostdev_source(block: &str) -> Option<PciAddress> {
    let source = first_element(block, "source")?;
    let address = first_element(source, "address")?;
    Some(PciAddress::new(
        parse_hex_u16(&attr_of(address, "domain")?)?,
        parse_hex_u8(&attr_of(address, "bus")?)?,
        parse_hex_u8(&attr_of(address, "slot")?)?,
        parse_hex_u8(&attr_of(address, "function")?)?,
    ))
}

fn controller_from_bus(bus: &str) -> StorageControllerKind {
    match bus {
        "ide" => StorageControllerKind::Ide,
        "sata" => StorageControllerKind::Sata,
        "scsi" => StorageControllerKind::Scsi,
        "nvme" => StorageControllerKind::Nvme,
        _ => StorageControllerKind::Virtio,
    }
}

fn parse_hex_u16(value: &str) -> Option<u16> {
    u16::from_str_radix(value.trim_start_matches("0x"), 16).ok()
}

fn parse_hex_u8(value: &str) -> Option<u8> {
    u8::from_str_radix(value.trim_start_matches("0x"), 16).ok()
}

fn first_child_text(xml: &str, tag: &str) -> Option<String> {
    first_element(xml, tag).and_then(inner_of)
}

fn inner_text(block: &str, tag: &str) -> Option<String> {
    first_element(block, tag).and_then(inner_of)
}

fn inner_of(block: &str) -> Option<String> {
    let start = block.find('>')? + 1;
    let end = block.rfind("</")?;
    if end < start {
        return Some(String::new());
    }
    Some(unescape(block[start..end].trim()))
}

fn attr_in(block: &str, tag: &str, attr: &str) -> Option<String> {
    first_element(block, tag).and_then(|element| attr_of(element, attr))
}

fn attr_of(block: &str, attr: &str) -> Option<String> {
    let open_end = block.find('>')?;
    let open = &block[..open_end];
    for quote in ['"', '\''] {
        let key = format!("{attr}={quote}");
        if let Some(start) = find_attr(open, &key) {
            let rest = &open[start + key.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(unescape(&rest[..end]));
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

fn unescape(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::ids::VmId;
    use veyron_core::vm::VmPowerState;

    const WINDOWS_GUEST: &str = r#"
<domain type='kvm'>
  <name>example-windows</name>
  <uuid>11111111-2222-4333-8444-555555555555</uuid>
  <title>Example Windows 11</title>
  <description>Windows 11 guest with exclusive GPU passthrough.</description>
  <memory unit='KiB'>8388608</memory>
  <vcpu placement='static'>8</vcpu>
  <os>
    <type arch='x86_64' machine='pc-q35-11.1'>hvm</type>
    <loader readonly='yes' secure='yes' type='pflash'>/usr/share/edk2/x64/OVMF_CODE.secboot.4m.fd</loader>
  </os>
  <devices>
    <disk type='file' device='disk'>
      <driver name='qemu' type='qcow2'/>
      <source file='/var/lib/libvirt/images/example-windows/example-windows.qcow2'/>
      <target dev='vda' bus='virtio'/>
    </disk>
    <disk type='file' device='cdrom'>
      <driver name='qemu' type='raw'/>
      <source file='/var/lib/libvirt/images/example-windows/Windows11.iso'/>
      <target dev='sda' bus='sata'/>
      <readonly/>
    </disk>
    <controller type='usb' index='0' model='qemu-xhci'/>
    <interface type='network'>
      <source network='default'/>
      <model type='virtio'/>
    </interface>
    <tpm model='tpm-crb'><backend type='emulator' version='2.0'/></tpm>
    <graphics type='spice' autoport='yes'/>
    <audio id='1' type='spice'/>
    <video><model type='vga' vram='16384'/></video>
    <hostdev mode='subsystem' type='pci' managed='yes'>
      <source>
        <address domain='0x0000' bus='0x01' slot='0x00' function='0x0'/>
      </source>
    </hostdev>
    <hostdev mode='subsystem' type='pci' managed='yes'>
      <source>
        <address domain='0x0000' bus='0x01' slot='0x00' function='0x1'/>
      </source>
    </hostdev>
  </devices>
</domain>
"#;

    #[test]
    fn parses_registered_windows_guest_xml() {
        let parsed = ParsedDomain::parse(WINDOWS_GUEST);
        assert_eq!(parsed.name, "example-windows");
        assert_eq!(parsed.uuid, "11111111-2222-4333-8444-555555555555");
        assert_eq!(parsed.memory_mib, 8192);
        assert_eq!(parsed.vcpus, 8);
        assert_eq!(parsed.chipset, Chipset::Q35);
        assert_eq!(parsed.firmware, FirmwareKind::UefiSecureBoot);
        assert_eq!(parsed.disks.len(), 2);
        assert_eq!(parsed.disks[0].target, "vda");
        assert_eq!(parsed.disks[1].target, "sda");
        assert_eq!(parsed.networks.len(), 1);
        assert_eq!(parsed.display, DisplayChannel::Spice);
        assert!(parsed.tpm);
        assert_eq!(parsed.usb, UsbController::Usb3);
        assert_eq!(parsed.host_pci_devices.len(), 2);
        assert_eq!(parsed.host_pci_devices[0].to_string(), "0000:01:00.0");
        assert!(parsed.gpu_mode.is_empty());

        let details = parsed.details(VmId::new(parsed.uuid.clone()), VmPowerState::ShutOff);
        assert!(details.storage.contains("example-windows.qcow2"));
        assert!(details.gpu_assignment.contains("0000:01:00.0"));
        assert_eq!(details.tpm, "Present");
        parsed
            .config(VmId::new(parsed.uuid.clone()))
            .validate()
            .unwrap();
    }

    #[test]
    fn parses_bios_guest_without_devices() {
        let xml = r#"
<domain type='qemu'>
  <name>plain</name>
  <uuid>11111111-1111-1111-1111-111111111111</uuid>
  <memory unit='MiB'>2048</memory>
  <vcpu>2</vcpu>
  <os>
    <type arch='x86_64' machine='pc-i440fx-11.1'>hvm</type>
  </os>
  <devices></devices>
</domain>
"#;
        let parsed = ParsedDomain::parse(xml);
        assert_eq!(parsed.firmware, FirmwareKind::Bios);
        assert_eq!(parsed.chipset, Chipset::I440fx);
        assert_eq!(parsed.memory_mib, 2048);
        assert_eq!(parsed.display, DisplayChannel::None);
        assert!(parsed.host_pci_devices.is_empty());
    }
}
