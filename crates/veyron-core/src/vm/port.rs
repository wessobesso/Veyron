use crate::error::Result;
use crate::ids::VmId;
use crate::status::BackendReadiness;
use crate::vm::config::VmConfig;
use crate::vm::state::{VmPowerState, VmSummary};

/// Virtual machine management port.
///
/// Implementations talk to a hypervisor. Creation defines inactive domains
/// and allocates new disks. Lifecycle operations start, pause, resume, shut
/// down, force-stop, discard saved state, and remove inactive domains.
pub trait VmManager: Send + Sync {
    fn readiness(&self) -> BackendReadiness;

    fn uri(&self) -> Option<String>;

    fn connect(&self, uri: &str) -> Result<()>;

    fn disconnect(&self);

    fn list_vms(&self) -> Result<Vec<VmSummary>>;

    fn get_details(&self, id: &VmId) -> Result<crate::vm::state::VmDetails>;

    /// Read-only guest agent report. Never changes the guest.
    fn guest_information(&self, id: &VmId) -> Result<crate::guest::GuestInformation>;

    fn get_config(&self, id: &VmId) -> Result<VmConfig>;

    fn define_vm(&self, config: &VmConfig) -> Result<()>;

    fn create_vm(
        &self,
        request: &crate::vm::create::VmCreateRequest,
    ) -> Result<crate::vm::create::VmCreateOutcome>;

    fn vm_removal_preview(&self, id: &VmId) -> Result<crate::vm::VmRemovalPreview>;

    fn undefine_vm(&self, request: &crate::vm::RemoveVmRequest) -> Result<()>;

    fn discard_saved_state(&self, request: &crate::vm::DiscardSavedStateRequest) -> Result<()>;

    fn power_state(&self, id: &VmId) -> Result<VmPowerState>;

    /// Whether QEMU can open the files of a machine. Changes nothing.
    fn review_file_access(&self, _id: &VmId) -> Result<super::FileAccessReview> {
        Ok(super::FileAccessReview::default())
    }

    /// Let QEMU open the files of a machine that is powered off. May ask an
    /// administrator. An error means that nothing was granted. Says whether
    /// something was changed. Every start does this as well.
    fn prepare_file_access(&self, _id: &VmId) -> Result<bool> {
        Ok(false)
    }

    /// The ordinary start. Refuses a definition that takes a device from the host.
    fn start_vm(&self, id: &VmId) -> Result<()>;

    /// Start a machine whose GPU was just moved to the passthrough driver. The
    /// caller has verified that.
    fn start_vm_with_transferred_gpu(&self, id: &VmId) -> Result<()> {
        self.start_vm(id)
    }

    fn shutdown_vm(&self, id: &VmId) -> Result<()>;

    fn force_stop_vm(&self, id: &VmId) -> Result<()>;

    fn pause_vm(&self, id: &VmId) -> Result<()>;

    fn resume_vm(&self, id: &VmId) -> Result<()>;

    fn console_endpoint(&self, id: &VmId) -> Result<crate::vm::console::ConsoleEndpoint>;

    fn get_settings(&self, id: &VmId) -> Result<crate::vm::settings::VmSettings>;

    fn update_settings(&self, update: &crate::vm::settings::VmSettingsUpdate) -> Result<()>;

    fn list_storage_pools(&self) -> Result<Vec<crate::storage::StoragePoolSummary>>;

    fn list_storage_volumes(&self, pool: &str)
        -> Result<Vec<crate::storage::StorageVolumeSummary>>;

    fn vm_storage(&self, id: &VmId) -> Result<crate::storage::VmStorageInventory>;

    fn create_volume(
        &self,
        request: &crate::storage::CreateVolumeRequest,
    ) -> Result<crate::storage::StorageVolumeSummary>;

    fn resize_volume(
        &self,
        request: &crate::storage::ResizeVolumeRequest,
    ) -> Result<crate::storage::StorageVolumeSummary>;

    fn delete_volume(&self, request: &crate::storage::DeleteVolumeRequest) -> Result<()>;

