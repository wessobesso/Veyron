use crate::error::Result;
use crate::ids::{PciAddress, VmId};
use crate::status::BackendReadiness;

/// Veyron-side view of whether the independent DynamicGPU project can be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DynamicGpuAvailability {
    /// DynamicGPU is not installed, not running, or intentionally unused.
    Absent { reason: String },
    /// A future adapter detected DynamicGPU, but the published API is not
    /// connected yet.
    PresentUnconnected { reason: String },
    /// Reserved for a later adapter that speaks DynamicGPU's real API.
    Connected,
}

impl DynamicGpuAvailability {
    pub fn is_usable(&self) -> bool {
        matches!(self, Self::Connected)
    }
}

/// Capabilities Veyron may later consume from DynamicGPU.
///
/// Field values stay unknown until DynamicGPU publishes an integration API.
/// Veyron must not invent command names, transports, or message formats here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicGpuCapabilities {
    pub ownership_handoff: Option<bool>,
    pub host_restore: Option<bool>,
    pub status_query: Option<bool>,
}

impl DynamicGpuCapabilities {
    pub fn unknown() -> Self {
        Self {
            ownership_handoff: None,
            host_restore: None,
            status_query: None,
        }
    }
}

/// Observed ownership of a GPU from Veyron's point of view.
///
/// These labels describe Veyron's needs. They are not a DynamicGPU protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservedGpuOwner {
    Unknown,
    Host,
    Guest,
    Transitioning,
}

/// Request Veyron would make when a VM uses dynamic GPU handoff.
///
/// This is an application intent. An adapter will later translate it to
/// whatever API DynamicGPU actually publishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuHandoffIntent {
    QueryStatus {
        devices: Vec<PciAddress>,
    },
    PrepareForGuest {
        vm_id: VmId,
        devices: Vec<PciAddress>,
    },
    RestoreToHost {
        devices: Vec<PciAddress>,
    },
}

/// Outcome of a handoff intent after a real adapter exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuHandoffOutcome {
    pub owner: ObservedGpuOwner,
    pub detail: String,
}

/// Optional integration port for the independent DynamicGPU project.
///
/// Veyron remains a complete VM manager when this port reports absence.
/// Permanent GPU passthrough does not go through this trait.
pub trait DynamicGpuIntegration: Send + Sync {
    fn readiness(&self) -> BackendReadiness;

    fn availability(&self) -> DynamicGpuAvailability;

    fn capabilities(&self) -> DynamicGpuCapabilities;

    /// Submit a Veyron-level handoff intent.
    ///
    /// Phase 1 adapters never contact DynamicGPU and always return an error.
    fn submit(&self, intent: &GpuHandoffIntent) -> Result<GpuHandoffOutcome>;
}
