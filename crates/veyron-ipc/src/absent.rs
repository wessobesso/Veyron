use veyron_core::error::{Error, Result};
use veyron_core::integration::{
    DynamicGpuAvailability, DynamicGpuCapabilities, DynamicGpuIntegration, GpuHandoffIntent,
    GpuHandoffOutcome,
};
use veyron_core::status::BackendReadiness;

const ABSENT_REASON: &str =
    "DynamicGPU is optional and is not connected; Veyron does not assume a DynamicGPU API";

/// Default DynamicGPU adapter. Veyron remains fully usable for VM management
/// while this adapter is active.
#[derive(Debug, Default)]
pub struct AbsentDynamicGpu;

impl DynamicGpuIntegration for AbsentDynamicGpu {
    fn readiness(&self) -> BackendReadiness {
        BackendReadiness::Unavailable {
            reason: ABSENT_REASON.to_string(),
        }
    }

    fn availability(&self) -> DynamicGpuAvailability {
        DynamicGpuAvailability::Absent {
            reason: ABSENT_REASON.to_string(),
        }
    }

    fn capabilities(&self) -> DynamicGpuCapabilities {
        DynamicGpuCapabilities::unknown()
    }

    fn submit(&self, _intent: &GpuHandoffIntent) -> Result<GpuHandoffOutcome> {
        Err(Error::DynamicGpuUnavailable(ABSENT_REASON.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::ids::PciAddress;

    #[test]
    fn absent_adapter_never_claims_dynamicgpu() {
        let adapter = AbsentDynamicGpu;
        assert!(!adapter.availability().is_usable());
        assert!(adapter
            .submit(&GpuHandoffIntent::QueryStatus {
                devices: vec![PciAddress::new(0, 2, 0, 0)],
            })
            .is_err());
    }
}
