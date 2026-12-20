use veyron_core::AppRuntime;
use veyron_gpu::DisconnectedGpuManager;
use veyron_ipc::AbsentDynamicGpu;
use veyron_virt::{DisconnectedHypervisor, LibvirtHypervisor};

/// Wire the production adapters.
///
/// Libvirt is the default hypervisor. Set `VEYRON_DISCONNECTED=1` to keep the
/// disconnected fallback. DynamicGPU is optional: the absent adapter is the
/// default, and Veyron still starts as a VM manager without it.
pub fn bootstrap() -> AppRuntime {
    let vms: Box<dyn veyron_core::vm::VmManager> =
        if std::env::var("VEYRON_DISCONNECTED").ok().as_deref() == Some("1") {
            Box::new(DisconnectedHypervisor)
        } else {
            Box::new(LibvirtHypervisor::new())
        };

    AppRuntime::new(
        vms,
        Box::new(DisconnectedGpuManager),
        Box::new(AbsentDynamicGpu),
    )
}
