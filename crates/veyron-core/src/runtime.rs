use crate::error::Result;
use crate::gpu::journal::TransferJournal;
use crate::gpu::GpuManager;
use crate::integration::DynamicGpuIntegration;
use crate::status::AppStatus;
use crate::vm::config::VmConfig;
use crate::vm::VmManager;

/// How the user starts a virtual machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartMode {
    /// The ordinary start.
    Normal,
    /// Only after DynamicGPU moved the GPU. The ordinary start is refused.
    WithGpu,
}

/// Composition of Veyron's application ports.
///
/// The desktop crate constructs this with concrete adapters. Core never
/// depends on Slint, libvirt, or DynamicGPU.
pub struct AppRuntime {
    vms: Box<dyn VmManager>,
    gpus: Box<dyn GpuManager>,
    dynamic_gpu: Box<dyn DynamicGpuIntegration>,
    transfer_journal: Option<TransferJournal>,
}

impl AppRuntime {
    pub fn new(
        vms: Box<dyn VmManager>,
        gpus: Box<dyn GpuManager>,
        dynamic_gpu: Box<dyn DynamicGpuIntegration>,
    ) -> Self {
        Self {
            vms,
            gpus,
            dynamic_gpu,
            transfer_journal: None,
        }
    }

    /// Where GPU transfers are recorded. Without it none is ever started.
    pub fn with_transfer_journal(mut self, journal: TransferJournal) -> Self {
        self.transfer_journal = Some(journal);
        self
    }

    pub(crate) fn transfer_journal(&self) -> Option<&TransferJournal> {
        self.transfer_journal.as_ref()
    }

    pub fn status(&self) -> AppStatus {
        AppStatus {
            virtualization: self.vms.readiness(),
            gpu: self.gpus.readiness(),
            dynamic_gpu: self.dynamic_gpu.availability().readiness(),
        }
    }

    pub fn vm_manager(&self) -> &dyn VmManager {
        self.vms.as_ref()
    }

    pub fn connect_hypervisor(&self, uri: &str) -> Result<()> {
        self.vms.connect(uri)
    }

    pub fn disconnect_hypervisor(&self) {
        self.vms.disconnect();
    }

    pub fn hypervisor_uri(&self) -> Option<String> {
        self.vms.uri()
    }

    pub fn refresh_inventory(&self) -> Result<Vec<crate::vm::VmSummary>> {
        self.vms.list_vms()
    }

    pub fn vm_details(&self, id: &crate::ids::VmId) -> Result<crate::vm::VmDetails> {
        self.vms.get_details(id)
    }

    pub fn guest_information(
        &self,
        id: &crate::ids::VmId,
    ) -> Result<crate::guest::GuestInformation> {
        self.vms.guest_information(id)
    }

    pub fn start_vm(&self, id: &crate::ids::VmId) -> Result<()> {
        let state = self.vms.power_state(id)?;
        crate::vm::require_transition(state, crate::vm::LifecycleOp::Start)?;
        self.ensure_start_is_safe(id)?;
        self.vms.start_vm(id)
    }

    pub fn pause_vm(&self, id: &crate::ids::VmId) -> Result<()> {
        let state = self.vms.power_state(id)?;
        crate::vm::require_transition(state, crate::vm::LifecycleOp::Pause)?;
        self.vms.pause_vm(id)
    }

    pub fn resume_vm(&self, id: &crate::ids::VmId) -> Result<()> {
        let state = self.vms.power_state(id)?;
        crate::vm::require_transition(state, crate::vm::LifecycleOp::Resume)?;
        self.vms.resume_vm(id)
    }

    pub fn shutdown_vm(&self, id: &crate::ids::VmId) -> Result<()> {
        let state = self.vms.power_state(id)?;
        crate::vm::require_transition(state, crate::vm::LifecycleOp::Shutdown)?;
        self.vms.shutdown_vm(id)
    }

    pub fn force_stop_vm(&self, id: &crate::ids::VmId, confirmed: bool) -> Result<()> {
        crate::vm::require_force_stop_confirmation(confirmed)?;
        let state = self.vms.power_state(id)?;
        crate::vm::require_transition(state, crate::vm::LifecycleOp::ForceStop)?;
        self.vms.force_stop_vm(id)
    }

    pub fn vm_removal_preview(&self, id: &crate::ids::VmId) -> Result<crate::vm::VmRemovalPreview> {
        self.vms.vm_removal_preview(id)
    }

    pub fn discard_saved_state(&self, request: crate::vm::DiscardSavedStateRequest) -> Result<()> {
        request.validate()?;
        let state = self.vms.power_state(&request.vm_id)?;
        crate::vm::require_saved_state(state)?;
        self.vms.discard_saved_state(&request)
    }