    fn attach_disk(
        &self,
        request: &crate::storage::AttachDiskRequest,
    ) -> Result<crate::storage::VmStorageInventory>;

    fn detach_disk(
        &self,
        request: &crate::storage::DetachDiskRequest,
    ) -> Result<crate::storage::VmStorageInventory>;

    fn add_cdrom(
        &self,
        request: &crate::storage::AddCdromRequest,
    ) -> Result<crate::storage::VmStorageInventory>;

    fn remove_cdrom(
        &self,
        request: &crate::storage::RemoveCdromRequest,
    ) -> Result<crate::storage::VmStorageInventory>;

    fn attach_iso(
        &self,
        request: &crate::storage::AttachIsoRequest,
    ) -> Result<crate::storage::VmStorageInventory>;

    fn detach_iso(
        &self,
        request: &crate::storage::DetachIsoRequest,
    ) -> Result<crate::storage::VmStorageInventory>;

    fn list_networks(&self) -> Result<Vec<crate::network::VirtualNetworkSummary>>;

    fn get_network(&self, name: &str) -> Result<crate::network::VirtualNetworkSummary>;

    /// Let the guests of a network through the firewall of the host. Asks an
    /// administrator. Adds only the rules that the network's health names.
    fn repair_network(&self, _name: &str) -> Result<crate::network::VirtualNetworkSummary> {
        Err(crate::error::Error::Unimplemented("repair_network"))
    }

    fn list_host_bridges(&self) -> Result<Vec<crate::network::HostBridge>>;

    fn create_network(
        &self,
        request: &crate::network::CreateNetworkRequest,
    ) -> Result<crate::network::VirtualNetworkSummary>;

    fn update_network(
        &self,
        request: &crate::network::UpdateNetworkRequest,
    ) -> Result<crate::network::VirtualNetworkSummary>;

    fn start_network(
        &self,
        request: &crate::network::StartNetworkRequest,
    ) -> Result<crate::network::VirtualNetworkSummary>;

    fn stop_network(
        &self,
        request: &crate::network::StopNetworkRequest,
    ) -> Result<crate::network::VirtualNetworkSummary>;

    fn delete_network(&self, request: &crate::network::DeleteNetworkRequest) -> Result<()>;

    fn vm_nics(&self, id: &VmId) -> Result<crate::network::VmNicInventory>;

    fn attach_nic(
        &self,
        request: &crate::network::AttachNicRequest,
    ) -> Result<crate::network::VmNicInventory>;

    fn detach_nic(
        &self,
        request: &crate::network::DetachNicRequest,
    ) -> Result<crate::network::VmNicInventory>;

    fn update_nic(
        &self,
        request: &crate::network::UpdateNicRequest,
    ) -> Result<crate::network::VmNicInventory>;

    fn apply_nic_changes(
        &self,
        request: &crate::network::ApplyNicChangesRequest,
    ) -> Result<crate::network::VmNicInventory>;

    fn list_host_usb_devices(&self) -> Result<Vec<crate::usb::HostUsbDevice>> {
        Err(crate::error::Error::Unimplemented("list_host_usb_devices"))
    }

    fn list_host_nvme_namespaces(&self) -> Result<Vec<crate::storage::HostNvmeNamespace>> {
        Err(crate::error::Error::Unimplemented(
            "list_host_nvme_namespaces",
        ))
    }

    /// Host PCI devices of every virtual machine, also on the other local
    /// libvirt connection where it can be read.
    fn pci_assignments(&self) -> Result<crate::gpu::passthrough::PciAssignments> {
        Err(crate::error::Error::Unimplemented("pci_assignments"))
    }

    /// Show what a GPU change does to a definition without saving it.
    fn preview_gpu_change(
        &self,
        _change: &crate::gpu::passthrough::GpuChange,
    ) -> Result<crate::gpu::passthrough::GpuChangePreview> {
        Err(crate::error::Error::Unimplemented("preview_gpu_change"))
    }

