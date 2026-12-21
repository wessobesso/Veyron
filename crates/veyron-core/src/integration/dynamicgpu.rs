use std::path::PathBuf;

use crate::error::Result;
use crate::gpu::device::Vendor;
use crate::gpu::journal::TransferLock;
use crate::ids::PciAddress;
use crate::status::BackendReadiness;

/// Veyron-side view of whether the independent DynamicGPU project can be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DynamicGpuAvailability {
    /// Nobody looked for DynamicGPU yet.
    Unchecked,
    /// DynamicGPU is not installed.
    Absent { reason: String },
    /// DynamicGPU is installed but cannot transfer a GPU for Veyron.
    PresentUnconnected { reason: String },
    /// DynamicGPU can transfer a GPU, and Veyron knows how to ask it.
    Connected(DynamicGpuInfo),
}

/// The way DynamicGPU moves a GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferEngine {
    /// The older transfer scripts. Physically verified, on one computer.
    Scripts,
    /// The `dynamicgpu` program with its per-vendor switching. Only its
    /// hardware test build can change a device.
    Program,
}

impl TransferEngine {
    pub fn label(self) -> &'static str {
        match self {
            Self::Scripts => "transfer scripts",
            Self::Program => "dynamicgpu program",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicGpuInfo {
    pub version: String,
    pub program: String,
    /// The GPU functions that it can transfer.
    pub devices: Vec<PciAddress>,
    /// A test program that never touches hardware.
    pub simulated: bool,
    /// The ways it can move them, preferred first.
    pub engines: Vec<TransferEngine>,
}

impl DynamicGpuAvailability {
    pub fn is_usable(&self) -> bool {
        matches!(self, Self::Connected(_))
    }

    /// One or two words for a status line.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Unchecked => "checking…",
            Self::Absent { .. } => "not found",
            Self::PresentUnconnected { .. } => "cannot be used",
            Self::Connected(info) if info.simulated => "ready (simulated)",
            Self::Connected(_) => "ready",
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::Unchecked => "Not checked yet".into(),
            Self::Absent { reason } | Self::PresentUnconnected { reason } => reason.clone(),
            Self::Connected(info) => format!(
                "Version {} at {}{}; transfers with its {}",
                info.version,
                info.program,
                if info.simulated { " (simulated)" } else { "" },
                info.engines
                    .iter()
                    .map(|engine| engine.label())
                    .collect::<Vec<_>>()
                    .join(" or ")
            ),
        }
    }

    pub fn readiness(&self) -> BackendReadiness {
        match self {
            Self::Connected(_) => BackendReadiness::Ready,
            Self::Unchecked | Self::PresentUnconnected { .. } => BackendReadiness::NotConnected {
                reason: self.describe(),
            },
            Self::Absent { reason } => BackendReadiness::Unavailable {
                reason: reason.clone(),
            },
        }
    }
}

/// One of the three parts that DynamicGPU chooses independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImplementationPart {
    /// The processor: is the IOMMU isolating devices?
    Platform,
    /// Keeps the Linux desktop on the host GPU.
    HostGpu,
    /// Moves the primary GPU to the virtual machine and back.
    Switching,
}

impl ImplementationPart {
    pub fn label(self) -> &'static str {
        match self {
            Self::Platform => "Platform",
            Self::HostGpu => "Host GPU",
            Self::Switching => "Switching",
        }
    }
}

/// The implementation that DynamicGPU picked for one part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImplementationMatch {
    pub part: ImplementationPart,
    /// `None` when DynamicGPU has no implementation for this hardware.
    pub vendor: Option<Vendor>,
    /// May change real devices in this build of DynamicGPU.
    pub available: bool,
    /// Has passed simulated tests only.
    pub simulated: bool,
}

impl ImplementationMatch {
    pub fn describe(&self) -> String {
        match self.vendor {
            None => "none".into(),
            Some(vendor) if self.available => vendor.label().into(),
            Some(vendor) if self.simulated => {
                format!("{} (simulated only, off in this build)", vendor.label())
            }
            Some(vendor) => format!("{} (not written yet)", vendor.label()),
        }
    }
}

/// Where DynamicGPU stands on this hardware, from most to least severe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SelectionStatus {
    /// Outside its scope, or ruled out by the hardware or a known problem.
    Unsupported,
    /// The user must say which GPU stays with the host.
    RolesUnclear,
    /// The implementation exists but cannot change devices in this build.
    NotImplemented,
    /// Something on this computer must be changed first.
    ActionNeeded,
    RolesUnconfirmed,
    /// Verified before, but the kernel, a driver, or firmware changed since.
    RevalidationRequired,
    /// Never verified on this hardware. Only a supervised trial may switch.
    Unverified,
    Verified,
}

impl SelectionStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unsupported => "not supported",
            Self::RolesUnclear => "GPU roles are unclear",
            Self::NotImplemented => "this build cannot switch",
            Self::ActionNeeded => "something needs changing first",
            Self::RolesUnconfirmed => "GPU roles are not confirmed",
            Self::RevalidationRequired => "must be verified again",
            Self::Unverified => "not verified on this hardware",
            Self::Verified => "verified",
        }
    }

    /// A switch may run: freely when verified, otherwise only as a trial.
    pub fn may_switch(self) -> bool {
        self == Self::Verified || self.needs_trial()
    }

    /// DynamicGPU runs such a switch only as a supervised hardware trial.
    pub fn needs_trial(self) -> bool {
        matches!(self, Self::Unverified | Self::RevalidationRequired)
    }
}