    pub fn remove_vm(&self, request: crate::vm::RemoveVmRequest) -> Result<()> {
        request.validate()?;
        let state = self.vms.power_state(&request.vm_id)?;
        crate::vm::removal::require_removable_state(state)?;
        self.require_no_open_transfer_of(&request.vm_id)?;
        let preview = self.vms.vm_removal_preview(&request.vm_id)?;
        for path in &request.delete_storage_paths {
            let candidate = preview.storage.iter().find(|item| &item.path == path);
            if !candidate.is_some_and(|item| item.deletable) {
                return Err(crate::error::Error::InvalidConfig(format!(
                    "storage path {path} is not verified as Veyron-owned and safe to delete"
                )));
            }
        }
        self.vms.undefine_vm(&request)
    }

    pub fn power_state(&self, id: &crate::ids::VmId) -> Result<crate::vm::VmPowerState> {
        self.vms.power_state(id)
    }

    pub fn vm_settings(&self, id: &crate::ids::VmId) -> Result<crate::vm::VmSettings> {
        self.vms.get_settings(id)
    }

    /// Save inactive domain settings after confirmation.
    ///
    /// Running guests are refused. Disk volumes are never created, overwritten,
    /// or deleted by this path.
    pub fn update_settings(&self, update: crate::vm::VmSettingsUpdate) -> Result<()> {
        update.validate()?;
        let state = self.vms.power_state(&update.edited.id)?;
        crate::vm::VmSettings::require_offline(state)?;
        crate::usb::require_offline_usb(state)?;
        self.vms.update_settings(&update)
    }

    pub fn list_host_usb_devices(&self) -> Result<Vec<crate::usb::HostUsbDevice>> {
        self.vms.list_host_usb_devices()
    }

    pub fn list_firmware_configs(&self) -> Result<Vec<crate::hardware::FirmwareConfig>> {
        self.vms.list_firmware_configs()
    }

    pub fn host_hardware_capabilities(&self) -> Result<crate::hardware::HostHardwareCapabilities> {
        self.vms.host_hardware_capabilities()
    }

    pub fn list_storage_pools(&self) -> Result<Vec<crate::storage::StoragePoolSummary>> {
        self.vms.list_storage_pools()
    }

    pub fn list_storage_volumes(
        &self,
        pool: &str,
    ) -> Result<Vec<crate::storage::StorageVolumeSummary>> {
        self.vms.list_storage_volumes(pool)
    }

    pub fn list_host_nvme_namespaces(&self) -> Result<Vec<crate::storage::HostNvmeNamespace>> {
        self.vms.list_host_nvme_namespaces()
    }

    pub fn vm_storage(&self, id: &crate::ids::VmId) -> Result<crate::storage::VmStorageInventory> {
        self.vms.vm_storage(id)
    }

    pub fn create_volume(
        &self,
        request: crate::storage::CreateVolumeRequest,
    ) -> Result<crate::storage::StorageVolumeSummary> {
        request.validate()?;
        self.vms.create_volume(&request)
    }

    pub fn resize_volume(
        &self,
        request: crate::storage::ResizeVolumeRequest,
    ) -> Result<crate::storage::StorageVolumeSummary> {
        request.validate_request()?;
        self.vms.resize_volume(&request)
    }

    pub fn delete_volume(&self, request: crate::storage::DeleteVolumeRequest) -> Result<()> {
        request.validate()?;
        self.vms.delete_volume(&request)
    }

    pub fn attach_disk(
        &self,
        request: crate::storage::AttachDiskRequest,
    ) -> Result<crate::storage::VmStorageInventory> {
        request.validate()?;
        let state = self.vms.power_state(&request.vm_id)?;
        crate::storage::require_offline_storage(state)?;
        self.vms.attach_disk(&request)
    }

    pub fn detach_disk(
        &self,
        request: crate::storage::DetachDiskRequest,
    ) -> Result<crate::storage::VmStorageInventory> {
        request.validate()?;
        let state = self.vms.power_state(&request.vm_id)?;
        crate::storage::require_offline_storage(state)?;
        self.vms.detach_disk(&request)
    }

    pub fn add_cdrom(
        &self,
        request: crate::storage::AddCdromRequest,
    ) -> Result<crate::storage::VmStorageInventory> {
        request.validate()?;
        let state = self.vms.power_state(&request.vm_id)?;
        crate::storage::require_offline_storage(state)?;
        self.vms.add_cdrom(&request)
    }

    pub fn remove_cdrom(
        &self,
        request: crate::storage::RemoveCdromRequest,
    ) -> Result<crate::storage::VmStorageInventory> {
        request.validate()?;
        let state = self.vms.power_state(&request.vm_id)?;
        crate::storage::require_offline_storage(state)?;
        self.vms.remove_cdrom(&request)
    }

    pub fn attach_iso(
        &self,
        request: crate::storage::AttachIsoRequest,
    ) -> Result<crate::storage::VmStorageInventory> {
        request.validate()?;
        let state = self.vms.power_state(&request.vm_id)?;
        crate::storage::require_offline_storage(state)?;
        self.vms.attach_iso(&request)
    }

