use crate::ids::PciAddress;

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

/// Maker of a processor or GPU.
///
/// Runtime switching treats the processor, the host GPU, and the moving GPU
/// as three independent facts. None of them is inferred from another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Vendor {
    Intel,
    Amd,
    Nvidia,
    Other,
}

impl Vendor {
    /// From a PCI vendor ID.
    pub fn from_pci_id(id: u16) -> Self {
        match id {
            0x8086 => Self::Intel,
            0x1002 => Self::Amd,
            0x10de => Self::Nvidia,
            _ => Self::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Intel => "Intel",
            Self::Amd => "AMD",
            Self::Nvidia => "NVIDIA",
            Self::Other => "another vendor",
        }
    }
}

/// What a PCI function does, from its class code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionKind {
    Display,
    Audio,
    Usb,
    SerialBus,
    Bridge,
    Other,
}

impl FunctionKind {
    /// `class` is the 24-bit class code that sysfs reports.
    pub fn from_class(class: u32) -> Self {
        match (class >> 16, class >> 8 & 0xff) {
            (0x03, _) => Self::Display,
            (0x04, 0x01 | 0x03) => Self::Audio,
            (0x0c, 0x03) => Self::Usb,
            (0x0c, _) => Self::SerialBus,
            (0x06, _) => Self::Bridge,
            _ => Self::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Display => "display",
            Self::Audio => "audio",
            Self::Usb => "USB controller",
            Self::SerialBus => "serial bus",
            Self::Bridge => "PCI bridge",
            Self::Other => "other device",
        }
    }
}

/// One PCI function, as read from the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PciFunction {
    pub address: PciAddress,
    pub vendor_id: u16,
    pub device_id: u16,
    pub kind: FunctionKind,
    pub name: String,
    pub driver: Option<String>,
    /// Set when something on the host pinned the function to one driver.
    pub driver_override: Option<String>,
    /// Installed kernel modules that claim this device.
    pub available_drivers: Vec<String>,
    pub iommu_group: Option<u32>,
    /// Reset methods that the kernel lists. Not a promise that they work.
    pub reset_methods: Vec<String>,
    /// The kernel links this function to the GPU, as it does for GPU audio.
    pub linked_to_gpu: bool,
}

impl PciFunction {
    pub fn ids(&self) -> String {
        format!("{:04x}:{:04x}", self.vendor_id, self.device_id)
    }

    pub fn is_ready_for_passthrough(&self) -> bool {
        self.driver.as_deref() == Some(VFIO_DRIVER)
    }

    pub fn label(&self) -> String {
        format!("{} {} ({})", self.address, self.name, self.kind.label())
    }
}

/// The host driver that lets a virtual machine use a PCI device.
pub const VFIO_DRIVER: &str = "vfio-pci";

/// A connector of the GPU, such as a laptop panel or an HDMI port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayOutput {
    pub name: String,
    pub connected: bool,
    /// The host shows a picture on it.
    pub enabled: bool,
}

/// A host process that has the GPU open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuProcess {
    pub pid: u32,
    pub name: String,
    pub device_nodes: Vec<String>,
}

/// A process started on a GPU with DynamicGPU's `dynamicgpu run`, or by such a
/// process. It inherits the mark that the launcher sets (see
/// [`crate::gpu::offload::MARKER`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedProgram {
    pub pid: u32,
    pub name: String,
}

/// A file under `/dev` through which programs use a GPU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceNode {
    pub path: String,
    /// The file exists now.
    pub present: bool,
}

/// Host graphics adapter known to Veyron.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuDevice {
    pub pci_address: PciAddress,
    pub vendor: String,
    pub product: String,
    pub current_driver: Option<String>,
    pub iommu_group: Option<u32>,
    pub vendor_id: u16,
    pub device_id: u16,
    /// Part of the processor or chipset, not a separate card.
    pub integrated: bool,
    /// The firmware started the computer with this GPU.
    pub boot_display: bool,
    /// The GPU and the functions that belong to it, lowest address first.
    pub functions: Vec<PciFunction>,
    /// Everything else in the GPU's IOMMU group.
    pub group_neighbours: Vec<PciFunction>,
    pub outputs: Vec<DisplayOutput>,
    pub processes: Vec<GpuProcess>,
    /// Running programs that were started on this GPU with `dynamicgpu run`,
    /// whether they have opened it yet or not. Only processes whose
    /// environment could be read are known; see `hidden_processes`.
    pub started: Vec<StartedProgram>,
    /// The device files of this GPU that the kernel announces.
    pub device_nodes: Vec<DeviceNode>,
    pub capabilities: Vec<(String, String)>,
}

impl GpuDevice {
    pub fn title(&self) -> String {
        format!("{} {}", self.vendor, self.product)
    }

    /// The maker, from the PCI vendor ID rather than the display name.
    pub fn maker(&self) -> Vendor {
        Vendor::from_pci_id(self.vendor_id)
    }

    /// The functions a virtual machine has to receive together.
    ///
    /// Functions of the same slot that are isolated on their own and not linked
    /// to the GPU stay with the host. AMD processors, for example, place USB
    /// controllers next to the GPU.
    pub fn passthrough_functions(&self) -> Vec<&PciFunction> {
        self.functions
            .iter()
            .filter(|function| {
                function.address == self.pci_address
                    || function.kind == FunctionKind::Display
                    || function.linked_to_gpu
                    || (function.iommu_group.is_some() && function.iommu_group == self.iommu_group)
            })
            .collect()
    }

    pub fn passthrough_addresses(&self) -> Vec<PciAddress> {
        self.passthrough_functions()
            .into_iter()
            .map(|function| function.address.clone())
            .collect()
    }

    /// Every function already belongs to the passthrough driver.
    pub fn is_ready_for_passthrough(&self) -> bool {
        self.passthrough_functions()
            .iter()
            .all(|function| function.is_ready_for_passthrough())
    }
}

/// Whether the IOMMU protects host memory from assigned devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IommuState {
    Active,
    Inactive,
}

/// Whether the kernel can hand PCI devices to virtual machines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfioState {
    Loaded,
    Installed,
    Missing,
}

/// Read-only view of the host's GPUs and passthrough support.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuInventory {
    pub iommu: IommuState,
    pub iommu_groups: u32,
    pub vfio: VfioState,
    pub gpus: Vec<GpuDevice>,
    /// Processes of other users, whose open devices and environment cannot
    /// be read.
    pub hidden_processes: u32,
    /// The data comes from a test folder and not from this computer.
    pub simulated: bool,
}

impl GpuInventory {
    pub fn find(&self, address: &PciAddress) -> Option<&GpuDevice> {
        self.gpus.iter().find(|gpu| gpu.pci_address == *address)
    }
}
