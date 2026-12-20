use crate::ids::PciAddress;

/// Host graphics adapter known to Veyron.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuDevice {
    pub pci_address: PciAddress,
    pub vendor: String,
    pub product: String,
    pub current_driver: Option<String>,
    pub iommu_group: Option<u32>,
}

/// How a GPU is intended to be used by a virtual machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuRole {
    /// Emulated or paravirtual display adapter owned by the hypervisor.
    Emulated,
    /// Host GPU attached for the lifetime of the VM through PCI passthrough.
    PermanentPassthrough,
    /// Host GPU whose ownership may move between host and guest through DynamicGPU.
    DynamicHandoff,
}
