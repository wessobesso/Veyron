use std::ffi::OsString;
use std::path::PathBuf;

use veyron_core::gpu::journal::TransferJournal;
use veyron_core::integration::DynamicGpuIntegration;
use veyron_core::AppRuntime;
use veyron_gpu::SysfsGpuManager;
use veyron_ipc::DynamicGpuProgram;
use veyron_virt::{DisconnectedHypervisor, LibvirtHypervisor};

/// Wire the production adapters.
///
/// Libvirt is the default hypervisor. Set `VEYRON_DISCONNECTED=1` to keep the
/// disconnected fallback. DynamicGPU is optional. The main window
/// looks for it in the background; nothing of it keeps running.
pub fn bootstrap() -> AppRuntime {
    let vms: Box<dyn veyron_core::vm::VmManager> =
        if std::env::var("VEYRON_DISCONNECTED").ok().as_deref() == Some("1") {
            Box::new(DisconnectedHypervisor)
        } else {
            Box::new(LibvirtHypervisor::new())
        };

    // Programs started on the GPU write their output here, one file each.
    let dynamicgpu =
        DynamicGpuProgram::new().with_output_folder(TransferJournal::default_folder("programs"));
    dynamicgpu.set_location(dynamicgpu_location(
        std::env::var_os("VEYRON_DYNAMICGPU"),
        &veyron_core::prefs::load_preferences().dynamicgpu_path,
    ));

    let runtime = AppRuntime::new(vms, Box::new(SysfsGpuManager::new()), Box::new(dynamicgpu));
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

/// The saved folder, or `None` to search. The variable is for development.
fn dynamicgpu_location(variable: Option<OsString>, saved: &str) -> Option<PathBuf> {
    variable
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| (!saved.is_empty()).then(|| PathBuf::from(saved)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamicgpu_needs_no_variable() {
        assert_eq!(dynamicgpu_location(None, ""), None);
        assert_eq!(dynamicgpu_location(Some("".into()), ""), None);
        assert_eq!(dynamicgpu_location(None, "/a"), Some("/a".into()));
        assert_eq!(
            dynamicgpu_location(Some("/b".into()), "/a"),
            Some("/b".into())
        );
    }
}
