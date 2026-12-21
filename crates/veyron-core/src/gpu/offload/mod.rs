//! Programs on the primary GPU, through DynamicGPU's `dynamicgpu run`.
//!
//! While Linux has DynamicGPU's primary GPU, DynamicGPU can start one program
//! on it. The desktop stays on the host GPU: only that program's environment
//! changes, and nothing session-wide. Veyron sets no rendering setting itself.
//! It checks what it can see, then asks `dynamicgpu run` to start the program;
//! DynamicGPU repeats its own checks under its lock and adds the vendor's
//! settings.
//!
//! Every process a started program creates inherits [`MARKER`]. `veyron-gpu`
//! finds them by it, the GPUs window lists them, and a transfer of the GPU to
//! a virtual machine is refused while any of them runs (see
//! [`crate::gpu::passthrough`]).
//!
//! The vendor parts are separate modules. Only NVIDIA is implemented, because
//! only NVIDIA has been tried on real hardware, by DynamicGPU. AMD and Intel
//! are prepared and refused.

mod amd;
mod intel;
mod nvidia;

use crate::error::{Error, Result};
use crate::gpu::device::{GpuDevice, GpuInventory, StartedProgram, Vendor, VFIO_DRIVER};
use crate::gpu::handoff::OpenTransfer;
use crate::gpu::journal::TransferStage;
use crate::gpu::passthrough::{first_blocker, Check, Support};
use crate::ids::PciAddress;
use crate::integration::{
    DynamicGpuSelection, ObservedGpuOwner, OffloadAvailability, OffloadEnd, OffloadRequest,
    OffloadStarted, OwnershipReport, ROLE_SETUP,
};
use crate::runtime::AppRuntime;

/// Set by `dynamicgpu run` to the address of the GPU the program was started
/// on, and inherited by everything the program starts.
pub const MARKER: &str = "DYNAMICGPU_OFFLOAD";

/// How far a vendor is supported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffloadState {
    /// DynamicGPU implements it, and it was tried on real hardware.
    Verified,
    /// Prepared only. DynamicGPU refuses, and so does Veyron.
    NotImplemented,
}

/// A device file the vendor's driver needs, besides the render node.
#[derive(Debug)]
pub struct RequiredNode {
    pub label: &'static str,
    pub matches: fn(&str) -> bool,
}

/// What one vendor needs to render a single program on its GPU.
#[derive(Debug)]
pub struct VendorOffload {
    pub vendor: Vendor,
    pub state: OffloadState,
    /// Linux drivers with which programs can be started on the GPU.
    pub drivers: &'static [&'static str],
    pub nodes: &'static [RequiredNode],
    /// What is known about it, in the words of the window.
    pub note: &'static str,
}

const OTHER: VendorOffload = VendorOffload {
    vendor: Vendor::Other,
    state: OffloadState::NotImplemented,
    drivers: &[],
    nodes: &[],
    note: "DynamicGPU starts programs only on NVIDIA primary GPUs.",
};

/// The vendor part for a GPU's maker.
pub fn for_vendor(vendor: Vendor) -> &'static VendorOffload {
    match vendor {
        Vendor::Nvidia => &nvidia::NVIDIA,
        Vendor::Amd => &amd::AMD,
        Vendor::Intel => &intel::INTEL,
        Vendor::Other => &OTHER,
    }
}

/// Everything Veyron can look at before it asks DynamicGPU.
#[derive(Debug, Clone, Copy)]
pub struct OffloadSituation<'a> {
    pub inventory: &'a GpuInventory,
    pub gpu: &'a GpuDevice,
    pub available: &'a OffloadAvailability,
    pub selection: Option<&'a DynamicGpuSelection>,
    /// Who has the GPU according to DynamicGPU.
    pub owner: Option<&'a OwnershipReport>,
    pub open: &'a OpenTransfer,
}

/// Whether a program can be started on `situation.gpu` now. Changes nothing.
/// DynamicGPU checks again, under its lock, before it starts anything.
pub fn checks(situation: &OffloadSituation<'_>) -> Vec<Check> {
    let gpu = situation.gpu;
    let vendor = for_vendor(gpu.maker());
    // The role first: on the desktop's own GPU nothing else matters.
    let mut checks = vec![check_roles(situation.selection, gpu)];
    checks.push(check_vendor(vendor));
    checks.push(check_dynamicgpu(situation));
    checks.push(check_owner(situation, vendor));
    if vendor.state == OffloadState::Verified {
        checks.push(check_nodes(gpu, vendor));
    }
    checks
}

fn check_vendor(vendor: &VendorOffload) -> Check {
    const TITLE: &str = "GPU vendor";
    match vendor.state {
        OffloadState::Verified => Check::new(TITLE, Support::Supported, vendor.note),
        OffloadState::NotImplemented => Check::blocking(TITLE, Support::Unsupported, vendor.note),
    }
}