    pub fn detach_iso(
        &self,
        request: crate::storage::DetachIsoRequest,
    ) -> Result<crate::storage::VmStorageInventory> {
        request.validate()?;
        let state = self.vms.power_state(&request.vm_id)?;
        crate::storage::require_offline_storage(state)?;
        self.vms.detach_iso(&request)
    }

    pub fn list_networks(&self) -> Result<Vec<crate::network::VirtualNetworkSummary>> {
        self.vms.list_networks()
    }

    pub fn get_network(&self, name: &str) -> Result<crate::network::VirtualNetworkSummary> {
        self.vms.get_network(name)
    }

    pub fn repair_network(&self, name: &str) -> Result<crate::network::VirtualNetworkSummary> {
        self.vms.repair_network(name)
    }

    /// Why a machine will have no network, as far as the host is the reason.
    /// Never an error: this only adds to another message.
    pub fn guest_network_warning(&self, id: &crate::ids::VmId) -> Option<String> {
        let interfaces = self.vms.vm_nics(id).ok()?.interfaces;
        crate::network::guest_network_warning(&self.vms.list_networks().ok()?, &interfaces)
    }

    pub fn list_host_bridges(&self) -> Result<Vec<crate::network::HostBridge>> {
        self.vms.list_host_bridges()
    }

    pub fn create_network(
        &self,
        request: crate::network::CreateNetworkRequest,
    ) -> Result<crate::network::VirtualNetworkSummary> {
        request.validate()?;
        self.vms.create_network(&request)
    }

    pub fn update_network(
        &self,
        request: crate::network::UpdateNetworkRequest,
    ) -> Result<crate::network::VirtualNetworkSummary> {
        request.validate()?;
        self.vms.update_network(&request)
    }

    pub fn start_network(
        &self,
        request: crate::network::StartNetworkRequest,
    ) -> Result<crate::network::VirtualNetworkSummary> {
        request.validate()?;
        self.vms.start_network(&request)
    }

    pub fn stop_network(
        &self,
        request: crate::network::StopNetworkRequest,
    ) -> Result<crate::network::VirtualNetworkSummary> {
        request.validate()?;
        self.vms.stop_network(&request)
    }

    pub fn delete_network(&self, request: crate::network::DeleteNetworkRequest) -> Result<()> {
        request.validate()?;
        self.vms.delete_network(&request)
    }

    pub fn vm_nics(&self, id: &crate::ids::VmId) -> Result<crate::network::VmNicInventory> {
        self.vms.vm_nics(id)
    }

    pub fn attach_nic(
        &self,
        request: crate::network::AttachNicRequest,
    ) -> Result<crate::network::VmNicInventory> {
        request.validate()?;
        let state = self.vms.power_state(&request.vm_id)?;
        if request.live {
            crate::network::require_running_nic_attach(state)?;
        } else {
            crate::network::require_offline_nics(state)?;
        }
        self.vms.attach_nic(&request)
    }

    pub fn detach_nic(
        &self,
        request: crate::network::DetachNicRequest,
    ) -> Result<crate::network::VmNicInventory> {
        request.validate()?;
        let state = self.vms.power_state(&request.vm_id)?;
        crate::network::require_offline_nics(state)?;
        self.vms.detach_nic(&request)
    }

    pub fn update_nic(
        &self,
        request: crate::network::UpdateNicRequest,
    ) -> Result<crate::network::VmNicInventory> {
        request.validate()?;
        let state = self.vms.power_state(&request.vm_id)?;
        crate::network::require_offline_nics(state)?;
        self.vms.update_nic(&request)
    }

    pub fn review_nic_changes(
        &self,
        original: &[crate::network::VmNicInfo],
        edited: &[crate::network::VmNicInfo],
    ) -> Result<crate::network::NicChangeReview> {
        crate::network::review_nic_changes(original, edited)
    }

    pub fn apply_nic_changes(
        &self,
        request: crate::network::ApplyNicChangesRequest,
    ) -> Result<crate::network::VmNicInventory> {
        request.validate()?;
        let state = self.vms.power_state(&request.vm_id)?;
        crate::network::require_offline_nics(state)?;
        self.vms.apply_nic_changes(&request)
    }

    pub fn list_snapshots(
        &self,
        id: &crate::ids::VmId,
    ) -> Result<crate::snapshot::SnapshotInventory> {
        self.vms.list_snapshots(id)
    }

    pub fn create_snapshot(
        &self,
        request: crate::snapshot::CreateSnapshotRequest,
    ) -> Result<crate::snapshot::SnapshotInventory> {
        request.validate()?;
        let state = self.vms.power_state(&request.vm_id)?;
        crate::snapshot::require_snapshotable_state(state)?;
        self.vms.create_snapshot(&request)
    }

