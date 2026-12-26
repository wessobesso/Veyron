//! Rules for assigning a host GPU to one virtual machine permanently.
//!
//! Veyron only changes the virtual machine definition. It never binds or
//! unbinds host drivers, and it never edits boot or kernel configuration.

use crate::error::{Error, Result};
use crate::gpu::device::{
    FunctionKind, GpuDevice, GpuInventory, GpuRole, IommuState, VfioState, VFIO_DRIVER,
};
use crate::ids::{PciAddress, VmId};
use crate::integration::{
    DynamicGpuAvailability, DynamicGpuSelection, SelectionStatus, TransferEngine,
};
use crate::vm::config::{Chipset, FirmwareKind};
use crate::vm::state::VmPowerState;

/// Result of one compatibility check, from best to worst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Support {
    Supported,
    /// Cannot be known without trying it, or could not be read.
    Unverified,
    NeedsConfiguration,
    Unsupported,
}

impl Support {
    pub fn label(self) -> &'static str {
        match self {
            Self::Supported => "Supported",
            Self::Unverified => "Not verified",
            Self::NeedsConfiguration => "Requires configuration",
            Self::Unsupported => "Unsupported",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub title: String,
    pub support: Support,
    pub detail: String,
    /// Saving an assignment is refused while this holds.
    pub blocks: bool,
}

impl Check {
    pub(crate) fn new(title: &str, support: Support, detail: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            support,
            detail: detail.into(),
            blocks: false,
        }
    }

    pub(crate) fn blocking(title: &str, support: Support, detail: impl Into<String>) -> Self {
        Self {
            blocks: true,
            ..Self::new(title, support, detail)
        }
    }
}

/// The worst result decides.
pub fn overall(checks: &[Check]) -> Support {
    checks
        .iter()
        .map(|check| check.support)
        .max()
        .unwrap_or(Support::Unverified)
}

pub fn first_blocker(checks: &[Check]) -> Option<&Check> {
    checks.iter().find(|check| check.blocks)
}

/// A host PCI device that a virtual machine definition refers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignedPciDevice {
    pub address: PciAddress,
    /// The definition contains the device. Otherwise Veyron only noted the
    /// wish to assign it.
    pub in_definition: bool,
    /// libvirt takes the device from its host driver when the machine starts.
    pub managed: bool,
}

/// Host PCI devices of one virtual machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmPciAssignment {
    pub vm_id: VmId,
    pub vm_name: String,
    pub connection: String,
    pub state: VmPowerState,
    pub role: GpuRole,
    /// The assignment was saved by Veyron, so Veyron may change it.
    pub saved_by_veyron: bool,
    pub devices: Vec<AssignedPciDevice>,
}

impl VmPciAssignment {
    /// Whether the machine is meant to start with a GPU that DynamicGPU
    /// transfers. One that Veyron saved for permanent passthrough is not, but
    /// may still do so; see `starts_with_transfer`.
    pub fn is_switchable(&self) -> bool {
        (self.role == GpuRole::DynamicHandoff || !self.saved_by_veyron)
            && self.has_whole_definition()
    }

    /// Every device is really in the definition. A GPU for permanent
    /// passthrough and one for runtime switching are defined in the same way;
    /// only Veyron's note about them differs.
    fn has_whole_definition(&self) -> bool {
        !self.devices.is_empty() && self.devices.iter().all(|device| device.in_definition)
    }

    /// The definition has exactly the functions of this GPU, each once.
    pub fn is_exactly(&self, gpu: &GpuDevice) -> bool {
        let functions = gpu.passthrough_addresses();
        self.has_whole_definition()
            && self.devices.len() == functions.len()
            && functions.iter().all(|function| {
                self.devices
                    .iter()
                    .any(|device| device.address == *function)
            })
    }

    pub fn uses(&self, gpu: &GpuDevice) -> bool {
        let functions = gpu.passthrough_addresses();
        self.devices
            .iter()
            .any(|device| functions.contains(&device.address))
    }
}

/// Host PCI devices of every virtual machine that could be read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PciAssignments {
    pub machines: Vec<VmPciAssignment>,
    /// Connections that could not be read, with the reason.
    pub unchecked: Vec<String>,
}

/// Facts about the virtual machine that should receive the GPU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuTarget {
    pub vm_id: VmId,
    pub vm_name: String,
    pub connection: String,
    pub state: VmPowerState,
    pub chipset: Chipset,
    pub firmware: FirmwareKind,
}

/// How the GPU leaves the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignmentMode {
    /// An administrator binds it to the passthrough driver at boot.
    Permanent,
    /// DynamicGPU transfers it when the machine starts and stops.
    Runtime,
}

/// A change of one virtual machine definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuChange {
    Assign {
        vm_id: VmId,
        devices: Vec<PciAddress>,
        mode: AssignmentMode,
    },
    Remove {
        vm_id: VmId,
    },
}

impl GpuChange {
    pub fn vm_id(&self) -> &VmId {
        match self {
            Self::Assign { vm_id, .. } | Self::Remove { vm_id } => vm_id,
        }
    }
}

/// Exactly what a change does to the definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuChangePreview {
    pub added: String,
    pub removed: String,
    /// Identifies the definition that was reviewed.
    pub fingerprint: u64,
}

/// Everything to show before a GPU assignment is saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuReview {
    pub change: GpuChange,
    pub vm_name: String,
    pub connection: String,
    pub gpu: Option<PciAddress>,
    pub checks: Vec<Check>,
    /// Missing when a check refuses the assignment.
    pub preview: Option<GpuChangePreview>,
    pub host_steps: Vec<String>,
}

impl GpuReview {
    /// The machine has the GPU already, and only Veyron's note changes.
    pub fn adopts(&self) -> bool {
        self.preview.is_some()
            && self
                .checks
                .iter()
                .any(|check| check.title == ALREADY_ASSIGNED)
    }

    /// Refused because there is nothing left to assign.
    pub fn is_pointless(&self) -> bool {
        first_blocker(&self.checks).is_some_and(|check| check.title == ALREADY_ASSIGNED)
    }
}

const ALREADY_ASSIGNED: &str = "Already assigned";