fn check_dynamicgpu(situation: &OffloadSituation<'_>) -> Check {
    const TITLE: &str = "DynamicGPU";
    match situation.available {
        OffloadAvailability::Available { simulated, .. }
            if *simulated != situation.inventory.simulated =>
        {
            Check::blocking(
                TITLE,
                Support::Unsupported,
                "Simulated and real hardware must not be combined.",
            )
        }
        OffloadAvailability::Available { program, .. } => Check::new(
            TITLE,
            Support::Supported,
            format!(
                "{program} starts the program as you, not as root, and checks the GPU again first."
            ),
        ),
        OffloadAvailability::Unavailable { reason } => {
            Check::blocking(TITLE, Support::NeedsConfiguration, reason.clone())
        }
    }
}

fn check_roles(selection: Option<&DynamicGpuSelection>, gpu: &GpuDevice) -> Check {
    const TITLE: &str = "GPU roles";
    let Some(selection) = selection else {
        return Check::blocking(
            TITLE,
            Support::NeedsConfiguration,
            "DynamicGPU's GPU roles could not be read.",
        );
    };
    let is = |role: Option<&crate::integration::RoleGpu>| {
        role.is_some_and(|role| role.address == gpu.pci_address)
    };
    if is(selection.host.as_ref()) {
        return Check::blocking(
            TITLE,
            Support::Unsupported,
            "This GPU keeps the Linux desktop. Programs use it already, without DynamicGPU.",
        );
    }
    if !selection.roles_confirmed {
        return Check::blocking(
            TITLE,
            Support::NeedsConfiguration,
            format!("DynamicGPU's GPU roles are not confirmed. {ROLE_SETUP}"),
        );
    }
    match &selection.primary {
        Some(primary) if primary.address == gpu.pci_address => Check::new(
            TITLE,
            Support::Supported,
            "This is DynamicGPU's confirmed primary GPU.",
        ),
        Some(primary) => Check::blocking(
            TITLE,
            Support::Unsupported,
            format!(
                "DynamicGPU starts programs only on its primary GPU, {} at {}.",
                primary.name, primary.address
            ),
        ),
        None => Check::blocking(
            TITLE,
            Support::NeedsConfiguration,
            "DynamicGPU has no primary GPU.",
        ),
    }
}

fn check_owner(situation: &OffloadSituation<'_>, vendor: &VendorOffload) -> Check {
    const TITLE: &str = "Owner";
    let gpu = situation.gpu;
    let devices = gpu.passthrough_addresses();
    let refuse = |detail: String| Check::blocking(TITLE, Support::NeedsConfiguration, detail);
    match situation.open {
        OpenTransfer::None => {}
        OpenTransfer::Running => {
            return refuse("A GPU transfer is running right now. Wait for it to finish.".into())
        }
        OpenTransfer::Unreadable(reason) => return refuse(reason.clone()),
        OpenTransfer::WithGuest(record) | OpenTransfer::Attention(record)
            if record.concerns(&devices) =>
        {
            return refuse(format!(
                "The GPU was transferred to {} and is not back with Linux. Return it first with Return GPU to host.",
                record.vm_name
            ))
        }
        OpenTransfer::WithGuest(_) | OpenTransfer::Attention(_) => {}
    }
    let away: Vec<String> = gpu
        .passthrough_functions()
        .iter()
        .filter(|function| {
            function.driver.is_none() || function.driver.as_deref() == Some(VFIO_DRIVER)
        })
        .map(|function| {
            format!(
                "{} uses {}",
                function.address,
                function.driver.as_deref().unwrap_or("no driver")
            )
        })
        .collect();
    if !away.is_empty() {
        return refuse(format!(
            "Linux does not have the whole GPU: {}. While the virtual machine side has it, programs cannot start on it. Return it first.",
            away.join(", ")
        ));
    }
    match situation.owner {
        Some(report) if report.owner != ObservedGpuOwner::Host => {
            return refuse(format!(
                "DynamicGPU reports the owner as {}: {}.",
                report.owner.label().to_lowercase(),
                report.detail.trim_end_matches('.')
            ))
        }
        _ => {}
    }
    let driver = gpu.current_driver.as_deref().unwrap_or("no driver");
    if vendor.state == OffloadState::Verified && !vendor.drivers.contains(&driver) {
        return Check::blocking(
            TITLE,
            Support::Unsupported,
            format!(
                "The GPU uses {driver}, but programs can only start on it with {}.",
                vendor.drivers.join(" or ")
            ),
        );
    }
    Check::new(
        TITLE,
        Support::Supported,
        format!("Linux has the GPU, on its {driver} driver."),
    )
}