    pub fn restore_snapshot(
        &self,
        request: crate::snapshot::RestoreSnapshotRequest,
    ) -> Result<crate::snapshot::SnapshotInventory> {
        request.validate()?;
        self.vms.restore_snapshot(&request)
    }

    pub fn rename_snapshot(
        &self,
        request: crate::snapshot::RenameSnapshotRequest,
    ) -> Result<crate::snapshot::SnapshotInventory> {
        request.validate()?;
        self.vms.rename_snapshot(&request)
    }

    pub fn delete_snapshot(
        &self,
        request: crate::snapshot::DeleteSnapshotRequest,
    ) -> Result<crate::snapshot::SnapshotInventory> {
        request.validate()?;
        self.vms.delete_snapshot(&request)
    }

    pub fn clone_vm(
        &self,
        request: crate::clone::CloneVmRequest,
    ) -> Result<crate::clone::CloneVmOutcome> {
        self.clone_vm_with_control(request, &crate::clone::NoopCloneControl)
    }

    pub fn clone_vm_with_control(
        &self,
        request: crate::clone::CloneVmRequest,
        control: &dyn crate::clone::CloneControl,
    ) -> Result<crate::clone::CloneVmOutcome> {
        request.validate()?;
        let state = self.vms.power_state(&request.source_id)?;
        crate::clone::require_cloneable_state(state)?;
        if control.cancelled() {
            return Err(crate::error::Error::Interrupted(
                "clone was cancelled before any disks were copied".into(),
            ));
        }
        self.vms.clone_vm(&request, control)
    }

    /// Discover the graphical console for a running or paused virtual machine.
    ///
    /// This does not launch a viewer and does not change the VM definition.
    pub fn console_endpoint(&self, id: &crate::ids::VmId) -> Result<crate::vm::ConsoleEndpoint> {
        let state = self.vms.power_state(id)?;
        crate::vm::ConsoleEndpoint::require_suitable_state(state)?;
        self.vms.console_endpoint(id)
    }

    /// Which start fits a machine. This only selects what the user is offered;
    /// `start_vm` decides for itself.
    pub fn start_mode(&self, id: &crate::ids::VmId) -> Result<StartMode> {
        let config = self.vms.get_config(id)?;
        if config.gpu.requires_dynamicgpu() {
            return Ok(StartMode::WithGpu);
        }
        if !config.gpu.uses_host_pci_devices() && config.host_pci_devices.is_empty() {
            return Ok(StartMode::Normal);
        }
        let assignments = self.vms.pci_assignments()?;
        let connection = self.vms.uri().unwrap_or_default();
        let inventory = self.gpus.inventory()?;
        let dynamicgpu = self.dynamic_gpu.availability();
        let selection = self.dynamic_gpu.selection();
        let switches = assignments.machines.iter().any(|machine| {
            machine.vm_id == *id
                && machine.connection == connection
                && inventory.gpus.iter().any(|gpu| machine.uses(gpu))
                && crate::gpu::passthrough::starts_with_transfer(
                    &inventory,
                    machine,
                    &dynamicgpu,
                    selection.as_ref(),
                )
        });
        // Its GPU has to return first, which the same window offers.
        let away = self.require_no_open_transfer_of(id).is_err();
        Ok(if switches || away {
            StartMode::WithGpu
        } else {
            StartMode::Normal
        })
    }

    fn ensure_start_is_safe(&self, id: &crate::ids::VmId) -> Result<()> {
        let config = self.vms.get_config(id)?;
        if config.gpu.requires_dynamicgpu() {
            return Err(crate::error::Error::GpuRefused(
                "this virtual machine uses runtime GPU switching; open GPUs and choose Start with GPU, which shows every check first".into(),
            ));
        }
        if !config.gpu.uses_host_pci_devices() && config.host_pci_devices.is_empty() {
            return Ok(());
        }
        let assignments = self.vms.pci_assignments()?;
        let connection = self.vms.uri().unwrap_or_default();
        let machine = assignments
            .machines
            .iter()
            .find(|machine| machine.vm_id == *id && machine.connection == connection)
            .ok_or_else(|| {
                crate::error::Error::GpuRefused(
                    "the host PCI devices of this virtual machine could not be read".into(),
                )
            })?;
        crate::gpu::passthrough::require_startable_definition(machine)?;
        let inventory = self.gpus.inventory()?;
        crate::gpu::passthrough::require_ready_to_start(&inventory, machine, &assignments)?;
        let devices: Vec<_> = machine
            .devices
            .iter()
            .map(|device| device.address.clone())
            .collect();
        self.require_no_open_transfer(&devices)
    }

    /// Read the host's GPUs and which virtual machines refer to them.
    pub fn gpu_overview(
        &self,
    ) -> Result<(
        crate::gpu::GpuInventory,
        crate::gpu::passthrough::PciAssignments,
    )> {
        let inventory = self.gpus.inventory()?;
        // The inventory is useful without libvirt, so report the gap instead.
        let assignments = self.vms.pci_assignments().unwrap_or_else(|error| {
            crate::gpu::passthrough::PciAssignments {
                machines: Vec::new(),
                unchecked: vec![error.to_string()],
            }
        });
        Ok((inventory, assignments))
    }

