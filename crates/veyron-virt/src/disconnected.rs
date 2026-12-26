use veyron_core::error::{Error, Result};
use veyron_core::ids::VmId;
use veyron_core::status::{BackendKind, BackendReadiness};
use veyron_core::vm::config::VmConfig;
use veyron_core::vm::console::ConsoleEndpoint;
use veyron_core::vm::state::{VmDetails, VmPowerState, VmSummary};
use veyron_core::vm::VmManager;

const DISCONNECTED_REASON: &str = "the disconnected hypervisor is active; libvirt is not in use";

/// Hypervisor adapter used as a graceful fallback when libvirt is unavailable
/// or when tests need a backend that never contacts a hypervisor.
#[derive(Debug, Default)]
pub struct DisconnectedHypervisor;

impl DisconnectedHypervisor {
    fn not_ready<T>(&self, operation: &'static str) -> Result<T> {
        let _ = operation;
        Err(Error::BackendNotReady {
            backend: BackendKind::Virtualization,
            reason: DISCONNECTED_REASON.to_string(),
        })
    }
}

impl VmManager for DisconnectedHypervisor {
    fn readiness(&self) -> BackendReadiness {
        BackendReadiness::NotConnected {
            reason: DISCONNECTED_REASON.to_string(),
        }
    }

    fn uri(&self) -> Option<String> {
        None
    }

    fn connect(&self, _uri: &str) -> Result<()> {
        self.not_ready("connect")
    }

    fn disconnect(&self) {}

    fn list_vms(&self) -> Result<Vec<VmSummary>> {
        self.not_ready("list_vms")
    }

    fn get_details(&self, _id: &VmId) -> Result<VmDetails> {
        self.not_ready("get_details")
    }

    fn guest_information(&self, _id: &VmId) -> Result<veyron_core::guest::GuestInformation> {
        self.not_ready("guest_information")
    }

    fn get_config(&self, _id: &VmId) -> Result<VmConfig> {
        self.not_ready("get_config")
    }

    fn define_vm(&self, _config: &VmConfig) -> Result<()> {
        self.not_ready("define_vm")
    }

    fn create_vm(
        &self,
        _request: &veyron_core::vm::VmCreateRequest,
    ) -> Result<veyron_core::vm::VmCreateOutcome> {
        self.not_ready("create_vm")
    }

    fn vm_removal_preview(&self, _id: &VmId) -> Result<veyron_core::vm::VmRemovalPreview> {
        self.not_ready("vm_removal_preview")
    }

    fn undefine_vm(&self, _request: &veyron_core::vm::RemoveVmRequest) -> Result<()> {
        self.not_ready("undefine_vm")
    }

    fn discard_saved_state(
        &self,
        _request: &veyron_core::vm::DiscardSavedStateRequest,
    ) -> Result<()> {
        self.not_ready("discard_saved_state")
    }

    fn power_state(&self, _id: &VmId) -> Result<VmPowerState> {
        self.not_ready("power_state")
    }

    fn start_vm(&self, _id: &VmId) -> Result<()> {
        self.not_ready("start_vm")
    }

    fn shutdown_vm(&self, _id: &VmId) -> Result<()> {
        self.not_ready("shutdown_vm")
    }

    fn force_stop_vm(&self, _id: &VmId) -> Result<()> {
        self.not_ready("force_stop_vm")
    }

    fn pause_vm(&self, _id: &VmId) -> Result<()> {
        self.not_ready("pause_vm")
    }

    fn resume_vm(&self, _id: &VmId) -> Result<()> {
        self.not_ready("resume_vm")
    }

    fn console_endpoint(&self, _id: &VmId) -> Result<ConsoleEndpoint> {
        self.not_ready("console_endpoint")
    }

    fn get_settings(&self, _id: &VmId) -> Result<veyron_core::vm::VmSettings> {
        self.not_ready("get_settings")
    }

    fn update_settings(&self, _update: &veyron_core::vm::VmSettingsUpdate) -> Result<()> {
        self.not_ready("update_settings")
    }

    fn list_storage_pools(&self) -> Result<Vec<veyron_core::storage::StoragePoolSummary>> {
        self.not_ready("list_storage_pools")
    }

    fn list_storage_volumes(
        &self,
        _pool: &str,
    ) -> Result<Vec<veyron_core::storage::StorageVolumeSummary>> {
        self.not_ready("list_storage_volumes")
    }

