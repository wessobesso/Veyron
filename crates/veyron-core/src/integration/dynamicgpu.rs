use std::path::PathBuf;

use crate::error::Result;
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
    /// DynamicGPU has its transfer scripts, and Veyron knows them.
    Connected(DynamicGpuInfo),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicGpuInfo {
    pub version: String,
    pub program: String,
    /// The functions of the one GPU that it can transfer.
    pub devices: Vec<PciAddress>,
    /// A test program that never touches hardware.
    pub simulated: bool,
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
                "Version {} at {}{}",
                info.version,
                info.program,
                if info.simulated { " (simulated)" } else { "" }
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
