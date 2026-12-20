use crate::gpu::device::GpuRole;
use crate::ids::PciAddress;

/// Display adapter presented to the guest when a host GPU is not assigned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmulatedVideoAdapter {
    None,
    Vga,
    Virtio,
    Qxl,
    Ramfb,
}

/// GPU and display configuration for one virtual machine.
///
/// Permanent passthrough is a Veyron/libvirt concern and does not require
/// DynamicGPU. Dynamic handoff is an optional extra mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuAssignment {
    pub role: GpuRole,
    pub emulated_adapter: EmulatedVideoAdapter,
    pub host_devices: Vec<PciAddress>,
    pub vram_mib: u32,
    pub accelerate_3d: bool,
}

impl Default for GpuAssignment {
    fn default() -> Self {
        Self {
            role: GpuRole::Emulated,
            emulated_adapter: EmulatedVideoAdapter::Virtio,
            host_devices: Vec::new(),
            vram_mib: 16,
            accelerate_3d: false,
        }
    }
}

impl GpuAssignment {
    pub fn requires_dynamicgpu(&self) -> bool {
        matches!(self.role, GpuRole::DynamicHandoff)
    }

    pub fn uses_host_pci_devices(&self) -> bool {
        matches!(
            self.role,
            GpuRole::PermanentPassthrough | GpuRole::DynamicHandoff
        )
    }
}