fn check_nodes(gpu: &GpuDevice, vendor: &VendorOffload) -> Check {
    const TITLE: &str = "Device files";
    let present = |matches: &dyn Fn(&str) -> bool| {
        gpu.device_nodes
            .iter()
            .find(|node| node.present && matches(&node.path))
    };
    let mut found = Vec::new();
    let mut missing = Vec::new();
    match present(&|path| path.starts_with("/dev/dri/renderD")) {
        Some(node) => found.push(node.path.clone()),
        None => missing.push("a render device (/dev/dri/renderD…)"),
    }
    for required in vendor.nodes {
        match present(&required.matches) {
            Some(node) => found.push(node.path.clone()),
            None => missing.push(required.label),
        }
    }
    if missing.is_empty() {
        Check::new(
            TITLE,
            Support::Supported,
            format!("{} are there.", found.join(", ")),
        )
    } else {
        Check::blocking(
            TITLE,
            Support::NeedsConfiguration,
            format!(
                "Missing: {}. The driver has not made them, so programs cannot use the GPU. Check that the {} driver is loaded.",
                missing.join(", "),
                vendor.drivers.join(" or ")
            ),
        )
    }
}

/// Whether a program can start on one GPU now, and what runs there already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffloadReview {
    pub gpu: PciAddress,
    pub title: String,
    pub checks: Vec<Check>,
    /// Programs started on this GPU that still run.
    pub started: Vec<StartedProgram>,
}

impl OffloadReview {
    pub fn allowed(&self) -> bool {
        first_blocker(&self.checks).is_none()
    }

    /// Why a program cannot start, in one sentence.
    pub fn blocker(&self) -> Option<String> {
        first_blocker(&self.checks)
            .map(|check| format!("{}: {}", check.title, check.detail.trim_end_matches('.')))
    }
}

/// "glxgears (PID 12), vkcube (PID 15)"
pub fn list(programs: &[StartedProgram]) -> String {
    programs
        .iter()
        .map(|program| format!("{} (PID {})", program.name, program.pid))
        .collect::<Vec<_>>()
        .join(", ")
}

impl AppRuntime {
    /// Check whether a program can be started on `gpu`. Changes nothing.
    pub fn review_offload(&self, gpu: &PciAddress) -> Result<OffloadReview> {
        let open = self.open_transfer();
        self.review_offload_with(gpu, &open)
    }

    fn review_offload_with(&self, gpu: &PciAddress, open: &OpenTransfer) -> Result<OffloadReview> {
        let inventory = self.gpu_manager().inventory()?;
        let device = inventory
            .find(gpu)
            .ok_or_else(|| Error::OffloadRefused(format!("GPU {gpu} is not in this computer")))?;
        let available = self.dynamic_gpu().offload();
        let selection = self.dynamic_gpu().selection();
        let owner = self
            .dynamic_gpu()
            .ownership(&device.passthrough_addresses())
            .ok();
        let checks = checks(&OffloadSituation {
            inventory: &inventory,
            gpu: device,
            available: &available,
            selection: selection.as_ref(),
            owner: owner.as_ref(),
            open,
        });
        Ok(OffloadReview {
            gpu: gpu.clone(),
            title: device.title(),
            checks,
            started: device.started.clone(),
        })
    }

    /// Start one program on `gpu` with `dynamicgpu run`, after checking again.
    ///
    /// Veyron's transfers take the same lock first and check for started
    /// programs while they hold it, so a transfer and a start never overlap
    /// within Veyron. DynamicGPU's own lock does the same for its switches and
    /// for Veyron's transfer scripts.
    pub fn start_offloaded(
        &self,
        gpu: &PciAddress,
        command: Vec<String>,
        ended: Box<dyn FnOnce(OffloadEnd) + Send>,
    ) -> Result<OffloadStarted> {
        if command.first().is_none_or(|program| program.is_empty()) {
            return Err(Error::OffloadRefused("no program was given".into()));
        }
        let (_lock, open) = match self.transfer_journal() {
            None => (None, OpenTransfer::None),
            Some(journal) => {
                let lock = journal.lock().map_err(|_| {
                    Error::OffloadRefused(
                        "a GPU transfer is running right now; wait for it to finish".into(),
                    )
                })?;
                // The lock is ours, so the record is read directly.
                let open = match journal.load()? {
                    None => OpenTransfer::None,
                    Some(record) if record.stage == TransferStage::WithGuest => {
                        OpenTransfer::WithGuest(record)
                    }
                    Some(record) => OpenTransfer::Attention(record),
                };
                (Some(lock), open)
            }
        };
        let review = self.review_offload_with(gpu, &open)?;
        if let Some(reason) = review.blocker() {
            return Err(Error::OffloadRefused(format!(
                "{reason}; nothing was started"
            )));
        }
        self.dynamic_gpu().start_program(
            &OffloadRequest {
                gpu: gpu.clone(),
                command,
            },
            ended,
        )
    }
}