/// Whether DynamicGPU can move exactly this GPU. Its own preflight still
/// decides about each transfer.
pub fn can_be_switched(
    inventory: &GpuInventory,
    gpu: &GpuDevice,
    dynamicgpu: &DynamicGpuAvailability,
    selection: Option<&DynamicGpuSelection>,
) -> bool {
    let DynamicGpuAvailability::Connected(info) = dynamicgpu else {
        return false;
    };
    let refused = selection.is_some_and(|selection| {
        matches!(
            selection.status,
            SelectionStatus::Unsupported
                | SelectionStatus::NotImplemented
                | SelectionStatus::Experimental
        )
    });
    info.simulated == inventory.simulated
        && gpu
            .passthrough_addresses()
            .iter()
            .all(|function| info.devices.contains(function))
        && (!refused || info.engines.contains(&TransferEngine::Scripts))
}

/// Whether DynamicGPU has to bring this machine its GPU before it can start.
///
/// That also holds for a GPU that was saved for permanent passthrough, while
/// the host has it: the ordinary start could only refuse. If it is bound to the
/// passthrough driver, as permanent passthrough intends, DynamicGPU has no part
/// in the start.
pub fn starts_with_transfer(
    inventory: &GpuInventory,
    machine: &VmPciAssignment,
    dynamicgpu: &DynamicGpuAvailability,
    selection: Option<&DynamicGpuSelection>,
) -> bool {
    machine.is_switchable()
        || inventory.gpus.iter().any(|gpu| {
            machine.is_exactly(gpu)
                && host_has(gpu)
                && can_be_switched(inventory, gpu, dynamicgpu, selection)
        })
}

/// Every function is on a driver of the host.
fn host_has(gpu: &GpuDevice) -> bool {
    gpu.passthrough_functions()
        .iter()
        .all(|function| function.driver.is_some() && !function.is_ready_for_passthrough())
}

/// How a GPU would leave the host, which decides what is in the way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Departure<'a> {
    /// Bound to the passthrough driver at boot.
    AtBoot,
    /// DynamicGPU moves it, and makes these processes let go of it.
    Switched { releases: &'a [u32] },
}

/// Judge the GPU itself, independent of any virtual machine.
pub fn check_gpu(
    inventory: &GpuInventory,
    gpu: &GpuDevice,
    assignments: &PciAssignments,
    departure: Departure,
) -> Vec<Check> {
    let ready = gpu.is_ready_for_passthrough();
    let mut checks = vec![check_iommu(inventory), check_isolation(inventory, gpu)];
    checks.extend(check_functions(gpu));
    checks.push(check_display(inventory, gpu, ready));
    checks.push(match departure {
        Departure::Switched { .. } if host_has(gpu) => check_switched_driver(gpu),
        _ => check_driver(gpu, ready),
    });
    checks.push(check_vfio(inventory));
    if !ready {
        checks.push(check_processes(
            inventory,
            gpu,
            match departure {
                Departure::AtBoot => &[],
                Departure::Switched { releases } => releases,
            },
        ));
    }
    checks.push(check_reset(gpu));
    if gpu.integrated {
        checks.push(Check::new(
            "Integrated GPU",
            Support::Unverified,
            "This GPU is part of the processor. Passing one through often needs extra steps that Veyron does not check.",
        ));
    }
    if inventory.simulated {
        checks.push(Check::new(
            "Simulated hardware",
            Support::Unverified,
            "This inventory comes from a test folder, not from this computer.",
        ));
    }
    if !assignments.unchecked.is_empty() {
        checks.push(Check::new(
            "Other virtual machines",
            Support::Unverified,
            format!(
                "Could not check for other machines that use this GPU: {}",
                assignments.unchecked.join("; ")
            ),
        ));
    }
    checks
}

/// Judge a machine that is about to receive its GPU through DynamicGPU.
pub(crate) fn check_transfer_target(
    gpu: &GpuDevice,
    target: &GpuTarget,
    assignments: &PciAssignments,
) -> Vec<Check> {
    let mut checks = vec![
        check_running_conflict(gpu, target, assignments),
        check_power(target),
    ];
    // A machine that cannot be seen could be running with this GPU.
    if !assignments.unchecked.is_empty() {
        checks.push(Check::blocking(
            "Other virtual machines",
            Support::Unverified,
            format!(
                "Could not check for other machines that use this GPU: {}",
                assignments.unchecked.join("; ")
            ),
        ));
    }
    checks
}

/// Judge whether the host can give up a GPU while it runs. `releases` are the
/// processes that DynamicGPU makes let go of it.
pub(crate) fn check_transfer_source(
    inventory: &GpuInventory,
    gpu: &GpuDevice,
    releases: &[u32],
) -> Vec<Check> {
    let mut checks = check_runtime_gpu(inventory, gpu);
    let taken: Vec<String> = gpu
        .passthrough_functions()
        .iter()
        .filter(|function| function.driver.is_none() || function.is_ready_for_passthrough())
        .map(|function| {
            format!(
                "{} uses {}",
                function.address,
                function.driver.as_deref().unwrap_or("no driver")
            )
        })
        .collect();
    checks.push(if taken.is_empty() {
        Check::new("Owner", Support::Supported, "The host has the GPU.")
    } else {
        Check::blocking(
            "Owner",
            Support::NeedsConfiguration,
            format!(
                "The host does not have the whole GPU: {}. Runtime switching starts with the GPU on its host drivers.",
                taken.join(", ")
            ),
        )
    });
    let mut processes = check_processes(inventory, gpu, releases);
    processes.blocks = gpu
        .processes
        .iter()
        .any(|process| !releases.contains(&process.pid));
    checks.push(processes);
    checks.push(check_started_programs(inventory, gpu));
    checks
}

