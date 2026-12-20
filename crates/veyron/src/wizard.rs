use veyron_core::gpu::assignment::GpuAssignment;
use veyron_core::gpu::device::GpuRole;
use veyron_core::ids::PciAddress;
use veyron_core::vm::config::{
    Chipset, DiskFormat, DisplayChannel, FirmwareKind, NetworkAttachment, NetworkConfig,
    NetworkModel, VmConfig,
};
use veyron_core::vm::{fresh_vm_id, DiskCreateSpec, VmCreateRequest};

#[derive(Debug, Clone)]
pub struct CreateDraft {
    pub name: String,
    pub os_index: i32,
    pub description: String,
    pub use_iso: bool,
    pub iso_path: String,
    pub vcpus: i32,
    pub memory_mib: i32,
    pub disk_gib: i32,
    pub disk_format_index: i32,
    pub firmware_index: i32,
    pub chipset_index: i32,
    pub network_index: i32,
    pub bridge: String,
    pub display_index: i32,
    pub audio: bool,
    pub gpu_index: i32,
    pub pci_devices: String,
    pub confirmed: bool,
}

impl Default for CreateDraft {
    fn default() -> Self {
        Self {
            name: String::new(),
            os_index: 1,
            description: String::new(),
            use_iso: false,
            iso_path: String::new(),
            vcpus: 2,
            memory_mib: 4096,
            disk_gib: 32,
            disk_format_index: 0,
            firmware_index: 1,
            chipset_index: 0,
            network_index: 0,
            bridge: "br0".into(),
            display_index: 0,
            audio: true,
            gpu_index: 0,
            pci_devices: String::new(),
            confirmed: false,
        }
    }
}

impl CreateDraft {
    pub fn os_label(&self) -> &'static str {
        match self.os_index {
            0 => "Windows",
            2 => "Other",
            _ => "Linux",
        }
    }

    pub fn firmware(&self) -> FirmwareKind {
        match self.firmware_index {
            0 => FirmwareKind::Bios,
            2 => FirmwareKind::UefiSecureBoot,
            _ => FirmwareKind::Uefi,
        }
    }

    pub fn chipset(&self) -> Chipset {
        if self.chipset_index == 1 {
            Chipset::I440fx
        } else {
            Chipset::Q35
        }
    }

    pub fn disk_format(&self) -> DiskFormat {
        if self.disk_format_index == 1 {
            DiskFormat::Raw
        } else {
            DiskFormat::Qcow2
        }
    }

    pub fn request(&self) -> Result<VmCreateRequest, String> {
        let mut config = VmConfig::new(fresh_vm_id(), self.name.trim());
        config.description = self.description.trim().to_string();
        config.os_type = self.os_label().to_ascii_lowercase();
        config.firmware = self.firmware();
        config.chipset = self.chipset();
        config.cpu.cores = self.vcpus.max(1) as u16;
        config.cpu.sockets = 1;
        config.cpu.threads = 1;
        config.memory.size_mib = self.memory_mib.max(0) as u32;
        config.display = match self.display_index {
            1 => DisplayChannel::Vnc,
            2 => DisplayChannel::None,
            _ => DisplayChannel::Spice,
        };
        config.audio = self.audio;
        config.networks = vec![network_from_draft(self)];
        config.gpu = gpu_from_draft(self)?;
        config.host_pci_devices = config.gpu.host_devices.clone();

        Ok(VmCreateRequest {
            config,
            disk: DiskCreateSpec {
                size_gib: self.disk_gib.max(0) as u32,
                format: self.disk_format(),
            },
            iso_path: if self.use_iso {
                Some(self.iso_path.trim().to_string())
            } else {
                None
            },
            confirmed: self.confirmed,
        })
    }

    pub fn review_lines(&self) -> Vec<(String, String)> {
        let gpu = match self.gpu_index {
            1 => "Permanent physical GPU passthrough",
            2 => "Dynamic GPU passthrough through DynamicGPU",
            _ => "Emulated graphics",
        };
        vec![
            ("Name".into(), self.name.clone()),
            ("Operating system".into(), self.os_label().into()),
            (
                "Installation media".into(),
                if self.use_iso {
                    self.iso_path.clone()
                } else {
                    "None".into()
                },
            ),
            ("Processors".into(), format!("{} vCPU", self.vcpus)),
            ("Memory".into(), format!("{} MiB", self.memory_mib)),
            (
                "Virtual disk".into(),
                format!(
                    "{} GiB {}",
                    self.disk_gib,
                    if self.disk_format_index == 1 {
                        "raw"
                    } else {
                        "qcow2"
                    }
                ),
            ),
            (
                "Firmware".into(),
                match self.firmware_index {
                    0 => "BIOS".into(),
                    2 => "UEFI with Secure Boot".into(),
                    _ => "UEFI".into(),
                },
            ),
            (
                "Chipset".into(),
                if self.chipset_index == 1 {
                    "i440FX".into()
                } else {
                    "Q35".into()
                },
            ),
            (
                "Network".into(),
                match self.network_index {
                    1 => "User-mode networking".into(),
                    2 => format!("Bridged ({})", self.bridge),
                    _ => "NAT".into(),
                },
            ),
            (
                "Display".into(),
                match self.display_index {
                    1 => "VNC".into(),
                    2 => "None".into(),
                    _ => "SPICE".into(),
                },
            ),
            (
                "Audio".into(),
                if self.audio && matches!(self.display_index, 1 | 2) {
                    "None, only SPICE displays carry sound".into()
                } else if self.audio {
                    "Enabled".into()
                } else {
                    "Disabled".into()
                },
            ),
            ("GPU assignment".into(), gpu.into()),
            (
                "PCI devices".into(),
                if self.pci_devices.trim().is_empty() {
                    "None".into()
                } else {
                    self.pci_devices.clone()
                },
            ),
            ("Initial power state".into(), "Powered off".into()),
        ]
    }
}

