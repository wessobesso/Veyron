use crate::error::Result;
use crate::gpu::assignment::GpuAssignment;
use crate::gpu::device::GpuDevice;
use crate::status::BackendReadiness;
use crate::vm::config::VmConfig;

/// Host GPU management port.
///
/// This port covers inventory and assignment planning for both permanent
/// passthrough and optional dynamic handoff. It does not bind or unbind
/// drivers; runtime ownership transfer belongs to DynamicGPU when that
/// optional integration is used.
pub trait GpuManager: Send + Sync {
    fn readiness(&self) -> BackendReadiness;

    fn list_gpus(&self) -> Result<Vec<GpuDevice>>;

    fn plan_assignment(&self, config: &VmConfig) -> Result<GpuAssignment>;
}
