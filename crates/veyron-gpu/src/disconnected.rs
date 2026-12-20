use veyron_core::error::{Error, Result};
use veyron_core::gpu::assignment::GpuAssignment;
use veyron_core::gpu::device::GpuDevice;
use veyron_core::gpu::GpuManager;
use veyron_core::status::{BackendKind, BackendReadiness};
use veyron_core::vm::config::VmConfig;

const PHASE1_REASON: &str = "GPU inventory and assignment planning are reserved for a later phase";

/// GPU manager used until host discovery is implemented.
#[derive(Debug, Default)]
pub struct DisconnectedGpuManager;

impl GpuManager for DisconnectedGpuManager {
    fn readiness(&self) -> BackendReadiness {
        BackendReadiness::NotConnected {
            reason: PHASE1_REASON.to_string(),
        }
    }

    fn list_gpus(&self) -> Result<Vec<GpuDevice>> {
        Err(Error::BackendNotReady {
            backend: BackendKind::Gpu,
            reason: PHASE1_REASON.to_string(),
        })
    }

    fn plan_assignment(&self, _config: &VmConfig) -> Result<GpuAssignment> {
        Err(Error::BackendNotReady {
            backend: BackendKind::Gpu,
            reason: PHASE1_REASON.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnected_gpu_manager_refuses_inventory() {
        let manager = DisconnectedGpuManager;
        assert!(manager.list_gpus().is_err());
    }
}