    /// Check an assignment and show the change. Nothing is saved.
    pub fn review_gpu_assignment(
        &self,
        id: &crate::ids::VmId,
        gpu: &crate::ids::PciAddress,
        mode: crate::gpu::passthrough::AssignmentMode,
    ) -> Result<crate::gpu::passthrough::GpuReview> {
        use crate::gpu::passthrough::{self, AssignmentMode, GpuChange, GpuReview, GpuTarget};

        let config = self.vms.get_config(id)?;
        let state = self.vms.power_state(id)?;
        let inventory = self.gpus.inventory()?;
        // Without this list a conflict would go unnoticed.
        let assignments = self.vms.pci_assignments()?;
        let device = inventory.find(gpu).ok_or_else(|| {
            crate::error::Error::NotFound(format!("GPU {gpu}; refresh the inventory"))
        })?;
        let connection = self.vms.uri().unwrap_or_default();
        let target = GpuTarget {
            vm_id: id.clone(),
            vm_name: config.name.clone(),
            connection: connection.clone(),
            state,
            chipset: config.chipset,
            firmware: config.firmware,
        };
        let mut checks = passthrough::check_target(device, &target, &assignments, mode);
        match mode {
            AssignmentMode::Permanent => {
                checks.extend(passthrough::check_gpu(
                    &inventory,
                    device,
                    &assignments,
                    passthrough::Departure::AtBoot,
                ));
            }
            AssignmentMode::Runtime => {
                checks.push(self.check_dynamicgpu(&inventory, &device.passthrough_addresses()));
                checks.extend(passthrough::check_runtime_gpu(&inventory, device));
            }
        }
        let change = GpuChange::Assign {
            vm_id: id.clone(),
            devices: device.passthrough_addresses(),
            mode,
        };
        let preview = match passthrough::first_blocker(&checks) {
            Some(_) => None,
            None => Some(self.vms.preview_gpu_change(&change)?),
        };
        Ok(GpuReview {
            change,
            vm_name: config.name,
            connection,
            gpu: Some(gpu.clone()),
            checks,
            preview,
            host_steps: match mode {
                AssignmentMode::Permanent => passthrough::host_steps(&inventory, device),
                AssignmentMode::Runtime => Vec::new(),
            },
        })
    }

    /// Show what removing the GPU from a machine changes. Nothing is saved.
    pub fn review_gpu_removal(
        &self,
        id: &crate::ids::VmId,
    ) -> Result<crate::gpu::passthrough::GpuReview> {
        let config = self.vms.get_config(id)?;
        let change = crate::gpu::passthrough::GpuChange::Remove { vm_id: id.clone() };
        let preview = self.vms.preview_gpu_change(&change)?;
        Ok(crate::gpu::passthrough::GpuReview {
            change,
            vm_name: config.name,
            connection: self.vms.uri().unwrap_or_default(),
            gpu: None,
            checks: Vec::new(),
            preview: Some(preview),
            host_steps: Vec::new(),
        })
    }

    /// Save a reviewed change after the user confirmed it.
    ///
    /// The checks run again, because the host or another machine may have
    /// changed while the review was open. Host drivers are not touched.
    pub fn apply_gpu_review(&self, review: &crate::gpu::passthrough::GpuReview) -> Result<()> {
        use crate::error::Error;
        use crate::gpu::passthrough::GpuChange;

        let outdated = || {
            Error::GpuRefused(
                "the situation changed since the review; review the change again".into(),
            )
        };
        if self.vms.uri().unwrap_or_default() != review.connection {
            return Err(outdated());
        }
        let reviewed = review.preview.as_ref().ok_or_else(|| {
            Error::GpuRefused("this assignment was refused by a compatibility check".into())
        })?;
        self.require_no_open_transfer_of(review.change.vm_id())?;
        if let (Some(gpu), GpuChange::Assign { mode, devices, .. }) = (&review.gpu, &review.change)
        {
            self.require_no_open_transfer(devices)?;
            let now = self.review_gpu_assignment(review.change.vm_id(), gpu, *mode)?;
            if let Some(blocker) = crate::gpu::passthrough::first_blocker(&now.checks) {
                return Err(Error::GpuRefused(
                    blocker.detail.trim_end_matches('.').to_string(),
                ));
            }
            if now.change != review.change {
                return Err(outdated());
            }
        }
        self.vms
            .apply_gpu_change(&review.change, reviewed.fingerprint)
    }