    fn vm_storage(&self, _id: &VmId) -> Result<veyron_core::storage::VmStorageInventory> {
        self.not_ready("vm_storage")
    }

    fn create_volume(
        &self,
        _request: &veyron_core::storage::CreateVolumeRequest,
    ) -> Result<veyron_core::storage::StorageVolumeSummary> {
        self.not_ready("create_volume")
    }

    fn resize_volume(
        &self,
        _request: &veyron_core::storage::ResizeVolumeRequest,
    ) -> Result<veyron_core::storage::StorageVolumeSummary> {
        self.not_ready("resize_volume")
    }

    fn delete_volume(&self, _request: &veyron_core::storage::DeleteVolumeRequest) -> Result<()> {
        self.not_ready("delete_volume")
    }

    fn attach_disk(
        &self,
        _request: &veyron_core::storage::AttachDiskRequest,
    ) -> Result<veyron_core::storage::VmStorageInventory> {
        self.not_ready("attach_disk")
    }

    fn detach_disk(
        &self,
        _request: &veyron_core::storage::DetachDiskRequest,
    ) -> Result<veyron_core::storage::VmStorageInventory> {
        self.not_ready("detach_disk")
    }

    fn add_cdrom(
        &self,
        _request: &veyron_core::storage::AddCdromRequest,
    ) -> Result<veyron_core::storage::VmStorageInventory> {
        self.not_ready("add_cdrom")
    }

    fn remove_cdrom(
        &self,
        _request: &veyron_core::storage::RemoveCdromRequest,
    ) -> Result<veyron_core::storage::VmStorageInventory> {
        self.not_ready("remove_cdrom")
    }

    fn attach_iso(
        &self,
        _request: &veyron_core::storage::AttachIsoRequest,
    ) -> Result<veyron_core::storage::VmStorageInventory> {
        self.not_ready("attach_iso")
    }

    fn detach_iso(
        &self,
        _request: &veyron_core::storage::DetachIsoRequest,
    ) -> Result<veyron_core::storage::VmStorageInventory> {
        self.not_ready("detach_iso")
    }

    fn list_networks(&self) -> Result<Vec<veyron_core::network::VirtualNetworkSummary>> {
        self.not_ready("list_networks")
    }

    fn get_network(&self, _name: &str) -> Result<veyron_core::network::VirtualNetworkSummary> {
        self.not_ready("get_network")
    }

    fn repair_network(&self, _name: &str) -> Result<veyron_core::network::VirtualNetworkSummary> {
        self.not_ready("repair_network")
    }

    fn list_host_bridges(&self) -> Result<Vec<veyron_core::network::HostBridge>> {
        self.not_ready("list_host_bridges")
    }

    fn create_network(
        &self,
        _request: &veyron_core::network::CreateNetworkRequest,
    ) -> Result<veyron_core::network::VirtualNetworkSummary> {
        self.not_ready("create_network")
    }

    fn update_network(
        &self,
        _request: &veyron_core::network::UpdateNetworkRequest,
    ) -> Result<veyron_core::network::VirtualNetworkSummary> {
        self.not_ready("update_network")
    }

    fn start_network(
        &self,
        _request: &veyron_core::network::StartNetworkRequest,
    ) -> Result<veyron_core::network::VirtualNetworkSummary> {
        self.not_ready("start_network")
    }

    fn stop_network(
        &self,
        _request: &veyron_core::network::StopNetworkRequest,
    ) -> Result<veyron_core::network::VirtualNetworkSummary> {
        self.not_ready("stop_network")
    }

    fn delete_network(&self, _request: &veyron_core::network::DeleteNetworkRequest) -> Result<()> {
        self.not_ready("delete_network")
    }

    fn vm_nics(&self, _id: &VmId) -> Result<veyron_core::network::VmNicInventory> {
        self.not_ready("vm_nics")
    }

    fn attach_nic(
        &self,
        _request: &veyron_core::network::AttachNicRequest,
    ) -> Result<veyron_core::network::VmNicInventory> {
        self.not_ready("attach_nic")
    }

    fn detach_nic(
        &self,
        _request: &veyron_core::network::DetachNicRequest,
    ) -> Result<veyron_core::network::VmNicInventory> {
        self.not_ready("detach_nic")
    }

    fn update_nic(
        &self,
        _request: &veyron_core::network::UpdateNicRequest,
    ) -> Result<veyron_core::network::VmNicInventory> {
        self.not_ready("update_nic")
    }

