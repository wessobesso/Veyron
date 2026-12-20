use veyron_core::gpu::device::GpuRole;
use veyron_core::vm::config::{
    BootDevice, Chipset, DiskFormat, DisplayChannel, FirmwareKind, NetworkAttachment,
    StorageControllerKind, UsbController, VmConfig,
};

use crate::firmware::FirmwareFiles;

pub(crate) const VEYRON_NS: &str = "https://veyron.local/ns/assignment/1.0";

pub fn render_domain_xml(
    config: &VmConfig,
    firmware: Option<&FirmwareFiles>,
    nvram_path: Option<&str>,
    disk_path: &str,
    disk_format: DiskFormat,
    iso_path: Option<&str>,
    session: bool,
) -> String {
    let machine = match config.chipset {
        Chipset::Q35 => "q35",
        Chipset::I440fx => "pc",
    };
    let memory_kib = u64::from(config.memory.size_mib) * 1024;
    let vcpus = config.cpu.vcpu_count().max(1);
    let mut xml = String::new();
    xml.push_str("<domain type='kvm'>\n");
    xml.push_str(&format!("  <name>{}</name>\n", escape(&config.name)));
    xml.push_str(&format!("  <uuid>{}</uuid>\n", escape(config.id.as_str())));
    if !config.description.trim().is_empty() {
        xml.push_str(&format!(
            "  <description>{}</description>\n",
            escape(config.description.trim())
        ));
    }
    xml.push_str(&gpu_metadata(config));
    xml.push_str(&format!("  <memory unit='KiB'>{memory_kib}</memory>\n"));
    xml.push_str(&format!(
        "  <currentMemory unit='KiB'>{memory_kib}</currentMemory>\n"
    ));
    xml.push_str(&format!("  <vcpu placement='static'>{vcpus}</vcpu>\n"));
    xml.push_str("  <os>\n");
    xml.push_str(&format!(
        "    <type arch='x86_64' machine='{machine}'>hvm</type>\n"
    ));
    if let (Some(firmware), Some(nvram_path)) = (firmware, nvram_path) {
        let secure = if firmware.secure_boot { "yes" } else { "no" };
        xml.push_str(&format!(
            "    <loader readonly='yes' secure='{secure}' type='pflash'>{}</loader>\n",
            escape(&firmware.loader.display().to_string())
        ));
        xml.push_str(&format!(
            "    <nvram template='{}'>{}</nvram>\n",
            escape(&firmware.vars_template.display().to_string()),
            escape(nvram_path)
        ));
    }
    if config.boot_order.is_empty() {
        if iso_path.is_some() {
            xml.push_str("    <boot dev='cdrom'/>\n");
        }
        xml.push_str("    <boot dev='hd'/>\n");
    } else {
        for device in &config.boot_order {
            let dev = match device {
                BootDevice::Disk => "hd",
                BootDevice::Optical => "cdrom",
                BootDevice::Network => "network",
            };
            xml.push_str(&format!("    <boot dev='{dev}'/>\n"));
        }
    }
    xml.push_str("  </os>\n");
    xml.push_str("  <features>\n    <acpi/>\n    <apic/>\n");
    if matches!(config.firmware, FirmwareKind::UefiSecureBoot) {
        xml.push_str("    <smm state='on'/>\n");
    }
    xml.push_str("  </features>\n");
    if config.cpu.host_passthrough {
        xml.push_str("  <cpu mode='host-passthrough' check='none'/>\n");
    }
    xml.push_str("  <clock offset='utc'/>\n");
    xml.push_str("  <on_poweroff>destroy</on_poweroff>\n");
    xml.push_str("  <on_reboot>restart</on_reboot>\n");
    xml.push_str("  <on_crash>destroy</on_crash>\n");
    xml.push_str("  <devices>\n");
    xml.push_str("    <emulator>/usr/bin/qemu-system-x86_64</emulator>\n");
    let (disk_target, disk_bus, disk_controller) = disk_target_for(config);
    xml.push_str(&disk_xml(
        disk_path,
        disk_format,
        "disk",
        &disk_target,
        &disk_bus,
        false,
    ));
    if let Some(controller) = disk_controller.as_deref() {
        xml.push_str(controller);
    }
    if let Some(iso_path) = iso_path {
        xml.push_str(&disk_xml(
            iso_path,
            DiskFormat::Iso,
            "cdrom",
            "sda",
            "sata",
            true,
        ));
    }
    match config.usb {
        UsbController::None => {}
        UsbController::Usb2 => {
            xml.push_str("    <controller type='usb' index='0' model='ehci'/>\n");
        }
        UsbController::Usb3 => {
            xml.push_str("    <controller type='usb' index='0' model='qemu-xhci'/>\n");
        }
    }
    xml.push_str(&network_xml(config, session));
    match config.display {
        DisplayChannel::Spice => {
            xml.push_str("    <graphics type='spice' autoport='yes' listen='127.0.0.1'>\n");
            xml.push_str("      <listen type='address' address='127.0.0.1'/>\n");
            xml.push_str("    </graphics>\n");
        }
        DisplayChannel::Vnc => {
            xml.push_str("    <graphics type='vnc' port='-1' autoport='yes' listen='127.0.0.1'>\n");
            xml.push_str("      <listen type='address' address='127.0.0.1'/>\n");
            xml.push_str("    </graphics>\n");
        }
        DisplayChannel::None => {}
    }
    if config.audio {
        let backend = match config.display {
            DisplayChannel::Spice => "spice",
            DisplayChannel::Vnc | DisplayChannel::None => "none",
        };
        if backend != "none" {
            xml.push_str(&format!("    <audio id='1' type='{backend}'/>\n"));
            xml.push_str(&format!(
                "    <sound model='{}'/>\n",
                crate::xml::sound_model(config.chipset)
            ));
        }
    }
    let adapter = match config.gpu.emulated_adapter {
        veyron_core::gpu::assignment::EmulatedVideoAdapter::None => "none",
        veyron_core::gpu::assignment::EmulatedVideoAdapter::Vga => "vga",
        veyron_core::gpu::assignment::EmulatedVideoAdapter::Virtio => "virtio",
        veyron_core::gpu::assignment::EmulatedVideoAdapter::Qxl => "qxl",
        veyron_core::gpu::assignment::EmulatedVideoAdapter::Ramfb => "ramfb",
    };
    if adapter != "none" {
        xml.push_str(&format!(
            "    <video>\n      <model type='{adapter}' heads='1' primary='yes'/>\n    </video>\n"
        ));
    }
    if config.tpm {
        let model = match config.chipset {
            Chipset::Q35 => "tpm-crb",
            Chipset::I440fx => "tpm-tis",
        };
        xml.push_str(&format!(
            "    <tpm model='{model}'>\n      <backend type='emulator' version='2.0'/>\n    </tpm>\n"
        ));
    }
    xml.push_str("    <memballoon model='virtio'/>\n");
    xml.push_str("  </devices>\n");
    xml.push_str("</domain>\n");
    xml
}