    /// Validate, allocate storage, and define a new inactive virtual machine.
    ///
    /// DynamicGPU is not contacted during creation.
    pub fn create_vm(
        &self,
        mut request: crate::vm::VmCreateRequest,
    ) -> Result<crate::vm::VmCreateOutcome> {
        if request.config.id.as_str().is_empty() || request.config.id.as_str() == "pending" {
            request.config.id = crate::vm::fresh_vm_id();
        }
        request.config.host_pci_devices = request.config.gpu.host_devices.clone();
        request.validate()?;
        self.vms.create_vm(&request)
    }

    pub fn inspect_import(
        &self,
        request: crate::portability::ImportInspectRequest,
    ) -> Result<crate::portability::ImportReview> {
        request.validate()?;
        let mut review = self.vms.inspect_import(&request)?;
        review.gpu_plan = self.plan_gpu_restore(&review.passthrough).describe();
        Ok(review)
    }

    /// Unpack a packed export next to its archive and return the folder.
    pub fn unpack_import(
        &self,
        archive: &str,
        control: &dyn crate::portability::OperationControl,
    ) -> Result<String> {
        self.vms.unpack_import(archive, control)
    }

    /// Delete what an unfinished import or export left behind.
    pub fn discard_unfinished(&self, folder: &str) -> Result<()> {
        self.vms.discard_unfinished(folder)
    }

    /// Whether the GPU of an exported machine is also in this computer.
    fn plan_gpu_restore(
        &self,
        records: &[crate::gpu::restore::PassthroughRecord],
    ) -> crate::gpu::restore::GpuRestore {
        use crate::gpu::restore::{plan, GpuRestore};
        if records.is_empty() {
            return GpuRestore::Nothing;
        }
        match self.gpus.inventory() {
            Ok(inventory) => plan(records, &inventory, |gpu| {
                let Some(device) = inventory.find(gpu) else {
                    return false;
                };
                let check = self.check_dynamicgpu(&inventory, &device.passthrough_addresses());
                crate::gpu::passthrough::first_blocker(std::slice::from_ref(&check)).is_none()
            }),
            Err(error) => GpuRestore::Manual(format!(
                "The machine used PCI devices, but the GPUs of this computer could not be read ({error}). None is assigned."
            )),
        }
    }

    /// Assign the matching GPU to an imported machine, through the same checks
    /// as an assignment by hand. Returns what happened. The import is complete
    /// either way.
    fn restore_gpu(
        &self,
        vm: &crate::ids::VmId,
        records: &[crate::gpu::restore::PassthroughRecord],
    ) -> Option<String> {
        use crate::gpu::passthrough::{first_blocker, AssignmentMode};
        use crate::gpu::restore::GpuRestore;
        let (gpu, name, mode) = match self.plan_gpu_restore(records) {
            GpuRestore::Nothing => return None,
            GpuRestore::Manual(text) => return Some(text),
            GpuRestore::Assign { gpu, name, mode } => (gpu, name, mode),
        };
        let assigned = self
            .review_gpu_assignment(vm, &gpu, mode)
            .and_then(|review| match first_blocker(&review.checks) {
                Some(blocker) => Err(crate::error::Error::GpuRefused(blocker.detail.clone())),
                None => self.apply_gpu_review(&review),
            });
        Some(match (assigned, mode) {
            (Ok(()), AssignmentMode::Runtime) => format!(
                "{name} was assigned again. DynamicGPU moves it to the machine at each start and back afterwards."
            ),
            (Ok(()), AssignmentMode::Permanent) => format!(
                "{name} was assigned again permanently. The machine starts only while the GPU is bound to vfio-pci."
            ),
            (Err(error), _) => format!(
                "{name} matches the GPU of the original machine but was not assigned: {}. Open the GPU window to assign it once that is solved.",
                error.to_string().trim_end_matches('.')
            ),
        })
    }

    /// Copy disks if requested and define an imported VM after confirmation.
    ///
    /// Source files are never modified. Disks that were copied completely stay
    /// when an import stops, and the next attempt continues with them.
    pub fn import_vm(
        &self,
        request: crate::portability::ImportRequest,
        control: &dyn crate::portability::OperationControl,
    ) -> Result<crate::portability::ImportOutcome> {
        request.validate()?;
        // Read before the import, which may finish and use up its own records.
        let records = self.vms.inspect_import(&request.inspect)?.passthrough;
        let mut outcome = self.vms.import_vm(&request, control)?;
        outcome
            .notes
            .extend(self.restore_gpu(&outcome.summary.id, &records));
        Ok(outcome)
    }

    /// Export a VM definition or a portable package without modifying the source.
    pub fn export_vm(
        &self,
        mut request: crate::portability::ExportRequest,
        control: &dyn crate::portability::OperationControl,
    ) -> Result<crate::portability::ExportOutcome> {
        request.validate()?;
        if matches!(request.kind, crate::portability::ExportKind::Complete) {
            let state = self.vms.power_state(&request.vm_id)?;
            if !matches!(state, crate::vm::VmPowerState::ShutOff) {
                return Err(crate::error::Error::InvalidState(
                    "complete exports require a powered-off virtual machine so disk contents stay consistent".into(),
                ));
            }
        }
        request.passthrough = self.passthrough_records(&request.vm_id)?;
        self.vms.export_vm(&request, control)
    }

