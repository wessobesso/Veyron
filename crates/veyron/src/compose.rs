use veyron_core::gpu::journal::TransferJournal;
use veyron_core::AppRuntime;
use veyron_gpu::SysfsGpuManager;
use veyron_ipc::DynamicGpuProgram;
use veyron_virt::{DisconnectedHypervisor, LibvirtHypervisor};

/// Wire the production adapters.
///
/// Libvirt is the default hypervisor. Set `VEYRON_DISCONNECTED=1` to keep the
/// disconnected fallback. DynamicGPU is optional: nothing is run until the
/// GPUs window looks for it.
pub fn bootstrap() -> AppRuntime {
    let vms: Box<dyn veyron_core::vm::VmManager> =
        if std::env::var("VEYRON_DISCONNECTED").ok().as_deref() == Some("1") {
            Box::new(DisconnectedHypervisor)
        } else {
            Box::new(LibvirtHypervisor::new())
        };

    let runtime = AppRuntime::new(
        vms,
        Box::new(SysfsGpuManager::new()),
        Box::new(DynamicGpuProgram::new()),
    );
    // Records of simulated hardware must not block the real one.
    let folder = if cfg!(debug_assertions) && std::env::var_os("VEYRON_GPU_TEST_ROOT").is_some() {
        "gpu-transfer-simulated"
    } else {
        "gpu-transfer"
    };
    match TransferJournal::default_folder(folder) {
        Some(folder) => runtime.with_transfer_journal(TransferJournal::new(folder)),
        None => runtime,
    }
}
