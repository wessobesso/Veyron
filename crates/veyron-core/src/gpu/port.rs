use crate::error::Result;
use crate::gpu::device::GpuInventory;
use crate::status::BackendReadiness;

/// Host GPU inventory port.
///
/// Implementations only read. Binding or unbinding drivers is no part of this
/// port; runtime ownership transfer belongs to DynamicGPU when that optional
/// integration is used.
pub trait GpuManager: Send + Sync {
    fn readiness(&self) -> BackendReadiness;

    fn inventory(&self) -> Result<GpuInventory>;
}