    /// What the PCI devices of a machine are, for its export.
    fn passthrough_records(
        &self,
        id: &crate::ids::VmId,
    ) -> Result<Vec<crate::gpu::restore::PassthroughRecord>> {
        let runtime = self.vms.get_config(id)?.gpu.role == crate::gpu::GpuRole::DynamicHandoff;
        let mut records: Vec<_> = self
            .vms
            .pci_assignments()?
            .machines
            .into_iter()
            .filter(|machine| machine.vm_id == *id)
            .flat_map(|machine| {
                let runtime = runtime || machine.role == crate::gpu::GpuRole::DynamicHandoff;
                machine.devices.into_iter().map(move |device| {
                    crate::gpu::restore::PassthroughRecord {
                        address: device.address.to_string(),
                        runtime,
                        managed: device.managed,
                        ..Default::default()
                    }
                })
            })
            .collect();
        if !records.is_empty() {
            if let Ok(inventory) = self.gpus.inventory() {
                crate::gpu::restore::describe(&mut records, &inventory);
            }
        }
        Ok(records)
    }

    pub fn read_domain_xml(&self, id: &crate::ids::VmId) -> Result<String> {
        self.vms.read_domain_xml(id)
    }

    pub fn storage_pool_path(&self, pool: &str) -> Result<String> {
        self.vms.storage_pool_path(pool)
    }

    pub fn list_templates(&self) -> Result<Vec<crate::template::VmTemplate>> {
        crate::template::list_templates()
    }

    pub fn load_template(&self, id: &str) -> Result<crate::template::VmTemplate> {
        crate::template::load_template(id)
    }

    pub fn save_template(&self, template: &crate::template::VmTemplate) -> Result<()> {
        crate::template::save_template(template)
    }

    pub fn delete_template(&self, request: crate::template::DeleteTemplateRequest) -> Result<()> {
        crate::template::delete_template(&request)
    }

    pub fn save_template_from_vm(
        &self,
        id: &crate::ids::VmId,
        name: &str,
        workload: &str,
        disk_size_gib: u32,
    ) -> Result<crate::template::VmTemplate> {
        let settings = self.vms.get_settings(id)?;
        let config = self.vms.get_config(id)?;
        let mut template =
            crate::template::template_from_settings(&settings, name, workload, disk_size_gib)?;
        template.os_type = config.os_type;
        template.gpu_mode = match config.gpu.role {
            crate::gpu::device::GpuRole::PermanentPassthrough => "permanent-passthrough".into(),
            crate::gpu::device::GpuRole::DynamicHandoff => "dynamic-handoff".into(),
            crate::gpu::device::GpuRole::Emulated => "emulated".into(),
        };
        template.gpu_devices = config
            .gpu
            .host_devices
            .iter()
            .map(ToString::to_string)
            .collect();
        crate::template::save_template(&template)?;
        Ok(template)
    }

    pub fn create_vm_from_template(
        &self,
        template_id: &str,
        name: &str,
        confirmed: bool,
    ) -> Result<crate::vm::VmCreateOutcome> {
        let template = crate::template::load_template(template_id)?;
        let mut request = template.create_request(name)?;
        request.confirmed = confirmed;
        self.create_vm(request)
    }

    pub fn load_automation(&self) -> Result<crate::automation::AutomationStore> {
        crate::automation::load_automation()
    }

    pub fn save_automation(&self, store: &crate::automation::AutomationStore) -> Result<()> {
        crate::automation::save_automation(store)
    }

    pub fn save_vm_automation(&self, entry: crate::automation::VmAutomation) -> Result<()> {
        let mut store = crate::automation::load_automation()?;
        crate::automation::upsert_vm_automation(&mut store, entry)?;
        crate::automation::save_automation(&store)
    }