    /// Save a reviewed GPU change. It is refused when the definition is no
    /// longer the one that `fingerprint` identifies.
    fn apply_gpu_change(
        &self,
        _change: &crate::gpu::passthrough::GpuChange,
        _fingerprint: u64,
    ) -> Result<()> {
        Err(crate::error::Error::Unimplemented("apply_gpu_change"))
    }

    fn list_firmware_configs(&self) -> Result<Vec<crate::hardware::FirmwareConfig>> {
        Err(crate::error::Error::Unimplemented("list_firmware_configs"))
    }

    fn host_hardware_capabilities(&self) -> Result<crate::hardware::HostHardwareCapabilities> {
        Err(crate::error::Error::Unimplemented(
            "host_hardware_capabilities",
        ))
    }

    fn list_snapshots(&self, id: &VmId) -> Result<crate::snapshot::SnapshotInventory> {
        let _ = id;
        Err(crate::error::Error::Unimplemented("list_snapshots"))
    }

    fn create_snapshot(
        &self,
        request: &crate::snapshot::CreateSnapshotRequest,
    ) -> Result<crate::snapshot::SnapshotInventory> {
        let _ = request;
        Err(crate::error::Error::Unimplemented("create_snapshot"))
    }

    fn restore_snapshot(
        &self,
        request: &crate::snapshot::RestoreSnapshotRequest,
    ) -> Result<crate::snapshot::SnapshotInventory> {
        let _ = request;
        Err(crate::error::Error::Unimplemented("restore_snapshot"))
    }

    fn rename_snapshot(
        &self,
        request: &crate::snapshot::RenameSnapshotRequest,
    ) -> Result<crate::snapshot::SnapshotInventory> {
        let _ = request;
        Err(crate::error::Error::Unimplemented("rename_snapshot"))
    }

    fn delete_snapshot(
        &self,
        request: &crate::snapshot::DeleteSnapshotRequest,
    ) -> Result<crate::snapshot::SnapshotInventory> {
        let _ = request;
        Err(crate::error::Error::Unimplemented("delete_snapshot"))
    }

    fn clone_vm(
        &self,
        request: &crate::clone::CloneVmRequest,
        control: &dyn crate::clone::CloneControl,
    ) -> Result<crate::clone::CloneVmOutcome> {
        let _ = (request, control);
        Err(crate::error::Error::Unimplemented("clone_vm"))
    }

    fn inspect_import(
        &self,
        _request: &crate::portability::ImportInspectRequest,
    ) -> Result<crate::portability::ImportReview> {
        Err(crate::error::Error::Unimplemented("inspect_import"))
    }

    fn import_vm(
        &self,
        _request: &crate::portability::ImportRequest,
        _control: &dyn crate::portability::OperationControl,
    ) -> Result<crate::portability::ImportOutcome> {
        Err(crate::error::Error::Unimplemented("import_vm"))
    }

    fn export_vm(
        &self,
        _request: &crate::portability::ExportRequest,
        _control: &dyn crate::portability::OperationControl,
    ) -> Result<crate::portability::ExportOutcome> {
        Err(crate::error::Error::Unimplemented("export_vm"))
    }

    /// Unpack a packed export and return the folder. Finished work is reused.
    fn unpack_import(
        &self,
        _archive: &str,
        _control: &dyn crate::portability::OperationControl,
    ) -> Result<String> {
        Err(crate::error::Error::Unimplemented("unpack_import"))
    }

    /// Delete what an unfinished import or export left in `folder`. Files that
    /// the operation did not create stay.
    fn discard_unfinished(&self, _folder: &str) -> Result<()> {
        Err(crate::error::Error::Unimplemented("discard_unfinished"))
    }

    fn read_domain_xml(&self, _id: &VmId) -> Result<String> {
        Err(crate::error::Error::Unimplemented("read_domain_xml"))
    }

    fn storage_pool_path(&self, _pool: &str) -> Result<String> {
        Err(crate::error::Error::Unimplemented("storage_pool_path"))
    }
}
