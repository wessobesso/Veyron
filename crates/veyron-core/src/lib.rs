//! Veyron core: domain types, ports, and application orchestration.
//!
//! This crate has no GUI, hypervisor, or DynamicGPU implementation details.
//! Adapters live in `veyron-virt`, `veyron-gpu`, and `veyron-ipc`.

pub mod automation;
pub mod clone;
pub mod diagnostics;
pub mod error;
pub mod gpu;
pub mod guest;
pub mod hardware;
pub mod ids;
pub mod integration;
pub mod inventory;
pub mod network;
pub mod ops;
pub mod permissions;
pub mod portability;
pub mod prefs;
pub mod redact;
pub mod runtime;
pub mod secure_boot;
pub mod snapshot;
pub mod status;
pub mod storage;
pub mod store;
pub mod template;
pub mod usb;
pub mod validate;
pub mod vm;
pub mod windows_media;

pub use error::{Error, Result};
pub use runtime::{AppRuntime, StartMode};
pub use status::{AppStatus, BackendKind, BackendReadiness};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::device::GpuRole;
    use crate::ids::{PciAddress, VmId};
    use crate::vm::config::VmConfig;

    struct StubVms;
    struct StubGpus;
    struct AbsentDynamicGpu;

    impl vm::VmManager for StubVms {
        fn readiness(&self) -> BackendReadiness {
            BackendReadiness::NotConnected {
                reason: "test".into(),
            }
        }

        fn uri(&self) -> Option<String> {
            None
        }

        fn connect(&self, _uri: &str) -> Result<()> {
            Err(Error::Unimplemented("connect"))
        }

        fn disconnect(&self) {}

        fn list_vms(&self) -> Result<Vec<vm::VmSummary>> {
            Err(Error::Unimplemented("list_vms"))
        }

        fn get_details(&self, _id: &VmId) -> Result<vm::VmDetails> {
            Err(Error::Unimplemented("get_details"))
        }

        fn guest_information(&self, _id: &VmId) -> Result<crate::guest::GuestInformation> {
            Err(Error::Unimplemented("guest_information"))
        }

        fn get_config(&self, _id: &VmId) -> Result<VmConfig> {
            Err(Error::Unimplemented("get_config"))
        }

        fn define_vm(&self, _config: &VmConfig) -> Result<()> {
            Err(Error::Unimplemented("define_vm"))
        }

        fn create_vm(&self, _request: &vm::VmCreateRequest) -> Result<vm::VmCreateOutcome> {
            Err(Error::Unimplemented("create_vm"))
        }

        fn vm_removal_preview(&self, _id: &VmId) -> Result<vm::VmRemovalPreview> {
            Err(Error::Unimplemented("vm_removal_preview"))
        }

        fn undefine_vm(&self, _request: &vm::RemoveVmRequest) -> Result<()> {
            Err(Error::Unimplemented("undefine_vm"))
        }

        fn discard_saved_state(&self, _request: &vm::DiscardSavedStateRequest) -> Result<()> {
            Err(Error::Unimplemented("discard_saved_state"))
        }

        fn power_state(&self, _id: &VmId) -> Result<vm::VmPowerState> {
            Err(Error::Unimplemented("power_state"))
        }

        fn start_vm(&self, _id: &VmId) -> Result<()> {
            Err(Error::Unimplemented("start_vm"))
        }

        fn shutdown_vm(&self, _id: &VmId) -> Result<()> {
            Err(Error::Unimplemented("shutdown_vm"))
        }

        fn force_stop_vm(&self, _id: &VmId) -> Result<()> {
            Err(Error::Unimplemented("force_stop_vm"))
        }

        fn pause_vm(&self, _id: &VmId) -> Result<()> {
            Err(Error::Unimplemented("pause_vm"))
        }

        fn resume_vm(&self, _id: &VmId) -> Result<()> {
            Err(Error::Unimplemented("resume_vm"))
        }

        fn console_endpoint(&self, _id: &VmId) -> Result<vm::ConsoleEndpoint> {
            Err(Error::Unimplemented("console_endpoint"))
        }

        fn get_settings(&self, _id: &VmId) -> Result<vm::VmSettings> {
            Err(Error::Unimplemented("get_settings"))
        }

        fn update_settings(&self, _update: &vm::VmSettingsUpdate) -> Result<()> {
            Err(Error::Unimplemented("update_settings"))
        }

        fn list_storage_pools(&self) -> Result<Vec<crate::storage::StoragePoolSummary>> {
            Err(Error::Unimplemented("list_storage_pools"))
        }

        fn list_storage_volumes(
            &self,
            _pool: &str,
        ) -> Result<Vec<crate::storage::StorageVolumeSummary>> {
            Err(Error::Unimplemented("list_storage_volumes"))
        }

        fn vm_storage(&self, _id: &VmId) -> Result<crate::storage::VmStorageInventory> {
            Err(Error::Unimplemented("vm_storage"))
        }

        fn create_volume(
            &self,
            _request: &crate::storage::CreateVolumeRequest,
        ) -> Result<crate::storage::StorageVolumeSummary> {
            Err(Error::Unimplemented("create_volume"))
        }

        fn resize_volume(
            &self,
            _request: &crate::storage::ResizeVolumeRequest,
        ) -> Result<crate::storage::StorageVolumeSummary> {
            Err(Error::Unimplemented("resize_volume"))
        }

        fn delete_volume(&self, _request: &crate::storage::DeleteVolumeRequest) -> Result<()> {
            Err(Error::Unimplemented("delete_volume"))
        }

        fn attach_disk(
            &self,
            _request: &crate::storage::AttachDiskRequest,
        ) -> Result<crate::storage::VmStorageInventory> {
            Err(Error::Unimplemented("attach_disk"))
        }

        fn detach_disk(
            &self,
            _request: &crate::storage::DetachDiskRequest,
        ) -> Result<crate::storage::VmStorageInventory> {
            Err(Error::Unimplemented("detach_disk"))
        }

        fn add_cdrom(
            &self,
            _request: &crate::storage::AddCdromRequest,
        ) -> Result<crate::storage::VmStorageInventory> {
            Err(Error::Unimplemented("add_cdrom"))
        }

        fn remove_cdrom(
            &self,
            _request: &crate::storage::RemoveCdromRequest,
        ) -> Result<crate::storage::VmStorageInventory> {
            Err(Error::Unimplemented("remove_cdrom"))
        }

        fn attach_iso(
            &self,
            _request: &crate::storage::AttachIsoRequest,
        ) -> Result<crate::storage::VmStorageInventory> {
            Err(Error::Unimplemented("attach_iso"))
        }

        fn detach_iso(
            &self,
            _request: &crate::storage::DetachIsoRequest,
        ) -> Result<crate::storage::VmStorageInventory> {
            Err(Error::Unimplemented("detach_iso"))
        }

        fn list_networks(&self) -> Result<Vec<crate::network::VirtualNetworkSummary>> {
            Err(Error::Unimplemented("list_networks"))
        }

        fn get_network(&self, _name: &str) -> Result<crate::network::VirtualNetworkSummary> {
            Err(Error::Unimplemented("get_network"))
        }

        fn list_host_bridges(&self) -> Result<Vec<crate::network::HostBridge>> {
            Err(Error::Unimplemented("list_host_bridges"))
        }

        fn create_network(
            &self,
            _request: &crate::network::CreateNetworkRequest,
        ) -> Result<crate::network::VirtualNetworkSummary> {
            Err(Error::Unimplemented("create_network"))
        }

        fn update_network(
            &self,
            _request: &crate::network::UpdateNetworkRequest,
        ) -> Result<crate::network::VirtualNetworkSummary> {
            Err(Error::Unimplemented("update_network"))
        }

        fn start_network(
            &self,
            _request: &crate::network::StartNetworkRequest,
        ) -> Result<crate::network::VirtualNetworkSummary> {
            Err(Error::Unimplemented("start_network"))
        }

        fn stop_network(
            &self,
            _request: &crate::network::StopNetworkRequest,
        ) -> Result<crate::network::VirtualNetworkSummary> {
            Err(Error::Unimplemented("stop_network"))
        }

        fn delete_network(&self, _request: &crate::network::DeleteNetworkRequest) -> Result<()> {
            Err(Error::Unimplemented("delete_network"))
        }

        fn vm_nics(&self, _id: &VmId) -> Result<crate::network::VmNicInventory> {
            Err(Error::Unimplemented("vm_nics"))
        }

        fn attach_nic(
            &self,
            _request: &crate::network::AttachNicRequest,
        ) -> Result<crate::network::VmNicInventory> {
            Err(Error::Unimplemented("attach_nic"))
        }

        fn detach_nic(
            &self,
            _request: &crate::network::DetachNicRequest,
        ) -> Result<crate::network::VmNicInventory> {
            Err(Error::Unimplemented("detach_nic"))
        }

        fn update_nic(
            &self,
            _request: &crate::network::UpdateNicRequest,
        ) -> Result<crate::network::VmNicInventory> {
            Err(Error::Unimplemented("update_nic"))
        }

        fn apply_nic_changes(
            &self,
            _request: &crate::network::ApplyNicChangesRequest,
        ) -> Result<crate::network::VmNicInventory> {
            Err(Error::Unimplemented("apply_nic_changes"))
        }
    }

    impl gpu::GpuManager for StubGpus {
        fn readiness(&self) -> BackendReadiness {
            BackendReadiness::NotConnected {
                reason: "test".into(),
            }
        }

        fn inventory(&self) -> Result<gpu::GpuInventory> {
            Err(Error::Unimplemented("inventory"))
        }
    }

    impl integration::DynamicGpuIntegration for AbsentDynamicGpu {
        fn availability(&self) -> integration::DynamicGpuAvailability {
            integration::DynamicGpuAvailability::Absent {
                reason: "DynamicGPU is optional and not installed".into(),
            }
        }

        fn probe(&self) -> integration::DynamicGpuAvailability {
            self.availability()
        }

        fn ownership(&self, _: &[PciAddress]) -> Result<integration::OwnershipReport> {
            Err(Error::DynamicGpuUnavailable("absent".into()))
        }

        fn preflight(
            &self,
            _: &integration::TransferRequest,
        ) -> Result<integration::TransferPreflight> {
            Err(Error::DynamicGpuUnavailable("absent".into()))
        }

        fn transfer(
            &self,
            _: &integration::TransferRequest,
            _: &str,
            _: &gpu::journal::TransferLock,
            _: &mut dyn FnMut(String),
        ) -> integration::TransferEnd {
            unreachable!("an absent DynamicGPU must never be asked")
        }
    }

    fn runtime() -> AppRuntime {
        AppRuntime::new(
            Box::new(StubVms),
            Box::new(StubGpus),
            Box::new(AbsentDynamicGpu),
        )
    }

    #[test]
    fn ordinary_vm_does_not_require_dynamicgpu() {
        let runtime = runtime();
        let config = VmConfig::new(VmId::new("vm-1"), "plain");
        config.validate().unwrap();
        assert!(!runtime.dynamic_gpu_required_for(&config));
    }

    #[test]
    fn dynamic_handoff_requires_dynamicgpu() {
        let runtime = runtime();
        let mut config = VmConfig::new(VmId::new("vm-2"), "gpu-guest");
        config.gpu.role = GpuRole::DynamicHandoff;
        config.gpu.host_devices = vec![PciAddress::new(0, 2, 0, 0)];
        config.validate().unwrap();
        assert!(runtime.dynamic_gpu_required_for(&config));
        assert!(!runtime.dynamic_gpu().availability().is_usable());
    }

    #[test]
    fn runtime_connect_stays_behind_the_vm_port() {
        let runtime = runtime();
        assert!(runtime.connect_hypervisor("qemu:///session").is_err());
        assert!(runtime.refresh_inventory().is_err());
        runtime.disconnect_hypervisor();
        assert!(runtime.hypervisor_uri().is_none());
    }

    #[test]
    fn create_without_confirmation_is_rejected_before_the_backend() {
        let runtime = runtime();
        let request = vm::VmCreateRequest::new(VmConfig::new(VmId::new("pending"), "new-guest"));
        assert!(matches!(
            runtime.create_vm(request),
            Err(Error::ConfirmationRequired)
        ));
    }

    struct MemoryVms {
        state: std::sync::Mutex<vm::VmPowerState>,
        gpu: bool,
        assignments: Vec<gpu::passthrough::VmPciAssignment>,
        start_fails: bool,
        /// Devices of the machine that an import would bring.
        imported: Vec<gpu::restore::PassthroughRecord>,
        gpu_changes: std::sync::Arc<std::sync::Mutex<Vec<gpu::passthrough::GpuChange>>>,
        exported: std::sync::Arc<std::sync::Mutex<Vec<portability::ExportRequest>>>,
        files: std::sync::Arc<std::sync::Mutex<MemoryFiles>>,
    }

    /// Whether QEMU can open the files of the machine.
    #[derive(Default)]
    struct MemoryFiles {
        review: vm::FileAccessReview,
        /// Why the access is not granted, such as a cancelled password dialog.
        declined: Option<String>,
        prepared: usize,
    }

    impl MemoryVms {
        fn new(state: vm::VmPowerState, gpu: bool) -> Self {
            Self {
                state: std::sync::Mutex::new(state),
                gpu,
                assignments: Vec::new(),
                start_fails: false,
                imported: Vec::new(),
                gpu_changes: Default::default(),
                exported: Default::default(),
                files: Default::default(),
            }
        }

        fn current(&self) -> vm::VmPowerState {
            *self.state.lock().unwrap()
        }
    }

    impl MemoryVms {
        fn started(&self) -> Result<()> {
            if self.start_fails {
                return Err(Error::Hypervisor("no memory".into()));
            }
            *self.state.lock().unwrap() = vm::VmPowerState::Running;
            Ok(())
        }
    }

    impl vm::VmManager for MemoryVms {
        fn readiness(&self) -> BackendReadiness {
            BackendReadiness::Ready
        }

        fn uri(&self) -> Option<String> {
            Some("qemu:///session".into())
        }

        fn connect(&self, _uri: &str) -> Result<()> {
            Ok(())
        }

        fn disconnect(&self) {}

        fn list_vms(&self) -> Result<Vec<vm::VmSummary>> {
            let state = self.current();
            Ok(if state == vm::VmPowerState::Undefined {
                Vec::new()
            } else {
                vec![vm::VmSummary {
                    id: VmId::new("mem-1"),
                    name: "memory".into(),
                    state,
                    reason: Default::default(),
                }]
            })
        }

        fn get_details(&self, _id: &VmId) -> Result<vm::VmDetails> {
            Err(Error::Unimplemented("get_details"))
        }

        fn guest_information(&self, _id: &VmId) -> Result<crate::guest::GuestInformation> {
            Err(Error::Unimplemented("guest_information"))
        }

        fn get_config(&self, id: &VmId) -> Result<VmConfig> {
            let mut config = VmConfig::new(id.clone(), "memory");
            if let Some(machine) = self.assignments.iter().find(|item| item.vm_id == *id) {
                config.gpu.role = machine.role;
                config.gpu.host_devices = machine
                    .devices
                    .iter()
                    .map(|device| device.address.clone())
                    .collect();
            }
            if self.gpu {
                config.gpu.role = GpuRole::PermanentPassthrough;
                config.gpu.host_devices = vec![PciAddress::new(0, 2, 0, 0)];
                config.host_pci_devices = config.gpu.host_devices.clone();
            }
            Ok(config)
        }

        fn define_vm(&self, _config: &VmConfig) -> Result<()> {
            Err(Error::Unimplemented("define_vm"))
        }

        fn create_vm(&self, _request: &vm::VmCreateRequest) -> Result<vm::VmCreateOutcome> {
            Err(Error::Unimplemented("create_vm"))
        }

        fn vm_removal_preview(&self, id: &VmId) -> Result<vm::VmRemovalPreview> {
            Ok(vm::VmRemovalPreview {
                id: id.clone(),
                name: "memory".into(),
                state: self.current(),
                has_saved_state: self.current() == vm::VmPowerState::Saved,
                storage: Vec::new(),
            })
        }

        fn undefine_vm(&self, _request: &vm::RemoveVmRequest) -> Result<()> {
            *self.state.lock().unwrap() = vm::VmPowerState::Undefined;
            Ok(())
        }

        fn discard_saved_state(&self, _request: &vm::DiscardSavedStateRequest) -> Result<()> {
            *self.state.lock().unwrap() = vm::VmPowerState::ShutOff;
            Ok(())
        }

        fn power_state(&self, _id: &VmId) -> Result<vm::VmPowerState> {
            Ok(self.current())
        }

        fn review_file_access(&self, _: &VmId) -> Result<vm::FileAccessReview> {
            Ok(self.files.lock().unwrap().review.clone())
        }

        fn prepare_file_access(&self, _: &VmId) -> Result<bool> {
            let mut files = self.files.lock().unwrap();
            if let Some(reason) = &files.declined {
                return Err(Error::FileAccess(reason.clone()));
            }
            files.prepared += 1;
            Ok(!std::mem::take(&mut files.review.grants).is_empty())
        }

        // The same definition checks as the libvirt backend.
        fn start_vm(&self, id: &VmId) -> Result<()> {
            if let Some(machine) = self.assignments.iter().find(|item| item.vm_id == *id) {
                gpu::passthrough::require_startable_definition(machine)?;
            }
            self.started()
        }

        fn inspect_import(
            &self,
            request: &portability::ImportInspectRequest,
        ) -> Result<portability::ImportReview> {
            Ok(portability::ImportReview {
                source_kind: portability::ImportSourceKind::Package,
                source_path: request.source_path.clone(),
                name: "imported".into(),
                uuid: "imported".into(),
                firmware: String::new(),
                chipset: String::new(),
                vcpus: 1,
                memory_mib: 1,
                disks: Vec::new(),
                mac_addresses: Vec::new(),
                destination: String::new(),
                completed: Vec::new(),
                changes: Vec::new(),
                warnings: Vec::new(),
                conflicts: Vec::new(),
                problems: Vec::new(),
                passthrough: self.imported.clone(),
                gpu_plan: String::new(),
                sanitized_xml: String::new(),
            })
        }

        fn import_vm(
            &self,
            _: &portability::ImportRequest,
            _: &dyn portability::OperationControl,
        ) -> Result<portability::ImportOutcome> {
            Ok(portability::ImportOutcome {
                summary: vm::VmSummary {
                    id: VmId::new("imported"),
                    name: "imported".into(),
                    state: vm::VmPowerState::ShutOff,
                    reason: Default::default(),
                },
                disk_paths: Vec::new(),
                notes: Vec::new(),
            })
        }

        fn export_vm(
            &self,
            request: &portability::ExportRequest,
            _: &dyn portability::OperationControl,
        ) -> Result<portability::ExportOutcome> {
            self.exported.lock().unwrap().push(request.clone());
            Err(Error::Unimplemented("export_vm"))
        }

        fn preview_gpu_change(
            &self,
            _: &gpu::passthrough::GpuChange,
        ) -> Result<gpu::passthrough::GpuChangePreview> {
            Ok(gpu::passthrough::GpuChangePreview {
                added: "<hostdev/>".into(),
                removed: String::new(),
                fingerprint: 1,
            })
        }

        fn apply_gpu_change(&self, change: &gpu::passthrough::GpuChange, _: u64) -> Result<()> {
            self.gpu_changes.lock().unwrap().push(change.clone());
            Ok(())
        }

        fn start_vm_with_transferred_gpu(&self, id: &VmId) -> Result<()> {
            if let Some(machine) = self.assignments.iter().find(|item| item.vm_id == *id) {
                gpu::passthrough::require_switchable(machine)?;
            }
            self.started()
        }

        fn pci_assignments(&self) -> Result<gpu::passthrough::PciAssignments> {
            if self.assignments.is_empty() {
                return Err(Error::Unimplemented("pci_assignments"));
            }
            let mut machines = self.assignments.clone();
            machines[0].state = self.current();
            Ok(gpu::passthrough::PciAssignments {
                machines,
                unchecked: Vec::new(),
            })
        }

        fn shutdown_vm(&self, _id: &VmId) -> Result<()> {
            *self.state.lock().unwrap() = vm::VmPowerState::ShutOff;
            Ok(())
        }

        fn force_stop_vm(&self, _id: &VmId) -> Result<()> {
            *self.state.lock().unwrap() = vm::VmPowerState::ShutOff;
            Ok(())
        }

        fn pause_vm(&self, _id: &VmId) -> Result<()> {
            *self.state.lock().unwrap() = vm::VmPowerState::Paused;
            Ok(())
        }

        fn resume_vm(&self, _id: &VmId) -> Result<()> {
            *self.state.lock().unwrap() = vm::VmPowerState::Running;
            Ok(())
        }

        fn console_endpoint(&self, _id: &VmId) -> Result<vm::ConsoleEndpoint> {
            Ok(vm::ConsoleEndpoint {
                protocol: vm::ConsoleProtocol::Spice,
                host: Some("127.0.0.1".into()),
                port: Some(5900),
                tls_port: None,
                socket: None,
                password_protected: false,
            })
        }

        fn get_settings(&self, id: &VmId) -> Result<vm::VmSettings> {
            Ok(memory_settings(id))
        }

        fn update_settings(&self, update: &vm::VmSettingsUpdate) -> Result<()> {
            update.validate()?;
            vm::VmSettings::require_offline(self.current())?;
            Ok(())
        }

        fn list_storage_pools(&self) -> Result<Vec<crate::storage::StoragePoolSummary>> {
            Ok(vec![crate::storage::StoragePoolSummary {
                name: "veyron".into(),
                uuid: "pool-1".into(),
                state: crate::storage::StoragePoolState::Running,
                active: true,
                capacity_bytes: crate::storage::gib_to_bytes(64),
                allocation_bytes: crate::storage::gib_to_bytes(8),
                available_bytes: crate::storage::gib_to_bytes(56),
                volume_count: 1,
            }])
        }

        fn list_storage_volumes(
            &self,
            pool: &str,
        ) -> Result<Vec<crate::storage::StorageVolumeSummary>> {
            Ok(vec![crate::storage::StorageVolumeSummary {
                pool: pool.to_string(),
                name: "memory.qcow2".into(),
                path: "/tmp/memory.qcow2".into(),
                format: vm::DiskFormat::Qcow2,
                capacity_bytes: crate::storage::gib_to_bytes(8),
                allocation_bytes: 1024,
            }])
        }

        fn vm_storage(&self, id: &VmId) -> Result<crate::storage::VmStorageInventory> {
            Ok(crate::storage::VmStorageInventory {
                id: id.clone(),
                disks: vec![crate::storage::VmDiskInfo {
                    path: "/tmp/memory.qcow2".into(),
                    device: "disk".into(),
                    target: "vda".into(),
                    bus: vm::StorageControllerKind::Virtio,
                    format: vm::DiskFormat::Qcow2,
                    capacity_bytes: crate::storage::gib_to_bytes(8),
                    allocation_bytes: 1024,
                    readonly: false,
                }],
                optical: Vec::new(),
            })
        }

        fn create_volume(
            &self,
            request: &crate::storage::CreateVolumeRequest,
        ) -> Result<crate::storage::StorageVolumeSummary> {
            request.validate()?;
            Ok(crate::storage::StorageVolumeSummary {
                pool: request.pool.clone(),
                name: request.name.clone(),
                path: format!("/tmp/{}", request.name),
                format: request.format,
                capacity_bytes: crate::storage::gib_to_bytes(request.size_gib),
                allocation_bytes: 0,
            })
        }

        fn resize_volume(
            &self,
            request: &crate::storage::ResizeVolumeRequest,
        ) -> Result<crate::storage::StorageVolumeSummary> {
            request.validate(crate::storage::gib_to_bytes(8))?;
            Ok(crate::storage::StorageVolumeSummary {
                pool: request.pool.clone(),
                name: request.name.clone(),
                path: format!("/tmp/{}", request.name),
                format: vm::DiskFormat::Qcow2,
                capacity_bytes: crate::storage::gib_to_bytes(request.size_gib),
                allocation_bytes: 1024,
            })
        }

        fn delete_volume(&self, request: &crate::storage::DeleteVolumeRequest) -> Result<()> {
            request.validate()
        }

        fn attach_disk(
            &self,
            request: &crate::storage::AttachDiskRequest,
        ) -> Result<crate::storage::VmStorageInventory> {
            request.validate()?;
            crate::storage::require_offline_storage(self.current())?;
            self.vm_storage(&request.vm_id)
        }

        fn detach_disk(
            &self,
            request: &crate::storage::DetachDiskRequest,
        ) -> Result<crate::storage::VmStorageInventory> {
            request.validate()?;
            crate::storage::require_offline_storage(self.current())?;
            self.vm_storage(&request.vm_id)
        }

        fn add_cdrom(
            &self,
            request: &crate::storage::AddCdromRequest,
        ) -> Result<crate::storage::VmStorageInventory> {
            request.validate()?;
            crate::storage::require_offline_storage(self.current())?;
            self.vm_storage(&request.vm_id)
        }

        fn remove_cdrom(
            &self,
            request: &crate::storage::RemoveCdromRequest,
        ) -> Result<crate::storage::VmStorageInventory> {
            request.validate()?;
            crate::storage::require_offline_storage(self.current())?;
            self.vm_storage(&request.vm_id)
        }

        fn attach_iso(
            &self,
            request: &crate::storage::AttachIsoRequest,
        ) -> Result<crate::storage::VmStorageInventory> {
            request.validate()?;
            crate::storage::require_offline_storage(self.current())?;
            self.vm_storage(&request.vm_id)
        }

        fn detach_iso(
            &self,
            request: &crate::storage::DetachIsoRequest,
        ) -> Result<crate::storage::VmStorageInventory> {
            request.validate()?;
            crate::storage::require_offline_storage(self.current())?;
            self.vm_storage(&request.vm_id)
        }

        fn list_networks(&self) -> Result<Vec<crate::network::VirtualNetworkSummary>> {
            Ok(vec![memory_network()])
        }

        fn get_network(&self, name: &str) -> Result<crate::network::VirtualNetworkSummary> {
            let network = memory_network();
            if network.name == name {
                Ok(network)
            } else {
                Err(Error::NotFound(format!(
                    "virtual network {name} was not found"
                )))
            }
        }

        fn list_host_bridges(&self) -> Result<Vec<crate::network::HostBridge>> {
            Ok(vec![crate::network::HostBridge {
                name: "virbr0".into(),
            }])
        }

        fn create_network(
            &self,
            request: &crate::network::CreateNetworkRequest,
        ) -> Result<crate::network::VirtualNetworkSummary> {
            request.validate()?;
            Ok(memory_network())
        }

        fn update_network(
            &self,
            request: &crate::network::UpdateNetworkRequest,
        ) -> Result<crate::network::VirtualNetworkSummary> {
            request.validate()?;
            crate::network::require_inactive_network(false)?;
            Ok(memory_network())
        }

        fn start_network(
            &self,
            request: &crate::network::StartNetworkRequest,
        ) -> Result<crate::network::VirtualNetworkSummary> {
            request.validate()?;
            Ok(memory_network())
        }

        fn stop_network(
            &self,
            request: &crate::network::StopNetworkRequest,
        ) -> Result<crate::network::VirtualNetworkSummary> {
            request.validate()?;
            Ok(memory_network())
        }

        fn delete_network(&self, request: &crate::network::DeleteNetworkRequest) -> Result<()> {
            request.validate()
        }

        fn vm_nics(&self, id: &VmId) -> Result<crate::network::VmNicInventory> {
            Ok(memory_nics(id))
        }

        fn attach_nic(
            &self,
            request: &crate::network::AttachNicRequest,
        ) -> Result<crate::network::VmNicInventory> {
            request.validate()?;
            if request.live {
                crate::network::require_running_nic_attach(self.current())?;
            } else {
                crate::network::require_offline_nics(self.current())?;
            }
            self.vm_nics(&request.vm_id)
        }

        fn detach_nic(
            &self,
            request: &crate::network::DetachNicRequest,
        ) -> Result<crate::network::VmNicInventory> {
            request.validate()?;
            crate::network::require_offline_nics(self.current())?;
            self.vm_nics(&request.vm_id)
        }

        fn update_nic(
            &self,
            request: &crate::network::UpdateNicRequest,
        ) -> Result<crate::network::VmNicInventory> {
            request.validate()?;
            crate::network::require_offline_nics(self.current())?;
            self.vm_nics(&request.vm_id)
        }

        fn apply_nic_changes(
            &self,
            request: &crate::network::ApplyNicChangesRequest,
        ) -> Result<crate::network::VmNicInventory> {
            request.validate()?;
            crate::network::require_offline_nics(self.current())?;
            self.vm_nics(&request.vm_id)
        }
    }

    fn memory_network() -> crate::network::VirtualNetworkSummary {
        crate::network::VirtualNetworkSummary {
            name: "memory".into(),
            uuid: "11111111-1111-1111-1111-111111111111".into(),
            state: crate::network::VirtualNetworkState::Inactive,
            active: false,
            persistent: true,
            autostart: false,
            mode: crate::network::VirtualNetworkMode::Nat,
            forwarding: "nat".into(),
            bridge: "virbr0".into(),
            ipv4_address: "192.168.140.1".into(),
            netmask: "255.255.255.0".into(),
            prefix: 24,
            subnet: "192.168.140.0/24".into(),
            dhcp_enabled: true,
            dhcp_ranges: vec![crate::network::DhcpRange {
                start: "192.168.140.2".into(),
                end: "192.168.140.254".into(),
            }],
            reservations: Vec::new(),
            dns: crate::network::DnsConfig::default(),
            connected_guests: Vec::new(),
            health: Default::default(),
        }
    }

    fn memory_nics(id: &VmId) -> crate::network::VmNicInventory {
        crate::network::VmNicInventory {
            id: id.clone(),
            interfaces: vec![crate::network::VmNicInfo {
                index: 0,
                mac_address: "52:54:00:11:22:33".into(),
                model: vm::NetworkModel::Virtio,
                attachment: vm::NetworkAttachment::Nat,
                source: "default".into(),
            }],
        }
    }

    fn memory_settings(id: &VmId) -> vm::VmSettings {
        vm::VmSettings {
            id: id.clone(),
            uuid: id.as_str().to_string(),
            general: vm::settings::GeneralSettings {
                name: "memory".into(),
                description: String::new(),
            },
            system: vm::settings::SystemSettings {
                vcpus: 2,
                sockets: 1,
                cores: 2,
                threads: 1,
                host_passthrough: true,
                cpu_model: "host-passthrough".into(),
                cpu_pins: Vec::new(),
                numa_cells: Vec::new(),
                memory_mib: 1024,
                current_memory_mib: 1024,
                ballooning: true,
                chipset: vm::Chipset::Q35,
                firmware: vm::FirmwareKind::Bios,
                secure_boot_keys: Default::default(),
                enroll_secure_boot_keys: false,
                boot_order: vec![vm::BootDevice::Disk],
                scsi_controller: false,
                sata_controller: true,
            },
            display: vm::settings::DisplaySettings {
                channel: vm::DisplayChannel::Spice,
                video_adapter: "virtio".into(),
                ..vm::settings::DisplaySettings::default()
            },
            storage: vm::settings::StorageSettings {
                disks: vec![vm::settings::DiskSettings {
                    path: "/tmp/memory.qcow2".into(),
                    device: "disk".into(),
                    bus: vm::StorageControllerKind::Virtio,
                    format: vm::DiskFormat::Qcow2,
                    readonly: false,
                }],
                iso_path: String::new(),
                driver_iso_path: String::new(),
            },
            audio: vm::settings::AudioSettings {
                enabled: true,
                backend: "spice".into(),
            },
            network: vm::settings::NetworkSettings {
                interfaces: Vec::new(),
            },
            usb: vm::settings::UsbSettings {
                controller: vm::UsbController::Usb3,
                devices: Vec::new(),
            },
            guest_integration: guest::GuestIntegrationSettings::default(),
            advanced: vm::settings::AdvancedSettings {
                tpm: crate::hardware::TpmSettings::default(),
                clock: "utc".into(),
                timers: crate::hardware::ClockTimerSettings::default(),
                on_poweroff: "destroy".into(),
                on_reboot: "restart".into(),
                on_crash: "destroy".into(),
                input: crate::hardware::InputSettings::default(),
                serial_ports: 0,
                parallel_ports: 0,
                watchdog: crate::hardware::WatchdogSettings::default(),
                rng: false,
                guest_sleep: true,
            },
            unsupported: Vec::new(),
        }
    }

    pub(crate) mod handoff;

    fn memory_runtime(state: vm::VmPowerState, gpu: bool) -> AppRuntime {
        AppRuntime::new(
            Box::new(MemoryVms::new(state, gpu)),
            Box::new(StubGpus),
            Box::new(AbsentDynamicGpu),
        )
    }

    #[test]
    fn memory_backend_runs_start_pause_resume_and_shutdown() {
        let runtime = memory_runtime(vm::VmPowerState::ShutOff, false);
        let id = VmId::new("mem-1");
        runtime.start_vm(&id).unwrap();
        assert_eq!(runtime.power_state(&id).unwrap(), vm::VmPowerState::Running);
        runtime.pause_vm(&id).unwrap();
        assert_eq!(runtime.power_state(&id).unwrap(), vm::VmPowerState::Paused);
        runtime.resume_vm(&id).unwrap();
        runtime.shutdown_vm(&id).unwrap();
        assert_eq!(runtime.power_state(&id).unwrap(), vm::VmPowerState::ShutOff);
    }

    #[test]
    fn invalid_lifecycle_transitions_are_rejected() {
        let runtime = memory_runtime(vm::VmPowerState::ShutOff, false);
        let id = VmId::new("mem-1");
        assert!(matches!(runtime.pause_vm(&id), Err(Error::InvalidState(_))));
        assert!(matches!(
            runtime.shutdown_vm(&id),
            Err(Error::InvalidState(_))
        ));
        runtime.start_vm(&id).unwrap();
        assert!(matches!(runtime.start_vm(&id), Err(Error::InvalidState(_))));
        assert!(matches!(
            runtime.resume_vm(&id),
            Err(Error::InvalidState(_))
        ));
    }

    #[test]
    fn saved_state_discard_requires_confirmation_and_saved_state() {
        let id = VmId::new("mem-1");
        let runtime = memory_runtime(vm::VmPowerState::Running, false);
        assert!(matches!(
            runtime.discard_saved_state(vm::DiscardSavedStateRequest {
                vm_id: id.clone(),
                confirmed: true,
            }),
            Err(Error::InvalidState(_))
        ));

        let runtime = memory_runtime(vm::VmPowerState::Saved, false);
        assert!(matches!(
            runtime.discard_saved_state(vm::DiscardSavedStateRequest {
                vm_id: id.clone(),
                confirmed: false,
            }),
            Err(Error::SavedStateDiscardConfirmationRequired)
        ));
        runtime
            .discard_saved_state(vm::DiscardSavedStateRequest {
                vm_id: id.clone(),
                confirmed: true,
            })
            .unwrap();
        assert_eq!(runtime.power_state(&id).unwrap(), vm::VmPowerState::ShutOff);
    }

    #[test]
    fn vm_removal_rejects_active_states_and_preserves_storage_by_default() {
        let id = VmId::new("mem-1");
        for state in [vm::VmPowerState::Running, vm::VmPowerState::Paused] {
            let runtime = memory_runtime(state, false);
            assert!(matches!(
                runtime.remove_vm(vm::RemoveVmRequest {
                    vm_id: id.clone(),
                    delete_storage_paths: Vec::new(),
                    confirmed: true,
                }),
                Err(Error::InvalidState(_))
            ));
        }

        let runtime = memory_runtime(vm::VmPowerState::ShutOff, false);
        assert!(matches!(
            runtime.remove_vm(vm::RemoveVmRequest {
                vm_id: id.clone(),
                delete_storage_paths: Vec::new(),
                confirmed: false,
            }),
            Err(Error::VmRemovalConfirmationRequired)
        ));
        runtime
            .remove_vm(vm::RemoveVmRequest {
                vm_id: id.clone(),
                delete_storage_paths: Vec::new(),
                confirmed: true,
            })
            .unwrap();
        assert!(runtime.refresh_inventory().unwrap().is_empty());
    }

    #[test]
    fn removal_cannot_delete_unverified_or_external_storage() {
        let runtime = memory_runtime(vm::VmPowerState::ShutOff, false);
        let error = runtime
            .remove_vm(vm::RemoveVmRequest {
                vm_id: VmId::new("mem-1"),
                delete_storage_paths: vec!["/tmp/external.qcow2".into()],
                confirmed: true,
            })
            .unwrap_err();
        assert!(matches!(error, Error::InvalidConfig(_)));
    }

    #[test]
    fn force_stop_requires_confirmation_and_does_not_follow_failed_shutdown() {
        let runtime = memory_runtime(vm::VmPowerState::Running, false);
        let id = VmId::new("mem-1");
        assert!(matches!(
            runtime.force_stop_vm(&id, false),
            Err(Error::ForceStopConfirmationRequired)
        ));
        assert_eq!(runtime.power_state(&id).unwrap(), vm::VmPowerState::Running);
        runtime.force_stop_vm(&id, true).unwrap();
        assert_eq!(runtime.power_state(&id).unwrap(), vm::VmPowerState::ShutOff);
    }

    #[test]
    fn console_discovery_requires_a_running_or_paused_guest() {
        let runtime = memory_runtime(vm::VmPowerState::ShutOff, false);
        let id = VmId::new("mem-1");
        assert!(matches!(
            runtime.console_endpoint(&id),
            Err(Error::InvalidState(_))
        ));
        runtime.start_vm(&id).unwrap();
        let endpoint = runtime.console_endpoint(&id).unwrap();
        assert_eq!(endpoint.protocol, vm::ConsoleProtocol::Spice);
        assert_eq!(endpoint.port, Some(5900));
        runtime.pause_vm(&id).unwrap();
        runtime.console_endpoint(&id).unwrap();
    }

    #[test]
    fn settings_updates_require_confirmation_and_a_powered_off_guest() {
        let runtime = memory_runtime(vm::VmPowerState::Running, false);
        let id = VmId::new("mem-1");
        let original = runtime.vm_settings(&id).unwrap();
        let mut edited = original.clone();
        edited.system.memory_mib = 2048;
        let refused = runtime
            .update_settings(vm::VmSettingsUpdate {
                original: original.clone(),
                edited: edited.clone(),
                confirmed: true,
            })
            .expect_err("running guest");
        assert!(matches!(refused, Error::InvalidState(_)));

        let runtime = memory_runtime(vm::VmPowerState::ShutOff, false);
        let unconfirmed = runtime
            .update_settings(vm::VmSettingsUpdate {
                original,
                edited,
                confirmed: false,
            })
            .expect_err("confirmation");
        assert!(matches!(unconfirmed, Error::SettingsConfirmationRequired));
    }

    #[test]
    fn storage_changes_require_confirmation_and_a_powered_off_guest() {
        let runtime = memory_runtime(vm::VmPowerState::Running, false);
        let id = VmId::new("mem-1");
        let refused = runtime
            .attach_disk(crate::storage::AttachDiskRequest {
                vm_id: id.clone(),
                path: "/tmp/memory.qcow2".into(),
                format: vm::DiskFormat::Qcow2,
                bus: vm::StorageControllerKind::Virtio,
                create: None,
            })
            .expect_err("running guest");
        assert!(matches!(refused, Error::InvalidState(_)));

        let unconfirmed = runtime
            .delete_volume(crate::storage::DeleteVolumeRequest {
                pool: "veyron".into(),
                name: "memory.qcow2".into(),
                confirmed: false,
            })
            .expect_err("confirmation");
        assert!(matches!(
            unconfirmed,
            Error::StorageDeleteConfirmationRequired
        ));

        let runtime = memory_runtime(vm::VmPowerState::ShutOff, false);
        runtime
            .attach_disk(crate::storage::AttachDiskRequest {
                vm_id: id,
                path: "/tmp/memory.qcow2".into(),
                format: vm::DiskFormat::Qcow2,
                bus: vm::StorageControllerKind::Virtio,
                create: None,
            })
            .unwrap();
    }

    #[test]
    fn network_changes_require_confirmation_and_a_powered_off_guest() {
        let runtime = memory_runtime(vm::VmPowerState::Running, false);
        let id = VmId::new("mem-1");
        let refused = runtime
            .attach_nic(crate::network::AttachNicRequest {
                vm_id: id.clone(),
                attachment: vm::NetworkAttachment::Isolated,
                source: String::new(),
                model: vm::NetworkModel::Virtio,
                mac_address: String::new(),
                live: false,
                confirmed: false,
            })
            .expect_err("running guest");
        assert!(matches!(refused, Error::InvalidState(_)));

        let unconfirmed = runtime
            .delete_network(crate::network::DeleteNetworkRequest {
                name: "memory".into(),
                confirmed: false,
            })
            .expect_err("confirmation");
        assert!(matches!(
            unconfirmed,
            Error::NetworkDeleteConfirmationRequired
        ));

        let runtime = memory_runtime(vm::VmPowerState::ShutOff, false);
        runtime
            .attach_nic(crate::network::AttachNicRequest {
                vm_id: id,
                attachment: vm::NetworkAttachment::Isolated,
                source: String::new(),
                model: vm::NetworkModel::Virtio,
                mac_address: String::new(),
                live: false,
                confirmed: false,
            })
            .unwrap();
    }

    #[test]
    fn live_nic_attach_needs_a_running_guest_and_live_detach_stays_refused() {
        let request = |confirmed| crate::network::AttachNicRequest {
            vm_id: VmId::new("mem-1"),
            attachment: vm::NetworkAttachment::Isolated,
            source: String::new(),
            model: vm::NetworkModel::Virtio,
            mac_address: String::new(),
            live: true,
            confirmed,
        };
        let running = memory_runtime(vm::VmPowerState::Running, false);
        running.attach_nic(request(true)).unwrap();
        assert!(matches!(
            running.attach_nic(request(false)),
            Err(Error::ConfirmationRequired)
        ));
        assert!(matches!(
            running.detach_nic(crate::network::DetachNicRequest {
                vm_id: VmId::new("mem-1"),
                index: 0,
                confirmed: true,
            }),
            Err(Error::InvalidState(_))
        ));
        for state in [vm::VmPowerState::ShutOff, vm::VmPowerState::Paused] {
            let runtime = memory_runtime(state, false);
            assert!(matches!(
                runtime.attach_nic(request(true)),
                Err(Error::InvalidState(_))
            ));
        }
    }

    #[test]
    fn snapshot_restore_and_delete_require_confirmation() {
        let runtime = memory_runtime(vm::VmPowerState::ShutOff, false);
        let id = VmId::new("mem-1");
        let restore = runtime
            .restore_snapshot(crate::snapshot::RestoreSnapshotRequest {
                vm_id: id.clone(),
                name: "before".into(),
                confirmed: false,
            })
            .expect_err("restore confirmation");
        assert!(matches!(
            restore,
            Error::SnapshotRestoreConfirmationRequired
        ));
        let delete = runtime
            .delete_snapshot(crate::snapshot::DeleteSnapshotRequest {
                vm_id: id,
                name: "before".into(),
                delete_children: false,
                confirmed: false,
            })
            .expect_err("delete confirmation");
        assert!(matches!(delete, Error::SnapshotDeleteConfirmationRequired));
    }

    #[test]
    fn clone_requires_confirmation_and_a_powered_off_source() {
        let runtime = memory_runtime(vm::VmPowerState::Running, false);
        let refused = runtime
            .clone_vm(crate::clone::CloneVmRequest {
                source_id: VmId::new("mem-1"),
                name: "memory-clone".into(),
                kind: crate::clone::CloneKind::Full,
                pool: "veyron".into(),
                disks: vec![crate::clone::CloneDiskTarget {
                    source_path: "/tmp/memory.qcow2".into(),
                    target_name: "memory-clone.qcow2".into(),
                }],
                confirmed: true,
            })
            .expect_err("running source");
        assert!(matches!(refused, Error::InvalidState(_)));

        let runtime = memory_runtime(vm::VmPowerState::ShutOff, false);
        let unconfirmed = runtime
            .clone_vm(crate::clone::CloneVmRequest {
                source_id: VmId::new("mem-1"),
                name: "memory-clone".into(),
                kind: crate::clone::CloneKind::Full,
                pool: "veyron".into(),
                disks: vec![crate::clone::CloneDiskTarget {
                    source_path: "/tmp/memory.qcow2".into(),
                    target_name: "memory-clone.qcow2".into(),
                }],
                confirmed: false,
            })
            .expect_err("clone confirmation");
        assert!(matches!(unconfirmed, Error::CloneConfirmationRequired));
    }

    #[test]
    fn start_refuses_gpu_assignment_without_binding_devices() {
        let runtime = memory_runtime(vm::VmPowerState::ShutOff, true);
        let id = VmId::new("mem-1");
        // The devices cannot be read here, so the machine must not start.
        assert!(runtime.start_vm(&id).is_err());
        assert_eq!(runtime.power_state(&id).unwrap(), vm::VmPowerState::ShutOff);
    }

    #[test]
    fn permanent_passthrough_does_not_require_dynamicgpu() {
        let mut config = VmConfig::new(VmId::new("vm-3"), "isolated-gpu");
        config.gpu.role = GpuRole::PermanentPassthrough;
        config.gpu.host_devices = vec![PciAddress::new(0, 2, 0, 0)];
        config.validate().unwrap();
        assert!(!runtime().dynamic_gpu_required_for(&config));
    }
}