/// Programs started on the GPU with `dynamicgpu run`, and everything they
/// started, must have exited, also those that have not opened the GPU yet.
/// Open device files are checked separately and catch the rest.
pub(crate) fn check_started_programs(inventory: &GpuInventory, gpu: &GpuDevice) -> Check {
    const TITLE: &str = "Programs on the GPU";
    if !gpu.started.is_empty() {
        return Check::blocking(
            TITLE,
            Support::NeedsConfiguration,
            format!(
                "Programs started on this GPU with Run on GPU or dynamicgpu run are still running: {}. Close them first; whatever they started counts as well.",
                crate::gpu::offload::list(&gpu.started)
            ),
        );
    }
    if inventory.hidden_processes > 0 {
        return Check::new(
            TITLE,
            Support::Unverified,
            format!(
                "None of your programs was started on this GPU. {} processes of other users could not be checked; DynamicGPU checks them as root before it changes anything.",
                inventory.hidden_processes
            ),
        );
    }
    Check::new(
        TITLE,
        Support::Supported,
        "No program started on this GPU is running.",
    )
}

/// What runtime switching needs from the GPU and the host.
pub(crate) fn check_runtime_gpu(inventory: &GpuInventory, gpu: &GpuDevice) -> Vec<Check> {
    let mut checks = vec![check_iommu(inventory), check_isolation(inventory, gpu)];
    checks.extend(check_functions(gpu));
    checks.push(check_display(inventory, gpu, false));
    checks.push(check_vfio(inventory));
    checks.push(check_reset(gpu));
    checks
}

/// Judge the combination of a GPU and a virtual machine.
pub fn check_target(
    gpu: &GpuDevice,
    target: &GpuTarget,
    assignments: &PciAssignments,
    mode: AssignmentMode,
) -> Vec<Check> {
    let own = |machine: &&VmPciAssignment| {
        machine.vm_id == target.vm_id && machine.connection == target.connection
    };
    let mut checks = vec![match mode {
        AssignmentMode::Permanent => check_conflict(gpu, target, assignments),
        AssignmentMode::Runtime => check_running_conflict(gpu, target, assignments),
    }];
    let occupied = assignments.machines.iter().find(own).filter(|machine| {
        machine.role == GpuRole::DynamicHandoff
            || machine.devices.iter().any(|device| device.in_definition)
    });
    if let Some(machine) = occupied.filter(|machine| machine.is_exactly(gpu)) {
        checks.push(check_existing(machine, mode));
    } else if occupied.is_some() {
        checks.push(Check::blocking(
            "Existing devices",
            Support::Unsupported,
            format!(
                "{} already has other host PCI devices, or only a part of this GPU. Remove them first.",
                target.vm_name
            ),
        ));
    }
    checks.push(check_power(target));
    if target.chipset == Chipset::I440fx {
        checks.push(Check::new(
            "Chipset",
            Support::Unverified,
            "i440FX has no PCI Express. Many GPU drivers expect it; Q35 is the safer choice.",
        ));
    }
    if target.firmware == FirmwareKind::Bios {
        checks.push(Check::new(
            "Firmware",
            Support::Unverified,
            "The machine uses BIOS. Many current GPUs start only with UEFI.",
        ));
    }
    if target.connection.ends_with("/session") {
        checks.push(Check::new(
            "Connection",
            Support::NeedsConfiguration,
            "Machines on qemu:///session run as your user, who normally may not open VFIO devices or lock the memory that passthrough needs. Use qemu:///system to run a machine with a GPU.",
        ));
    }
    checks
}

/// The machine has this GPU already. It is never added a second time.
fn check_existing(machine: &VmPciAssignment, mode: AssignmentMode) -> Check {
    let name = &machine.vm_name;
    let blocking = |detail| Check::blocking(ALREADY_ASSIGNED, Support::Supported, detail);
    match mode {
        AssignmentMode::Permanent => blocking(format!(
            "{name} already has every function of this GPU, so there is nothing to assign. To let DynamicGPU move the GPU, use Start with GPU."
        )),
        AssignmentMode::Runtime if machine.role == GpuRole::DynamicHandoff => {
            blocking(format!("{name} is already set up for runtime switching."))
        }
        AssignmentMode::Runtime if machine.devices.iter().any(|device| device.managed) => {
            blocking(format!(
                "{name} already has this GPU, managed by libvirt (managed='yes'). Veyron does not take over such a definition."
            ))
        }
        AssignmentMode::Runtime => Check::new(
            ALREADY_ASSIGNED,
            Support::Supported,
            format!(
                "{name} already has every function of this GPU with managed='no'. The devices stay exactly as they are; only Veyron's note about them changes."
            ),
        ),
    }
}

fn check_conflict(gpu: &GpuDevice, target: &GpuTarget, assignments: &PciAssignments) -> Check {
    let own = |machine: &&VmPciAssignment| {
        machine.vm_id == target.vm_id && machine.connection == target.connection
    };
    let others: Vec<String> = assignments
        .machines
        .iter()
        .filter(|machine| !own(machine) && machine.uses(gpu))
        .map(|machine| format!("{} ({})", machine.vm_name, machine.connection))
        .collect();
    if others.is_empty() {
        Check::new(
            "Assignment",
            Support::Supported,
            "No other virtual machine that Veyron can see uses this GPU.",
        )
    } else {
        Check::blocking(
            "Assignment",
            Support::Unsupported,
            format!(
                "Already assigned to {}. A GPU can belong to one virtual machine.",
                others.join(", ")
            ),
        )
    }
}

