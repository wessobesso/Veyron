/// Runtime power state of a virtual machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmPowerState {
    Undefined,
    ShutOff,
    Running,
    Paused,
    Saved,
    Crashed,
}

/// Compact listing used by the machine inventory UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmSummary {
    pub id: crate::ids::VmId,
    pub name: String,
    pub state: VmPowerState,
}

/// Read-only details shown in the VM details panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmDetails {
    pub id: crate::ids::VmId,
    pub name: String,
    pub title: String,
    pub description: String,
    pub state: VmPowerState,
    pub memory_mib: u32,
    pub vcpus: u32,
    pub os_type: String,
    pub firmware: String,
    pub chipset: String,
    pub storage: String,
    pub network: String,
    pub display: String,
    pub gpu_assignment: String,
    pub audio: String,
    pub usb: String,
    pub tpm: String,
}