    /// Start selected VMs in order when automation is enabled.
    pub fn run_startup_automation(&self) -> Result<Vec<crate::automation::AutomationEvent>> {
        let mut store = crate::automation::load_automation()?;
        let uri = self
            .hypervisor_uri()
            .unwrap_or_else(|| "qemu:///session".into());
        let plan = crate::automation::startup_plan(&store, &uri);
        if plan.is_empty() {
            store.last_status = if store.enabled {
                "No virtual machines are configured for automatic startup.".into()
            } else {
                "Automation is disabled.".into()
            };
            store.last_error.clear();
            crate::automation::save_automation(&store)?;
            return Ok(Vec::new());
        }
        let mut events = Vec::new();
        for item in plan {
            if item.start_delay_secs > 0 {
                std::thread::sleep(std::time::Duration::from_secs(u64::from(
                    item.start_delay_secs,
                )));
            }
            if let Err(error) = crate::automation::run_hook(
                &item.start_hook,
                &uri,
                &item.vm_id,
                &item.vm_name,
                "start",
            ) {
                let event = crate::automation::AutomationEvent {
                    vm_id: item.vm_id.clone(),
                    vm_name: item.vm_name.clone(),
                    action: "start-hook".into(),
                    ok: false,
                    message: error.to_string(),
                };
                store.last_status = format!("Automatic startup failed for {}.", item.vm_name);
                store.last_error = event.message.clone();
                crate::automation::save_automation(&store)?;
                events.push(event);
                return Ok(events);
            }
            match self.start_vm(&crate::ids::VmId::new(item.vm_id.clone())) {
                Ok(()) => events.push(crate::automation::AutomationEvent {
                    vm_id: item.vm_id.clone(),
                    vm_name: item.vm_name.clone(),
                    action: "start".into(),
                    ok: true,
                    message: format!("Started {}.", item.vm_name),
                }),
                Err(error) => {
                    let event = crate::automation::AutomationEvent {
                        vm_id: item.vm_id.clone(),
                        vm_name: item.vm_name.clone(),
                        action: "start".into(),
                        ok: false,
                        message: error.to_string(),
                    };
                    store.last_status = format!("Automatic startup failed for {}.", item.vm_name);
                    store.last_error = event.message.clone();
                    crate::automation::save_automation(&store)?;
                    events.push(event);
                    return Ok(events);
                }
            }
        }
        store.last_status = format!("Started {} virtual machine(s) automatically.", events.len());
        store.last_error.clear();
        crate::automation::save_automation(&store)?;
        Ok(events)
    }

    /// Shut down selected VMs when automation is enabled.
    pub fn run_shutdown_automation(&self) -> Result<Vec<crate::automation::AutomationEvent>> {
        let mut store = crate::automation::load_automation()?;
        let uri = self
            .hypervisor_uri()
            .unwrap_or_else(|| "qemu:///session".into());
        let plan = crate::automation::shutdown_plan(&store, &uri);
        let mut events = Vec::new();
        if plan.is_empty() {
            return Ok(events);
        }
        for item in plan {
            if let Err(error) = crate::automation::run_hook(
                &item.stop_hook,
                &uri,
                &item.vm_id,
                &item.vm_name,
                "stop",
            ) {
                events.push(crate::automation::AutomationEvent {
                    vm_id: item.vm_id.clone(),
                    vm_name: item.vm_name.clone(),
                    action: "stop-hook".into(),
                    ok: false,
                    message: error.to_string(),
                });
                continue;
            }
            let id = crate::ids::VmId::new(item.vm_id.clone());
            match self.power_state(&id) {
                Ok(state) if state.is_active() => match self.shutdown_vm(&id) {
                    Ok(()) => events.push(crate::automation::AutomationEvent {
                        vm_id: item.vm_id.clone(),
                        vm_name: item.vm_name.clone(),
                        action: "shutdown".into(),
                        ok: true,
                        message: format!("Requested shutdown for {}.", item.vm_name),
                    }),
                    Err(error) => events.push(crate::automation::AutomationEvent {
                        vm_id: item.vm_id.clone(),
                        vm_name: item.vm_name.clone(),
                        action: "shutdown".into(),
                        ok: false,
                        message: error.to_string(),
                    }),
                },
                Ok(_) => events.push(crate::automation::AutomationEvent {
                    vm_id: item.vm_id.clone(),
                    vm_name: item.vm_name.clone(),
                    action: "shutdown".into(),
                    ok: true,
                    message: format!("{} was already powered off.", item.vm_name),
                }),
                Err(error) => events.push(crate::automation::AutomationEvent {
                    vm_id: item.vm_id.clone(),
                    vm_name: item.vm_name.clone(),
                    action: "shutdown".into(),
                    ok: false,
                    message: error.to_string(),
                }),
            }
        }
        let failed = events.iter().any(|event| !event.ok);
        store.last_status = if failed {
            "Automatic shutdown finished with errors.".into()
        } else {
            "Automatic shutdown completed.".into()
        };
        store.last_error = events
            .iter()
            .filter(|event| !event.ok)
            .map(|event| event.message.clone())
            .collect::<Vec<_>>()
            .join(" ");
        crate::automation::save_automation(&store)?;
        Ok(events)
    }

    pub fn gpu_manager(&self) -> &dyn GpuManager {
        self.gpus.as_ref()
    }

    pub fn dynamic_gpu(&self) -> &dyn DynamicGpuIntegration {
        self.dynamic_gpu.as_ref()
    }

    /// Dynamic GPU handoff is optional. Ordinary VM configuration does not
    /// consult this path.
    pub fn dynamic_gpu_required_for(&self, config: &VmConfig) -> bool {
        config.gpu.requires_dynamicgpu()
    }
}