fn network_from_draft(draft: &CreateDraft) -> NetworkConfig {
    let attachment = match draft.network_index {
        1 => NetworkAttachment::Isolated,
        2 => NetworkAttachment::Bridged,
        _ => NetworkAttachment::Nat,
    };
    NetworkConfig {
        attachment,
        model: NetworkModel::Virtio,
        bridge: if attachment == NetworkAttachment::Bridged {
            Some(draft.bridge.trim().to_string())
        } else {
            None
        },
        mac_address: None,
    }
}

fn gpu_from_draft(draft: &CreateDraft) -> Result<GpuAssignment, String> {
    let role = match draft.gpu_index {
        1 => GpuRole::PermanentPassthrough,
        2 => GpuRole::DynamicHandoff,
        _ => GpuRole::Emulated,
    };
    let mut assignment = GpuAssignment {
        role,
        ..GpuAssignment::default()
    };
    if role != GpuRole::Emulated {
        for part in draft.pci_devices.split(|ch| ch == ',' || ch == ' ') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            assignment
                .host_devices
                .push(PciAddress::parse(part).map_err(|error| error.to_string())?);
        }
    }
    Ok(assignment)
}

pub fn step_title(step: i32) -> &'static str {
    match step {
        0 => "Name and operating system",
        1 => "Installation media",
        2 => "CPU and memory",
        3 => "Virtual disk",
        4 => "Firmware and chipset",
        5 => "Network",
        6 => "Display and audio",
        7 => "GPU assignment",
        _ => "Review and confirmation",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_defaults_match_product_defaults() {
        let draft = CreateDraft {
            name: "linux-guest".into(),
            confirmed: true,
            ..CreateDraft::default()
        };
        let request = draft.request().unwrap();
        request.validate().unwrap();
        assert_eq!(request.config.chipset, Chipset::Q35);
        assert_eq!(request.config.firmware, FirmwareKind::Uefi);
        assert_eq!(request.disk.format, DiskFormat::Qcow2);
        assert_eq!(request.config.gpu.role, GpuRole::Emulated);
    }

    #[test]
    fn review_includes_confirmation_categories() {
        let draft = CreateDraft {
            name: "linux-guest".into(),
            ..CreateDraft::default()
        };
        let lines = draft.review_lines();
        assert!(lines.iter().any(|(label, _)| label == "GPU assignment"));
        assert!(lines
            .iter()
            .any(|(label, value)| label == "Initial power state" && value == "Powered off"));
    }
}
