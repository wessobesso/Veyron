use crate::error::{Error, Result};
use crate::gpu::assignment::GpuAssignment;
use crate::ids::{PciAddress, VmId};

/// Guest firmware selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirmwareKind {
    Bios,
    Uefi,
    UefiSecureBoot,
}

/// Guest machine/chipset model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chipset {
    I440fx,
    Q35,
}

/// CPU topology requested for a guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuConfig {
    pub sockets: u16,
    pub cores: u16,
    pub threads: u16,
    pub host_passthrough: bool,
}

impl Default for CpuConfig {
    fn default() -> Self {
        Self {
            sockets: 1,
            cores: 2,
            threads: 1,
            host_passthrough: true,
        }
    }
}

impl CpuConfig {
    pub fn vcpu_count(&self) -> u32 {
        u32::from(self.sockets) * u32::from(self.cores) * u32::from(self.threads)
    }
}

/// Memory requested for a guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryConfig {
    pub size_mib: u32,
    pub ballooning: bool,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            size_mib: 4096,
            ballooning: false,
        }
    }
}

/// Storage controller families Veyron is designed to expose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageControllerKind {
    Ide,
    Sata,
    Scsi,
    Nvme,
    Virtio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskFormat {
    Qcow2,
    Raw,
    Iso,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskConfig {
    pub path: String,
    pub format: DiskFormat,
    pub controller: StorageControllerKind,
    pub bootable: bool,
    pub readonly: bool,
}

/// Guest network attachment modes comparable to a desktop hypervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkAttachment {
    Nat,
    Bridged,
    HostOnly,
    Isolated,
    Macvtap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkModel {
    Virtio,
    E1000,
    Rtl8139,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkConfig {
    pub attachment: NetworkAttachment,
    pub model: NetworkModel,
    pub bridge: Option<String>,
    pub mac_address: Option<String>,
}

/// USB controller generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbController {
    None,
    Usb2,
    Usb3,
}

/// Remote or local guest display path. Console streaming is a later phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayChannel {
    None,
    Spice,
    Vnc,
}

/// Full virtual machine definition.
///
/// This model is intentionally broad so later phases can reach VirtualBox-like
/// configuration coverage without reshaping crate boundaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmConfig {
    pub id: VmId,
    pub name: String,
    pub description: String,
    pub os_type: String,
    pub firmware: FirmwareKind,
    pub chipset: Chipset,
    pub cpu: CpuConfig,
    pub memory: MemoryConfig,
    pub disks: Vec<DiskConfig>,
    pub networks: Vec<NetworkConfig>,
    pub gpu: GpuAssignment,
    pub usb: UsbController,
    pub audio: bool,
    pub tpm: bool,
    pub display: DisplayChannel,
    pub host_pci_devices: Vec<PciAddress>,
    pub boot_order: Vec<BootDevice>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootDevice {
    Disk,
    Optical,
    Network,
}

impl VmConfig {
    pub fn new(id: VmId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            description: String::new(),
            os_type: "other".to_string(),
            firmware: FirmwareKind::Uefi,
            chipset: Chipset::Q35,
            cpu: CpuConfig::default(),
            memory: MemoryConfig::default(),
            disks: Vec::new(),
            networks: Vec::new(),
            gpu: GpuAssignment::default(),
            usb: UsbController::Usb3,
            audio: true,
            tpm: false,
            display: DisplayChannel::Spice,
            host_pci_devices: Vec::new(),
            boot_order: vec![BootDevice::Disk, BootDevice::Optical],
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            return Err(Error::InvalidConfig("name must not be empty".into()));
        }
        if self.cpu.vcpu_count() == 0 {
            return Err(Error::InvalidConfig(
                "CPU topology must provide at least one vCPU".into(),
            ));
        }
        if self.memory.size_mib == 0 {
            return Err(Error::InvalidConfig(
                "memory size must be greater than zero".into(),
            ));
        }
        if self.gpu.uses_host_pci_devices() && self.gpu.host_devices.is_empty() {
            return Err(Error::InvalidConfig(
                "GPU passthrough requires at least one host PCI device".into(),
            ));
        }
        if !self.gpu.uses_host_pci_devices() && !self.gpu.host_devices.is_empty() {
            return Err(Error::InvalidConfig(
                "emulated display must not list host GPU devices".into(),
            ));
        }
        if self.chipset != Chipset::Q35
            && self
                .disks
                .iter()
                .any(|disk| disk.controller == StorageControllerKind::Nvme)
        {
            return Err(Error::InvalidConfig(
                "virtual NVMe disks require a Q35 guest chipset".into(),
            ));
        }
        crate::vm::create::validate_machine_name(&self.name)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::VmId;

    #[test]
    fn virtual_nvme_configuration_requires_q35() {
        let mut config = VmConfig::new(VmId::new("nvme-test"), "nvme-test");
        config.disks.push(DiskConfig {
            path: "/tmp/nvme.qcow2".into(),
            format: DiskFormat::Qcow2,
            controller: StorageControllerKind::Nvme,
            bootable: true,
            readonly: false,
        });
        assert!(config.validate().is_ok());
        config.chipset = Chipset::I440fx;
        assert!(matches!(config.validate(), Err(Error::InvalidConfig(_))));
    }
}