/// A GPU in one of the two roles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleGpu {
    pub address: PciAddress,
    pub name: String,
    pub vendor: Vendor,
}

/// Where the GPU roles are confirmed. DynamicGPU's menu asks for them on its
/// first launch; Veyron only reads them and never confirms them itself.
pub const ROLE_SETUP: &str = "Start DynamicGPU to confirm them: sudo ./dynamicgpu in its folder, \
     or sudo dynamicgpu menu if it is installed. Its first launch shows the GPU that stays \
     with Linux and the one that moves to the virtual machine. Veyron does not change them.";

/// What DynamicGPU found and chose: detect, then select, then check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicGpuSelection {
    pub cpu: Vendor,
    /// Keeps the Linux desktop.
    pub host: Option<RoleGpu>,
    /// Moves to the virtual machine.
    pub primary: Option<RoleGpu>,
    pub roles_confirmed: bool,
    pub implementations: Vec<ImplementationMatch>,
    pub status: SelectionStatus,
    /// Everything in the way, not just the first thing.
    pub reasons: Vec<String>,
    /// Kernel, driver, or firmware changes since the hardware was verified.
    pub changes: Vec<String>,
    /// The hardware was verified with the transfer scripts, not the program.
    pub verified_with_scripts: bool,
    /// The functions that move with the primary GPU, the GPU first.
    pub primary_devices: Vec<PciAddress>,
    /// This build of the program can change devices.
    pub can_switch: bool,
}

impl DynamicGpuSelection {
    /// For example "Intel + Intel + NVIDIA": platform, host GPU, switching.
    pub fn combination(&self) -> String {
        [
            ImplementationPart::Platform,
            ImplementationPart::HostGpu,
            ImplementationPart::Switching,
        ]
        .iter()
        .map(|part| {
            self.implementations
                .iter()
                .find(|item| item.part == *part)
                .and_then(|item| item.vendor)
                .map_or("none", Vendor::label)
        })
        .collect::<Vec<_>>()
        .join(" + ")
    }
}

/// Who has the GPU according to DynamicGPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservedGpuOwner {
    Unknown,
    Host,
    /// Bound to the passthrough driver, whether a guest runs or not.
    Guest,
    Transitioning,
}

impl ObservedGpuOwner {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::Host => "Host",
            Self::Guest => "Passthrough driver",
            Self::Transitioning => "Being transferred",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnershipReport {
    pub owner: ObservedGpuOwner,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    ToGuest,
    ToHost,
}

impl TransferDirection {
    pub fn owner(self) -> ObservedGpuOwner {
        match self {
            Self::ToGuest => ObservedGpuOwner::Guest,
            Self::ToHost => ObservedGpuOwner::Host,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRequest {
    /// Names the transfer in logs. Empty for a preflight.
    pub operation: String,
    pub direction: TransferDirection,
    pub devices: Vec<PciAddress>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreflightResult {
    Passed,
    Warning,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightCheck {
    pub title: String,
    pub result: PreflightResult,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferPreflight {
    pub checks: Vec<PreflightCheck>,
    /// Present only if DynamicGPU allows the transfer.
    pub token: Option<String>,
}

/// How a transfer ended according to DynamicGPU. Veyron still checks the
/// drivers itself before it believes any of this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferEnd {
    /// The requested owner has the GPU and its use was verified.
    Completed { detail: String },
    /// The transfer failed and the previous owner has a usable GPU again.
    RolledBack { detail: String },
    /// The GPU is in another state, or nobody knows.
    Unknown { detail: String },
    /// The program was never started.
    NotStarted { detail: String },
    /// No result in time. The program keeps running and must not be ended.
    StillRunning { detail: String },
}

/// Optional integration port for the independent DynamicGPU project.
///
/// Veyron remains a complete VM manager when this port reports absence.
/// Permanent GPU passthrough does not go through this trait.
pub trait DynamicGpuIntegration: Send + Sync {
    /// Where DynamicGPU is. `None` searches for it. Takes effect with `probe`.
    fn set_location(&self, _location: Option<PathBuf>) {}

    /// The last known availability. Never runs DynamicGPU.
    fn availability(&self) -> DynamicGpuAvailability;

    /// Look for DynamicGPU again. May take seconds.
    fn probe(&self) -> DynamicGpuAvailability;

    /// What DynamicGPU detected and selected at the last probe. Also known
    /// when it cannot transfer, which is then explained by it.
    fn selection(&self) -> Option<DynamicGpuSelection> {
        None
    }

    /// Who has the GPU. Also works with a DynamicGPU that cannot transfer.
    fn ownership(&self, devices: &[PciAddress]) -> Result<OwnershipReport>;

    /// Ask whether a transfer is possible. Changes nothing.
    fn preflight(&self, request: &TransferRequest) -> Result<TransferPreflight>;

    /// Transfer the GPU. The lock has to stay taken for as long as the
    /// DynamicGPU process lives, even if Veyron ends.
    fn transfer(
        &self,
        request: &TransferRequest,
        token: &str,
        lock: &TransferLock,
        progress: &mut dyn FnMut(String),
    ) -> TransferEnd;
}