/// With runtime switching several definitions may contain the GPU, but only one
/// machine may use it at a time.
fn check_running_conflict(
    gpu: &GpuDevice,
    target: &GpuTarget,
    assignments: &PciAssignments,
) -> Check {
    let (off, on): (Vec<_>, Vec<_>) = assignments
        .machines
        .iter()
        .filter(|machine| {
            (&machine.vm_id, &machine.connection) != (&target.vm_id, &target.connection)
                && machine.uses(gpu)
        })
        .partition(|machine| machine.state == VmPowerState::ShutOff);
    let names = |machines: &[&VmPciAssignment]| {
        machines
            .iter()
            .map(|machine| machine.vm_name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !on.is_empty() {
        Check::blocking(
            "Assignment",
            Support::Unsupported,
            format!("{} uses this GPU and is not powered off.", names(&on)),
        )
    } else if !off.is_empty() {
        Check::new(
            "Assignment",
            Support::Supported,
            format!("{} also has this GPU, but is powered off.", names(&off)),
        )
    } else {
        Check::new(
            "Assignment",
            Support::Supported,
            "No other virtual machine that Veyron can see uses this GPU.",
        )
    }
}

fn check_power(target: &GpuTarget) -> Check {
    if target.state == VmPowerState::ShutOff {
        Check::new(
            "Power state",
            Support::Supported,
            format!("{} is powered off.", target.vm_name),
        )
    } else {
        Check::blocking(
            "Power state",
            Support::NeedsConfiguration,
            format!(
                "{} must be powered off, without a saved state.",
                target.vm_name
            ),
        )
    }
}

fn check_vfio(inventory: &GpuInventory) -> Check {
    match inventory.vfio {
        VfioState::Loaded => Check::new(
            "Passthrough driver",
            Support::Supported,
            format!("{VFIO_DRIVER} is loaded."),
        ),
        VfioState::Installed => Check::new(
            "Passthrough driver",
            Support::Supported,
            format!("{VFIO_DRIVER} is installed but not loaded."),
        ),
        VfioState::Missing => Check::blocking(
            "Passthrough driver",
            Support::NeedsConfiguration,
            format!("The running kernel has no {VFIO_DRIVER} module."),
        ),
    }
}

fn check_iommu(inventory: &GpuInventory) -> Check {
    match inventory.iommu {
        IommuState::Active => Check::new(
            "IOMMU",
            Support::Supported,
            format!("Active, with {} groups.", inventory.iommu_groups),
        ),
        IommuState::Inactive => Check::blocking(
            "IOMMU",
            Support::NeedsConfiguration,
            "Not active. Enable VT-d or AMD-Vi in the firmware setup. Some systems also need a kernel parameter.",
        ),
    }
}

fn check_isolation(inventory: &GpuInventory, gpu: &GpuDevice) -> Check {
    const TITLE: &str = "IOMMU group";
    let Some(group) = gpu.iommu_group else {
        return match inventory.iommu {
            IommuState::Active => Check::blocking(
                TITLE,
                Support::Unsupported,
                "The GPU has no IOMMU group, so it cannot be isolated.",
            ),
            IommuState::Inactive => Check::blocking(
                TITLE,
                Support::NeedsConfiguration,
                "Unknown until the IOMMU is active.",
            ),
        };
    };
    // Bridges stay with the host. VFIO accepts them in the group.
    let foreign: Vec<String> = gpu
        .group_neighbours
        .iter()
        .filter(|device| device.kind != FunctionKind::Bridge)
        .map(|device| device.label())
        .collect();
    if foreign.is_empty() {
        Check::new(
            TITLE,
            Support::Supported,
            format!("Group {group} contains only this GPU and its functions."),
        )
    } else {
        Check::blocking(
            TITLE,
            Support::Unsupported,
            format!(
                "Group {group} also contains {}. The host would lose these devices too.",
                foreign.join(", ")
            ),
        )
    }
}

fn check_functions(gpu: &GpuDevice) -> Vec<Check> {
    const TITLE: &str = "Device functions";
    let functions = gpu.passthrough_functions();
    let listed = functions
        .iter()
        .map(|function| format!("{} {}", function.address, function.kind.label()))
        .collect::<Vec<_>>()
        .join(", ");
    let unusual = functions
        .iter()
        .find(|function| matches!(function.kind, FunctionKind::Other | FunctionKind::Bridge));
    let mut checks = vec![match unusual {
        Some(function) => Check::blocking(
            TITLE,
            Support::Unsupported,
            format!(
                "{} cannot be separated from the GPU, and Veyron does not know whether the host needs it.",
                function.label()
            ),
        ),
        None => Check::new(
            TITLE,
            Support::Supported,
            format!("Assigned together: {listed}."),
        ),
    }];
    if functions
        .iter()
        .any(|function| function.kind == FunctionKind::Usb)
    {
        checks.push(Check::new(
            "USB ports",
            Support::Unverified,
            "The GPU includes a USB controller. Devices on its port move to the guest too.",
        ));
    }
    checks
}

fn check_display(inventory: &GpuInventory, gpu: &GpuDevice, ready: bool) -> Check {
    const TITLE: &str = "Host display";
    let names = |outputs: Vec<&crate::gpu::device::DisplayOutput>| {
        outputs
            .iter()
            .map(|output| output.name.clone())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let active: Vec<_> = gpu.outputs.iter().filter(|out| out.enabled).collect();
    if !active.is_empty() {
        return Check::blocking(
            TITLE,
            Support::Unsupported,
            format!("The host desktop is shown through {}.", names(active)),
        );
    }
    if inventory.gpus.len() == 1 {
        return Check::blocking(
            TITLE,
            Support::Unsupported,
            "This is the only GPU of the computer. The host would lose its display.",
        );
    }
    if ready {
        return Check::new(
            TITLE,
            Support::Supported,
            "The host does not use this GPU for its display.",
        );
    }
    if gpu.boot_display {
        return Check::new(
            TITLE,
            Support::Unverified,
            "The computer started with this GPU. The host may need it for the boot screen and console.",
        );
    }
    let connected: Vec<_> = gpu.outputs.iter().filter(|out| out.connected).collect();
    if !connected.is_empty() {
        return Check::new(
            TITLE,
            Support::Unverified,
            format!(
                "A monitor is connected to {} but shows no picture from the host now.",
                names(connected)
            ),
        );
    }
    if gpu.outputs.is_empty() {
        return Check::new(
            TITLE,
            Support::Unverified,
            "The driver reports no display outputs, so their use is unknown.",
        );
    }
    Check::new(
        TITLE,
        Support::Supported,
        format!(
            "No monitor is connected to {}.",
            names(gpu.outputs.iter().collect())
        ),
    )
}

fn check_driver(gpu: &GpuDevice, ready: bool) -> Check {
    const TITLE: &str = "Host driver";
    if ready {
        return Check::new(
            TITLE,
            Support::Supported,
            format!("Every function is bound to {VFIO_DRIVER}."),
        );
    }
    let bound = gpu
        .passthrough_functions()
        .iter()
        .filter(|function| !function.is_ready_for_passthrough())
        .map(|function| {
            format!(
                "{} uses {}",
                function.address,
                function.driver.as_deref().unwrap_or("no driver")
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut detail = format!(
        "{bound}. The machine cannot start until {VFIO_DRIVER} has every function. Veyron does not detach host drivers."
    );
    if let Some((address, driver)) = gpu.passthrough_functions().iter().find_map(|function| {
        let pinned = function.driver_override.as_ref()?;
        (pinned != VFIO_DRIVER).then_some((&function.address, pinned))
    }) {
        detail.push_str(&format!(
            " Something on this computer pins {address} to {driver}."
        ));
    }
    Check::new(TITLE, Support::NeedsConfiguration, detail)
}

/// The host has the GPU, which is where runtime switching begins.
fn check_switched_driver(gpu: &GpuDevice) -> Check {
    let bound = gpu
        .passthrough_functions()
        .iter()
        .map(|function| {
            format!(
                "{} uses {}",
                function.address,
                function.driver.as_deref().unwrap_or("no driver")
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    Check::new(
        "Host driver",
        Support::Supported,
        format!(
            "{bound}. The host has the GPU, and DynamicGPU moves it to {VFIO_DRIVER} with Start with GPU. Only permanent passthrough without DynamicGPU needs {VFIO_DRIVER} from the boot on."
        ),
    )
}

fn check_processes(inventory: &GpuInventory, gpu: &GpuDevice, releases: &[u32]) -> Check {
    const TITLE: &str = "Host programs";
    let (released, kept): (Vec<_>, Vec<_>) = gpu
        .processes
        .iter()
        .partition(|process| releases.contains(&process.pid));
    let names = |processes: &[&crate::gpu::device::GpuProcess]| {
        processes
            .iter()
            .map(|process| format!("{} ({})", process.name, process.pid))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !kept.is_empty() {
        return Check::new(
            TITLE,
            Support::NeedsConfiguration,
            format!("The GPU is open in {}.", names(&kept)),
        );
    }
    if !released.is_empty() {
        let mut detail = format!(
            "DynamicGPU makes {} let go of the GPU during a switch. Nothing has to be closed for that.",
            names(&released)
        );
        if inventory.hidden_processes > 0 {
            detail.push_str(&format!(
                " {} processes of other users could not be checked; DynamicGPU checks them as root.",
                inventory.hidden_processes
            ));
        }
        return Check::new(
            TITLE,
            if inventory.hidden_processes > 0 {
                Support::Unverified
            } else {
                Support::Supported
            },
            detail,
        );
    }
    if inventory.hidden_processes > 0 {
        return Check::new(
            TITLE,
            Support::Unverified,
            format!(
                "None of your programs use the GPU. {} processes of other users could not be checked.",
                inventory.hidden_processes
            ),
        );
    }
    Check::new(
        TITLE,
        Support::Supported,
        "No program has the GPU open now.",
    )
}

fn check_reset(gpu: &GpuDevice) -> Check {
    const TITLE: &str = "Reset";
    let methods = gpu
        .functions
        .iter()
        .find(|function| function.address == gpu.pci_address)
        .map(|function| function.reset_methods.join(", "))
        .unwrap_or_default();
    if methods.is_empty() {
        Check::new(
            TITLE,
            Support::Unverified,
            "The kernel offers no reset for this GPU. It may work only once until the computer restarts.",
        )
    } else {
        Check::new(
            TITLE,
            Support::Unverified,
            format!(
                "The kernel lists: {methods}. Whether the GPU recovers from it was not tested."
            ),
        )
    }
}

/// What an administrator has to do on the host. Veyron only shows this.
pub fn host_steps(inventory: &GpuInventory, gpu: &GpuDevice) -> Vec<String> {
    if gpu.is_ready_for_passthrough() {
        return Vec::new();
    }
    let functions = gpu.passthrough_functions();
    let mut steps = Vec::new();
    if inventory.iommu == IommuState::Inactive {
        steps.push("Enable the IOMMU (VT-d or AMD-Vi) in the firmware setup.".to_string());
    }
    if let Some(pinned) = functions
        .iter()
        .find_map(|function| function.driver_override.as_ref())
        .filter(|driver| *driver != VFIO_DRIVER)
    {
        steps.push(format!(
            "Find out which program pins this GPU to {pinned}, and resolve that first. Two tools must not control the same GPU."
        ));
    }
    let mut ids: Vec<String> = functions.iter().map(|function| function.ids()).collect();
    ids.dedup();
    let addresses = gpu.passthrough_addresses();
    let shared = inventory.gpus.iter().any(|other| {
        other.pci_address != gpu.pci_address
            && other.functions.iter().any(|function| {
                !addresses.contains(&function.address) && ids.contains(&function.ids())
            })
    });
    if shared {
        steps.push(format!(
            "Bind {} to {VFIO_DRIVER} at boot by address. Another GPU has the same device IDs, so binding by ID would take both.",
            addresses
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" and ")
        ));
    } else {
        steps.push(format!(
            "Bind the GPU to {VFIO_DRIVER} at boot, for example with the module option: options {VFIO_DRIVER} ids={}",
            ids.join(",")
        ));
    }
    steps.push(
        "Restart the computer and refresh this window. The host cannot use the GPU afterwards."
            .to_string(),
    );
    steps
}

/// Refuse to start a machine unless its GPU already left the host.
///
/// Nothing is bound or unbound here. A definition that makes libvirt take the
/// device from the host is refused, because that could stop the desktop.
pub fn require_ready_to_start(
    inventory: &GpuInventory,
    machine: &VmPciAssignment,
    assignments: &PciAssignments,
) -> Result<()> {
    require_startable_definition(machine)?;
    require_ready(inventory, machine, assignments)
}

/// The part of the start check that needs only the host.
pub(crate) fn require_ready(
    inventory: &GpuInventory,
    machine: &VmPciAssignment,
    assignments: &PciAssignments,
) -> Result<()> {
    let refuse = |reason: String| Err(Error::GpuRefused(reason));
    if inventory.simulated && !machine.devices.is_empty() {
        return refuse("simulated hardware cannot be used to start a virtual machine".into());
    }
    let mut remaining: Vec<&PciAddress> = machine.devices.iter().map(|dev| &dev.address).collect();
    for gpu in inventory.gpus.iter().filter(|gpu| machine.uses(gpu)) {
        let functions = gpu.passthrough_functions();
        if let Some(missing) = functions
            .iter()
            .find(|function| !remaining.contains(&&function.address))
        {
            return refuse(format!(
                "the definition lacks {}, which belongs to the same GPU; remove the GPU and assign it again",
                missing.label()
            ));
        }
        remaining.retain(|address| !functions.iter().any(|item| item.address == **address));
        let blocker = [
            check_iommu(inventory),
            check_isolation(inventory, gpu),
            check_display(inventory, gpu, gpu.is_ready_for_passthrough()),
        ]
        .into_iter()
        .chain(check_functions(gpu))
        .find(|check| check.blocks);
        if let Some(blocker) = blocker {
            return refuse(format!(
                "the GPU cannot be used: {}",
                blocker.detail.trim_end_matches('.')
            ));
        }
        if let Some(function) = functions
            .iter()
            .find(|function| !function.is_ready_for_passthrough())
        {
            return refuse(format!(
                "{} still belongs to the host ({}); Veyron does not detach host drivers. With DynamicGPU, use Start with GPU in the GPUs window; otherwise bind it to {VFIO_DRIVER} first",
                function.address,
                function.driver.as_deref().unwrap_or("no driver")
            ));
        }
        if let Some(other) = assignments.machines.iter().find(|other| {
            (&other.vm_id, &other.connection) != (&machine.vm_id, &machine.connection)
                && other.state.is_active()
                && other.uses(gpu)
        }) {
            return refuse(format!(
                "the GPU is in use by virtual machine {}",
                other.vm_name
            ));
        }
    }
    if let Some(address) = remaining.first() {
        return refuse(format!(
            "host PCI device {address} is not a GPU that Veyron found on this computer"
        ));
    }
    Ok(())
}

/// Refuse a machine that cannot receive its GPU through DynamicGPU.
///
/// A definition that Veyron did not write is allowed here, also if libvirt
/// manages the device: the GPU is on the passthrough driver before the start,
/// so libvirt finds nothing to take from the host. So is a GPU that was saved
/// for permanent passthrough: its devices are defined in the same way.
pub fn require_switchable(machine: &VmPciAssignment) -> Result<()> {
    if machine.has_whole_definition() {
        return Ok(());
    }
    require_startable_definition(machine)?;
    Err(Error::GpuRefused(format!(
        "{} is not set up for runtime switching",
        machine.vm_name
    )))
}

/// The part of the start check that needs only the definition.
pub fn require_startable_definition(machine: &VmPciAssignment) -> Result<()> {
    if machine.role == GpuRole::DynamicHandoff && machine.devices.is_empty() {
        return Err(Error::GpuRefused(
            "this virtual machine is marked for runtime switching but has no GPU; remove the mark in the GPUs window".into(),
        ));
    }
    if machine.devices.iter().any(|device| !device.in_definition) {
        return Err(Error::GpuRefused(
            "a host GPU was requested for this virtual machine but never added to its definition; assign or remove it in the GPU window".into(),
        ));
    }
    if machine.devices.iter().any(|device| device.managed) {
        return Err(Error::GpuRefused(
            "this definition tells libvirt to take a PCI device from its host driver, which can stop the host desktop; with DynamicGPU, use Start with GPU in the GPUs window".into(),
        ));
    }
    if !machine.devices.is_empty() && !machine.saved_by_veyron {
        return Err(Error::GpuRefused(
            "the host PCI devices of this virtual machine were not assigned by Veyron, so it does not start it".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::device::{DisplayOutput, GpuProcess, PciFunction};

    fn function(address: &str, kind: FunctionKind, group: u32, driver: &str) -> PciFunction {
        PciFunction {
            address: PciAddress::parse(address).unwrap(),
            vendor_id: 0x10de,
            device_id: 0x2d00
                + u16::from(PciAddress::parse(address).unwrap().function)
                + 16 * u16::from(PciAddress::parse(address).unwrap().bus),
            kind,
            name: "Device".into(),
            driver: (!driver.is_empty()).then(|| driver.to_string()),
            driver_override: None,
            available_drivers: Vec::new(),
            iommu_group: Some(group),
            reset_methods: vec!["flr".into()],
            linked_to_gpu: false,
        }
    }

    fn gpu(bus: &str, group: u32, driver: &str) -> GpuDevice {
        let address = format!("0000:{bus}:00.0");
        GpuDevice {
            pci_address: PciAddress::parse(&address).unwrap(),
            vendor: "NVIDIA".into(),
            product: "Test".into(),
            current_driver: Some(driver.into()),
            iommu_group: Some(group),
            vendor_id: 0x10de,
            device_id: 0x2d00,
            integrated: false,
            boot_display: false,
            functions: vec![
                function(&address, FunctionKind::Display, group, driver),
                function(
                    &format!("0000:{bus}:00.1"),
                    FunctionKind::Audio,
                    group,
                    driver,
                ),
            ],
            group_neighbours: Vec::new(),
            outputs: vec![DisplayOutput {
                name: "HDMI-A-1".into(),
                connected: false,
                enabled: false,
            }],
            processes: Vec::new(),
            started: Vec::new(),
            device_nodes: Vec::new(),
            capabilities: Vec::new(),
        }
    }

    fn inventory(gpus: Vec<GpuDevice>) -> GpuInventory {
        GpuInventory {
            iommu: IommuState::Active,
            iommu_groups: 20,
            vfio: VfioState::Loaded,
            gpus,
            hidden_processes: 0,
            simulated: false,
        }
    }

    fn target() -> GpuTarget {
        GpuTarget {
            vm_id: VmId::new("mine"),
            vm_name: "mine".into(),
            connection: "qemu:///system".into(),
            state: VmPowerState::ShutOff,
            chipset: Chipset::Q35,
            firmware: FirmwareKind::Uefi,
        }
    }

    fn machine(id: &str, devices: &[&str], managed: bool) -> VmPciAssignment {
        VmPciAssignment {
            vm_id: VmId::new(id),
            vm_name: id.into(),
            connection: "qemu:///system".into(),
            state: VmPowerState::ShutOff,
            role: GpuRole::PermanentPassthrough,
            saved_by_veyron: !managed,
            devices: devices
                .iter()
                .map(|address| AssignedPciDevice {
                    address: PciAddress::parse(address).unwrap(),
                    in_definition: true,
                    managed,
                })
                .collect(),
        }
    }

    fn find<'a>(checks: &'a [Check], title: &str) -> &'a Check {
        checks.iter().find(|check| check.title == title).unwrap()
    }

    #[test]
    fn detection_alone_is_never_reported_as_supported() {
        let host = inventory(vec![gpu("02", 12, "vfio-pci"), gpu("03", 13, "amdgpu")]);
        let checks = check_gpu(
            &host,
            &host.gpus[0],
            &PciAssignments::default(),
            Departure::AtBoot,
        );
        assert!(first_blocker(&checks).is_none());
        // The reset stays unproven even for a GPU that is fully prepared.
        assert_eq!(overall(&checks), Support::Unverified);
        assert_eq!(find(&checks, "Reset").support, Support::Unverified);
    }

    #[test]
    fn a_gpu_with_a_host_driver_can_be_saved_but_needs_configuration() {
        let mut host = inventory(vec![gpu("02", 12, "nvidia"), gpu("03", 13, "amdgpu")]);
        host.gpus[0].functions[0].driver_override = Some("nvidia".into());
        host.gpus[0].processes = vec![GpuProcess {
            pid: 7,
            name: "kwin_wayland".into(),
            device_nodes: vec!["card0".into()],
        }];
        let checks = check_gpu(
            &host,
            &host.gpus[0],
            &PciAssignments::default(),
            Departure::AtBoot,
        );
        assert!(first_blocker(&checks).is_none());
        assert_eq!(overall(&checks), Support::NeedsConfiguration);
        assert!(find(&checks, "Host driver").detail.contains("pins"));
        assert!(find(&checks, "Host programs").detail.contains("kwin"));
        let steps = host_steps(&host, &host.gpus[0]);
        assert!(steps[0].contains("pins this GPU to nvidia"));
        assert!(steps[1].contains("ids=10de:2d20,10de:2d21"));
    }

    #[test]
    fn a_switched_gpu_may_be_with_the_host() {
        let mut host = inventory(vec![gpu("02", 12, "nvidia"), gpu("03", 13, "amdgpu")]);
        let process = |pid, name: &str| GpuProcess {
            pid,
            name: name.into(),
            device_nodes: Vec::new(),
        };
        host.gpus[0].processes = vec![process(1654, "wireplumber")];
        let judge = |host: &GpuInventory, departure| {
            check_gpu(host, &host.gpus[0], &PciAssignments::default(), departure)
        };
        let checks = judge(&host, Departure::AtBoot);
        for title in ["Host driver", "Host programs"] {
            assert_eq!(find(&checks, title).support, Support::NeedsConfiguration);
        }
        let switched = Departure::Switched { releases: &[1654] };
        let checks = judge(&host, switched);
        for title in ["Host driver", "Host programs"] {
            assert_eq!(find(&checks, title).support, Support::Supported);
        }
        assert!(find(&checks, "Host driver")
            .detail
            .contains("Start with GPU"));
        // What could not be read is not called free.
        host.hidden_processes = 3;
        let checks = judge(&host, switched);
        assert_eq!(find(&checks, "Host programs").support, Support::Unverified);
        // Another program has to be closed.
        host.gpus[0].processes.push(process(7, "game"));
        let checks = judge(&host, switched);
        let programs = find(&checks, "Host programs");
        assert_eq!(programs.support, Support::NeedsConfiguration);
        assert!(programs.detail.contains("game (7)"));
        // A GPU that is only partly with the host is not a normal start.
        host.gpus[0].functions[1].driver = Some(VFIO_DRIVER.into());
        let checks = judge(&host, switched);
        assert_eq!(
            find(&checks, "Host driver").support,
            Support::NeedsConfiguration
        );
    }

    #[test]
    fn identical_gpus_are_not_bound_by_id() {
        let mut host = inventory(vec![gpu("02", 12, "nvidia"), gpu("03", 13, "nvidia")]);
        for item in &mut host.gpus {
            for function in &mut item.functions {
                function.device_id = 0x2d00 + u16::from(function.address.function);
            }
        }
        let steps = host_steps(&host, &host.gpus[0]).join("\n");
        assert!(steps.contains("by address"), "{steps}");
        assert!(!steps.contains("ids="));
    }

    #[test]
    fn the_host_display_is_protected() {
        let mut host = inventory(vec![gpu("02", 12, "nvidia"), gpu("03", 13, "amdgpu")]);
        host.gpus[0].outputs[0].enabled = true;
        let checks = check_gpu(
            &host,
            &host.gpus[0],
            &PciAssignments::default(),
            Departure::AtBoot,
        );
        assert_eq!(first_blocker(&checks).unwrap().title, "Host display");
        assert_eq!(overall(&checks), Support::Unsupported);

        // Also when nothing is known about its outputs, if it is the only one.
        let mut single = inventory(vec![gpu("02", 12, "nvidia")]);
        single.gpus[0].outputs.clear();
        let checks = check_gpu(
            &single,
            &single.gpus[0],
            &PciAssignments::default(),
            Departure::AtBoot,
        );
        assert_eq!(first_blocker(&checks).unwrap().title, "Host display");
    }

    #[test]
    fn shared_groups_are_refused_and_bridges_are_not() {
        let mut host = inventory(vec![gpu("02", 12, "nvidia"), gpu("03", 13, "amdgpu")]);
        let bridge = function("0000:00:01.0", FunctionKind::Bridge, 12, "pcieport");
        host.gpus[0].group_neighbours = vec![bridge];
        let none = PciAssignments::default();
        assert!(
            first_blocker(&check_gpu(&host, &host.gpus[0], &none, Departure::AtBoot)).is_none()
        );
        let disk = function("0000:04:00.0", FunctionKind::Other, 12, "nvme");
        host.gpus[0].group_neighbours.push(disk);
        let checks = check_gpu(&host, &host.gpus[0], &none, Departure::AtBoot);
        let blocker = first_blocker(&checks).unwrap();
        assert_eq!(blocker.title, "IOMMU group");
        assert!(blocker.detail.contains("0000:04:00.0"));
    }

    #[test]
    fn missing_iommu_and_vfio_are_refused() {
        let mut host = inventory(vec![gpu("02", 12, "nvidia"), gpu("03", 13, "amdgpu")]);
        host.iommu = IommuState::Inactive;
        host.gpus[0].iommu_group = None;
        let checks = check_gpu(
            &host,
            &host.gpus[0],
            &PciAssignments::default(),
            Departure::AtBoot,
        );
        assert_eq!(overall(&checks), Support::NeedsConfiguration);
        assert!(find(&checks, "IOMMU").blocks);
        assert!(find(&checks, "IOMMU group").blocks);
        host.iommu = IommuState::Active;
        host.vfio = VfioState::Missing;
        let checks = check_gpu(
            &host,
            &host.gpus[0],
            &PciAssignments::default(),
            Departure::AtBoot,
        );
        assert_eq!(find(&checks, "IOMMU group").support, Support::Unsupported);
        assert!(find(&checks, "Passthrough driver").blocks);
    }

    #[test]
    fn unrelated_functions_of_a_processor_stay_with_the_host() {
        // AMD processors: GPU, its audio, and USB controllers in one slot.
        let mut amd = gpu("05", 20, "amdgpu");
        amd.functions[1].iommu_group = Some(21);
        amd.functions[1].linked_to_gpu = true;
        amd.functions
            .push(function("0000:05:00.3", FunctionKind::Usb, 23, "xhci_hcd"));
        let addresses: Vec<String> = amd
            .passthrough_addresses()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(addresses, ["0000:05:00.0", "0000:05:00.1"]);
        // In the same group it cannot stay behind.
        amd.functions[2].iommu_group = Some(20);
        assert_eq!(amd.passthrough_addresses().len(), 3);
    }

    #[test]
    fn conflicts_are_refused_across_connections() {
        let gpu = gpu("02", 12, "nvidia");
        let mut other = machine("windows", &["0000:02:00.1"], true);
        other.connection = "qemu:///session".into();
        let used = PciAssignments {
            machines: vec![other.clone()],
            unchecked: Vec::new(),
        };
        let checks = check_target(&gpu, &target(), &used, AssignmentMode::Permanent);
        let blocker = first_blocker(&checks).unwrap();
        assert!(blocker.detail.contains("windows (qemu:///session)"));
        // The same identifier on another connection is another machine.
        other.vm_id = target().vm_id;
        let used = PciAssignments {
            machines: vec![other],
            unchecked: Vec::new(),
        };
        assert!(first_blocker(&check_target(
            &gpu,
            &target(),
            &used,
            AssignmentMode::Permanent
        ))
        .is_some());
    }

    #[test]
    fn only_an_empty_powered_off_machine_can_receive_a_gpu() {
        let gpu = gpu("02", 12, "nvidia");
        let none = PciAssignments::default();
        assert!(first_blocker(&check_target(
            &gpu,
            &target(),
            &none,
            AssignmentMode::Permanent
        ))
        .is_none());
        for state in [
            VmPowerState::Running,
            VmPowerState::Paused,
            VmPowerState::Saved,
        ] {
            let mut busy = target();
            busy.state = state;
            assert_eq!(
                first_blocker(&check_target(&gpu, &busy, &none, AssignmentMode::Permanent))
                    .unwrap()
                    .title,
                "Power state"
            );
        }
        let own = PciAssignments {
            machines: vec![machine("mine", &["0000:09:00.0"], false)],
            unchecked: Vec::new(),
        };
        assert_eq!(
            first_blocker(&check_target(
                &gpu,
                &target(),
                &own,
                AssignmentMode::Permanent
            ))
            .unwrap()
            .title,
            "Existing devices"
        );
        let mut session = target();
        session.connection = "qemu:///session".into();
        assert_eq!(
            overall(&check_target(
                &gpu,
                &session,
                &none,
                AssignmentMode::Permanent
            )),
            Support::NeedsConfiguration
        );
    }

    #[test]
    fn start_needs_every_function_on_the_passthrough_driver() {
        let both = ["0000:02:00.0", "0000:02:00.1"];
        let none = PciAssignments::default();
        let mut host = inventory(vec![gpu("02", 12, "vfio-pci"), gpu("03", 13, "amdgpu")]);
        require_ready_to_start(&host, &machine("mine", &both, false), &none).unwrap();

        let refused = |host: &GpuInventory, vm: &VmPciAssignment, all: &PciAssignments| {
            require_ready_to_start(host, vm, all)
                .unwrap_err()
                .to_string()
        };
        // libvirt would take the GPU from the host.
        let managed = machine("mine", &both, true);
        assert!(refused(&host, &managed, &none).contains("host desktop"));
        // Half of the GPU, or a device that is not a GPU.
        assert!(refused(&host, &machine("mine", &both[..1], false), &none).contains("lacks"));
        let foreign = machine("mine", &["0000:07:00.0"], false);
        assert!(refused(&host, &foreign, &none).contains("not a GPU"));
        // Somebody else runs with it.
        let mut other = machine("other", &both, false);
        other.state = VmPowerState::Running;
        let used = PciAssignments {
            machines: vec![other],
            unchecked: Vec::new(),
        };
        assert!(refused(&host, &machine("mine", &both, false), &used).contains("other"));
        // A test folder says nothing about this computer.
        host.simulated = true;
        assert!(refused(&host, &machine("mine", &both, false), &none).contains("simulated"));
        host.simulated = false;
        // One function went back to the host.
        host.gpus[0].functions[1].driver = Some("snd_hda_intel".into());
        assert!(refused(&host, &machine("mine", &both, false), &none).contains("02:00.1"));
    }

    #[test]
    fn incomplete_and_dynamic_definitions_do_not_start() {
        let mut vm = machine("mine", &["0000:02:00.0"], false);
        vm.devices[0].in_definition = false;
        assert!(require_startable_definition(&vm).is_err());
        let mut vm = machine("mine", &[], false);
        vm.role = GpuRole::DynamicHandoff;
        assert!(require_startable_definition(&vm).is_err());
    }
}