fn disk_target_for(config: &VmConfig) -> (String, String, Option<String>) {
    match config.disks.first().map(|disk| disk.controller) {
        Some(StorageControllerKind::Sata) => ("sda".into(), "sata".into(), None),
        Some(StorageControllerKind::Scsi) => (
            "sda".into(),
            "scsi".into(),
            Some("    <controller type='scsi' index='0' model='virtio-scsi'/>\n".into()),
        ),
        Some(StorageControllerKind::Ide) => ("hda".into(), "ide".into(), None),
        Some(StorageControllerKind::Nvme) => (
            "nvme0n1".into(),
            "nvme".into(),
            Some(format!(
                "    <controller type='nvme' index='0'>\n      <serial>{}</serial>\n    </controller>\n",
                escape(&nvme_controller_serial(config.id.as_str()))
            )),
        ),
        Some(StorageControllerKind::Virtio) | None => ("vda".into(), "virtio".into(), None),
    }
}

pub(crate) fn nvme_controller_serial(vm_uuid: &str) -> String {
    let suffix = vm_uuid
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .take(18)
        .collect::<String>();
    format!("VY{suffix}")
}

fn disk_xml(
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

fn network_xml(config: &VmConfig, session: bool) -> String {
    let Some(network) = config.networks.first() else {
        return String::new();
    };
    let model = match network.model {
        veyron_core::vm::config::NetworkModel::Virtio => "virtio",
        veyron_core::vm::config::NetworkModel::E1000 => "e1000",
        veyron_core::vm::config::NetworkModel::Rtl8139 => "rtl8139",
    };
    match network.attachment {
        NetworkAttachment::Isolated => {
            format!(
                "    <interface type='user'>\n      <model type='{model}'/>\n    </interface>\n"
            )
        }
        NetworkAttachment::Bridged | NetworkAttachment::Macvtap => {
            let bridge = network.bridge.as_deref().unwrap_or("br0");
            format!(
                "    <interface type='bridge'>\n      <source bridge='{}'/>\n      <model type='{model}'/>\n    </interface>\n",
                escape(bridge)
            )
        }
        NetworkAttachment::HostOnly | NetworkAttachment::Nat => {
            if session {
                format!(
                    "    <interface type='user'>\n      <model type='{model}'/>\n    </interface>\n"
                )
            } else {
                format!(
                    "    <interface type='network'>\n      <source network='default'/>\n      <model type='{model}'/>\n    </interface>\n"
                )
            }
        }
    }
}

fn gpu_metadata(config: &VmConfig) -> String {
    let mode = match config.gpu.role {
        GpuRole::Emulated => "emulated",
        GpuRole::PermanentPassthrough => "permanent-passthrough",
        GpuRole::DynamicHandoff => "dynamic-handoff",
    };
    let adapter = match config.gpu.emulated_adapter {
        veyron_core::gpu::assignment::EmulatedVideoAdapter::None => "none",
        veyron_core::gpu::assignment::EmulatedVideoAdapter::Vga => "vga",
        veyron_core::gpu::assignment::EmulatedVideoAdapter::Virtio => "virtio",
        veyron_core::gpu::assignment::EmulatedVideoAdapter::Qxl => "qxl",
        veyron_core::gpu::assignment::EmulatedVideoAdapter::Ramfb => "ramfb",
    };
    let mut xml = format!(
        "  <metadata>\n    <veyron:assignment xmlns:veyron='{VEYRON_NS}'>\n      <gpu mode='{mode}' adapter='{adapter}' binding='deferred'>\n"
    );
    for device in &config.gpu.host_devices {
        xml.push_str(&format!("        <device>{}</device>\n", device));
    }
    xml.push_str("      </gpu>\n    </veyron:assignment>\n  </metadata>\n");
    xml
}

pub fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&apos;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::ids::{PciAddress, VmId};
    use veyron_core::vm::config::{NetworkConfig, NetworkModel, VmConfig};

    #[test]
    fn generated_xml_defines_an_inactive_q35_guest() {
        let mut config = VmConfig::new(VmId::new("11111111-1111-1111-1111-111111111111"), "demo");
        config.networks = vec![NetworkConfig {
            attachment: NetworkAttachment::Nat,
            model: NetworkModel::Virtio,
            bridge: None,
            mac_address: None,
        }];
        let xml = render_domain_xml(
            &config,
            None,
            None,
            "/tmp/demo.qcow2",
            DiskFormat::Qcow2,
            Some("/tmp/install.iso"),
            true,
        );
        assert!(xml.contains("<name>demo</name>"));
        assert!(xml.contains("machine='q35'"));
        assert!(xml.contains("/tmp/demo.qcow2"));
        assert!(xml.contains("device='cdrom'"));
        assert!(xml.contains("interface type='user'"));
        assert!(xml.contains("mode='emulated'"));
        assert!(!xml.contains("<hostdev"));
        assert!(!xml.contains("<vcpu placement='static'>0</vcpu>"));
    }

    #[test]
    fn passthrough_assignment_is_stored_without_hostdev() {
        let mut config = VmConfig::new(VmId::new("11111111-1111-1111-1111-111111111111"), "gpu");
        config.gpu.role = GpuRole::PermanentPassthrough;
        config.gpu.host_devices = vec![PciAddress::new(0, 2, 0, 0)];
        config.networks = vec![NetworkConfig {
            attachment: NetworkAttachment::Nat,
            model: NetworkModel::Virtio,
            bridge: None,
            mac_address: None,
        }];
        let xml = render_domain_xml(
            &config,
            None,
            None,
            "/tmp/gpu.qcow2",
            DiskFormat::Qcow2,
            None,
            false,
        );
        assert!(xml.contains("permanent-passthrough"));
        assert!(xml.contains("0000:02:00.0"));
        assert!(xml.contains("binding='deferred'"));
        assert!(!xml.contains("<hostdev"));
        assert!(xml.contains("network='default'"));
    }
}