    fn apply_nic_changes(
        &self,
        _request: &veyron_core::network::ApplyNicChangesRequest,
    ) -> Result<veyron_core::network::VmNicInventory> {
        self.not_ready("apply_nic_changes")
    }

    fn list_snapshots(&self, _id: &VmId) -> Result<veyron_core::snapshot::SnapshotInventory> {
        self.not_ready("list_snapshots")
    }

    fn create_snapshot(
        &self,
        _request: &veyron_core::snapshot::CreateSnapshotRequest,
    ) -> Result<veyron_core::snapshot::SnapshotInventory> {
        self.not_ready("create_snapshot")
    }

    fn restore_snapshot(
        &self,
        _request: &veyron_core::snapshot::RestoreSnapshotRequest,
    ) -> Result<veyron_core::snapshot::SnapshotInventory> {
        self.not_ready("restore_snapshot")
    }

    fn rename_snapshot(
        &self,
        _request: &veyron_core::snapshot::RenameSnapshotRequest,
    ) -> Result<veyron_core::snapshot::SnapshotInventory> {
        self.not_ready("rename_snapshot")
    }

    fn delete_snapshot(
        &self,
        _request: &veyron_core::snapshot::DeleteSnapshotRequest,
    ) -> Result<veyron_core::snapshot::SnapshotInventory> {
        self.not_ready("delete_snapshot")
    }

    fn clone_vm(
        &self,
        _request: &veyron_core::clone::CloneVmRequest,
        _control: &dyn veyron_core::clone::CloneControl,
    ) -> Result<veyron_core::clone::CloneVmOutcome> {
        self.not_ready("clone_vm")
    }

    fn inspect_import(
        &self,
        _request: &veyron_core::portability::ImportInspectRequest,
    ) -> Result<veyron_core::portability::ImportReview> {
        self.not_ready("inspect_import")
    }

    fn import_vm(
        &self,
        _request: &veyron_core::portability::ImportRequest,
        _control: &dyn veyron_core::portability::OperationControl,
    ) -> Result<veyron_core::portability::ImportOutcome> {
        self.not_ready("import_vm")
    }

    fn export_vm(
        &self,
        _request: &veyron_core::portability::ExportRequest,
        _control: &dyn veyron_core::portability::OperationControl,
    ) -> Result<veyron_core::portability::ExportOutcome> {
        self.not_ready("export_vm")
    }

    fn unpack_import(
        &self,
        _archive: &str,
        _control: &dyn veyron_core::portability::OperationControl,
    ) -> Result<String> {
        self.not_ready("unpack_import")
    }

    fn discard_unfinished(&self, _folder: &str) -> Result<()> {
        self.not_ready("discard_unfinished")
    }

    fn read_domain_xml(&self, _id: &VmId) -> Result<String> {
        self.not_ready("read_domain_xml")
    }

    fn storage_pool_path(&self, _pool: &str) -> Result<String> {
        self.not_ready("storage_pool_path")
    }

    fn list_host_usb_devices(&self) -> Result<Vec<veyron_core::usb::HostUsbDevice>> {
        self.not_ready("list_host_usb_devices")
    }

    fn list_host_nvme_namespaces(&self) -> Result<Vec<veyron_core::storage::HostNvmeNamespace>> {
        self.not_ready("list_host_nvme_namespaces")
    }

    fn list_firmware_configs(&self) -> Result<Vec<veyron_core::hardware::FirmwareConfig>> {
        self.not_ready("list_firmware_configs")
    }

    fn host_hardware_capabilities(
        &self,
    ) -> Result<veyron_core::hardware::HostHardwareCapabilities> {
        self.not_ready("host_hardware_capabilities")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnected_hypervisor_refuses_inventory() {
        let backend = DisconnectedHypervisor;
        assert!(matches!(
            backend.readiness(),
            BackendReadiness::NotConnected { .. }
        ));
        assert!(backend.list_vms().is_err());
        assert!(backend.connect("qemu:///session").is_err());
        assert!(backend.uri().is_none());
        let id = VmId::new("disconnected");
        assert!(backend.start_vm(&id).is_err());
        assert!(backend.shutdown_vm(&id).is_err());
        assert!(backend.force_stop_vm(&id).is_err());
        assert!(backend.list_host_usb_devices().is_err());
        assert!(backend.list_firmware_configs().is_err());
        assert!(backend.host_hardware_capabilities().is_err());
    }
}
