//! Runtime switching: coordinate a GPU transfer with a virtual machine.
//!
//! DynamicGPU moves the GPU. Veyron decides when, keeps a record, checks the
//! result itself, and never reports a transfer that it could not verify.

use crate::error::{Error, Result};
use crate::gpu::device::{GpuDevice, GpuInventory, Vendor};
use crate::gpu::journal::{
    RecordedFunction, TransferJournal, TransferLock, TransferRecord, TransferStage,
};
use crate::gpu::passthrough::{self, Check, GpuTarget, PciAssignments, Support, VmPciAssignment};
use crate::ids::{PciAddress, VmId};
use crate::integration::{
    DynamicGpuAvailability, ObservedGpuOwner, PreflightResult, TransferDirection, TransferEnd,
    TransferRequest,
};
use crate::runtime::AppRuntime;
use crate::vm::VmPowerState;

/// Everything to show before a GPU is transferred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffReview {
    pub direction: TransferDirection,
    pub vm_id: VmId,
    pub vm_name: String,
    pub connection: String,
    pub gpu: PciAddress,
    pub devices: Vec<PciAddress>,
    pub checks: Vec<Check>,
    /// Permission of DynamicGPU for exactly this transfer. Missing if any
    /// check refuses it.
    token: Option<String>,
}

impl HandoffReview {
    pub fn allowed(&self) -> bool {
        self.token.is_some()
    }

    fn blocker(&self) -> Error {
        Error::GpuTransfer(match passthrough::first_blocker(&self.checks) {
            Some(check) => format!(
                "{}: {}; nothing was changed",
                check.title,
                check.detail.trim_end_matches('.')
            ),
            None => "DynamicGPU does not allow this transfer; nothing was changed".into(),
        })
    }
}

/// An open transfer, as far as it is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenTransfer {
    None,
    /// A process still holds the lock.
    Running,
    /// The virtual machine of the record has the GPU, or had it.
    WithGuest(TransferRecord),
    /// Nobody knows the state of the GPU.
    Attention(TransferRecord),
    /// The record itself cannot be read.
    Unreadable(String),
}

const FILES: &str = "Files of the machine";

impl AppRuntime {
    fn journal(&self) -> Result<&TransferJournal> {
        self.transfer_journal().ok_or_else(|| {
            Error::GpuTransfer(
                "there is no folder for the transfer record, so Veyron does not transfer a GPU"
                    .into(),
            )
        })
    }

    /// Read the record. It is only a note: one whose GPU the host verifiably
    /// has again, after a restart or a return without Veyron, is deleted.
    pub fn open_transfer(&self) -> OpenTransfer {
        let Some(journal) = self.transfer_journal() else {
            return OpenTransfer::None;
        };
        match journal.is_locked() {
            Ok(false) => {}
            Ok(true) => return OpenTransfer::Running,
            Err(error) => return OpenTransfer::Unreadable(error.to_string()),
        }
        match journal.load() {
            Ok(None) => OpenTransfer::None,
            Err(error) => OpenTransfer::Unreadable(error.to_string()),
            Ok(Some(record)) => {
                let restarted = !journal.boot().is_empty() && record.boot != journal.boot();
                if (restarted || self.verify_returned(&record).is_ok())
                    && self.forget_returned(journal, &record)
                {
                    OpenTransfer::None
                } else if record.stage == TransferStage::WithGuest {
                    OpenTransfer::WithGuest(record)
                } else {
                    OpenTransfer::Attention(record)
                }
            }
        }
    }

    /// Under the lock, so that a return that starts now keeps its record.
    fn forget_returned(&self, journal: &TransferJournal, record: &TransferRecord) -> bool {
        let Ok(_lock) = journal.lock() else {
            return false;
        };
        journal.load().is_ok_and(|now| now.as_ref() == Some(record))
            && self
                .gpu_manager()
                .inventory()
                .is_ok_and(|inventory| has_recorded_drivers(&inventory, record))
            && journal.clear().is_ok()
    }

    /// Whether the GPU of the record is back without Veyron, for example with
    /// `dynamicgpu` in a terminal. The drivers that the kernel has bound decide;
    /// no machine may run with the GPU, and DynamicGPU has to agree. Whatever
    /// cannot be read counts as not returned, and the reason is the error.
    fn verify_returned(&self, record: &TransferRecord) -> std::result::Result<(), String> {
        let text = |error: Error| error.to_string();
        let devices = record.devices().map_err(text)?;
        let inventory = self.gpu_manager().inventory().map_err(text)?;
        if has_passthrough_driver(record) || !has_recorded_drivers(&inventory, record) {
            return Err(format!(
                "the drivers are not the ones from before the transfer: {}",
                current_drivers(&inventory, &devices)
            ));
        }
        if self.hypervisor_uri().unwrap_or_default() != record.connection {
            return Err(format!("Veyron is not connected to {}", record.connection));
        }
        for check in [
            self.check_dynamicgpu(&inventory, &devices),
            self.check_powered_off(record, &devices).map_err(text)?,
        ] {
            if check.blocks {
                return Err(check.detail);
            }
        }
        let report = self.dynamic_gpu().ownership(&devices).map_err(text)?;
        match report.unsettled {
            Some(reason) => Err(reason),
            None if report.owner == ObservedGpuOwner::Host => Ok(()),
            None => Err(format!("DynamicGPU reports: {}", report.detail)),
        }
    }

    /// Refuse anything that touches a GPU whose transfer is open.
    pub(crate) fn require_no_open_transfer(&self, devices: &[PciAddress]) -> Result<()> {
        let refused = |reason: String| Err(Error::GpuTransfer(reason));
        match self.open_transfer() {
            OpenTransfer::None => Ok(()),
            OpenTransfer::Running => refused("a GPU transfer is still running".into()),
            OpenTransfer::Unreadable(reason) => refused(reason),
            OpenTransfer::WithGuest(record) | OpenTransfer::Attention(record)
                if record.concerns(devices) =>
            {
                refused(format!(
                    "GPU {} was transferred for {} and is not back with the host yet",
                    record.gpu, record.vm_name
                ))
            }
            _ => Ok(()),
        }
    }

    /// A machine whose GPU is still away must not be changed or removed.
    pub(crate) fn require_no_open_transfer_of(&self, id: &VmId) -> Result<()> {
        match self.open_transfer() {
            OpenTransfer::WithGuest(record) | OpenTransfer::Attention(record)
                if record.vm_id == id.as_str() =>
            {
                Err(Error::GpuTransfer(format!(
                    "the GPU of {} is not back with the host yet",
                    record.vm_name
                )))
            }
            _ => Ok(()),
        }
    }

    /// Check a transfer to a machine and its start. Nothing is changed.
    pub fn review_gpu_start(&self, id: &VmId) -> Result<HandoffReview> {
        let open = self.open_transfer();
        self.review_start(id, &open)
    }

    fn review_start(&self, id: &VmId, open: &OpenTransfer) -> Result<HandoffReview> {
        let config = self.vm_manager().get_config(id)?;
        let connection = self.hypervisor_uri().unwrap_or_default();
        let assignments = self.vm_manager().pci_assignments()?;
        let machine = own_assignment(&assignments, id, &connection)?;
        passthrough::require_switchable(machine)?;
        let inventory = self.gpu_manager().inventory()?;
        let gpu = assigned_gpu(&inventory, machine)?;
        let target = GpuTarget {
            vm_id: id.clone(),
            vm_name: config.name.clone(),
            connection: connection.clone(),
            state: self.vm_manager().power_state(id)?,
            chipset: config.chipset,
            firmware: config.firmware,
        };
        let mut checks = vec![self.check_dynamicgpu(&inventory, &gpu.passthrough_addresses())];
        if machine.devices.iter().any(|device| device.managed) {
            checks.push(check_managed_definition(gpu));
        }
        match open {
            OpenTransfer::None => {}
            OpenTransfer::Running => checks.push(Check::blocking(
                "Open transfer",
                Support::NeedsConfiguration,
                "Another GPU transfer is still running.",
            )),
            OpenTransfer::Unreadable(reason) => checks.push(Check::blocking(
                "Open transfer",
                Support::NeedsConfiguration,
                reason.clone(),
            )),
            OpenTransfer::WithGuest(record) | OpenTransfer::Attention(record) => {
                checks.push(Check::blocking(
                    "Open transfer",
                    Support::NeedsConfiguration,
                    format!(
                        "GPU {} is not back with the host after {} used it. Return it first.",
                        record.gpu, record.vm_name
                    ),
                ));
            }
        }
        checks.extend(passthrough::check_transfer_target(
            gpu,
            &target,
            &assignments,
        ));
        checks.push(self.check_file_access(id));
        let releases = self.dynamic_gpu().releases(&gpu.passthrough_addresses());
        checks.extend(passthrough::check_transfer_source(
            &inventory, gpu, &releases,
        ));
        let review = HandoffReview {
            direction: TransferDirection::ToGuest,
            vm_id: id.clone(),
            vm_name: config.name,
            connection,
            gpu: gpu.pci_address.clone(),
            devices: gpu.passthrough_addresses(),
            checks,
            token: None,
        };
        Ok(self.with_preflight(review))
    }

    /// A machine that cannot open a file would only start to fail after the
    /// GPU has moved.
    fn check_file_access(&self, id: &VmId) -> Check {
        let review = match self.vm_manager().review_file_access(id) {
            Ok(review) => review,
            Err(error) => {
                return Check::blocking(FILES, Support::Unverified, error.to_string());
            }
        };
        if !review.problems.is_empty() {
            return Check::blocking(
                FILES,
                Support::NeedsConfiguration,
                format!("{}.", review.problems.join(". ")),
            );
        }
        if !review.grants.is_empty() {
            return Check::new(
                FILES,
                Support::Supported,
                format!(
                    "Before the GPU moves, Veyron allows QEMU's account {} to: {}. {}No path is changed.",
                    review.account,
                    review.grants.join("; "),
                    if review.administrator {
                        "An administrator has to agree. "
                    } else {
                        ""
                    }
                ),
            );
        }
        if !review.unseen.is_empty() {
            return Check::new(
                FILES,
                Support::Unverified,
                format!("{}.", review.unseen.join(". ")),
            );
        }
        Check::new(
            FILES,
            Support::Supported,
            "QEMU can open the disks, ISO images, and other files of this machine.",
        )
    }

    /// Check the return of the recorded GPU. Nothing is changed.
    pub fn review_gpu_return(&self) -> Result<HandoffReview> {
        match self.open_transfer() {
            OpenTransfer::None => Err(Error::GpuTransfer(
                "no GPU is waiting to be returned to the host".into(),
            )),
            OpenTransfer::Running => {
                Err(Error::GpuTransfer("a GPU transfer is still running".into()))
            }
            OpenTransfer::Unreadable(reason) => Err(Error::GpuTransfer(reason)),
            OpenTransfer::WithGuest(record) | OpenTransfer::Attention(record) => {
                self.review_return(&record)
            }
        }
    }

    fn review_return(&self, record: &TransferRecord) -> Result<HandoffReview> {
        let connection = self.hypervisor_uri().unwrap_or_default();
        if connection != record.connection {
            return Err(Error::GpuTransfer(format!(
                "{} belongs to {}; switch to that connection first",
                record.vm_name, record.connection
            )));
        }
        let devices = record.devices()?;
        let inventory = self.gpu_manager().inventory()?;
        let checks = vec![
            self.check_dynamicgpu(&inventory, &devices),
            self.check_powered_off(record, &devices)?,
        ];
        let review = HandoffReview {
            direction: TransferDirection::ToHost,
            vm_id: VmId::new(record.vm_id.clone()),
            vm_name: record.vm_name.clone(),
            connection,
            gpu: PciAddress::parse(&record.gpu)?,
            devices,
            checks,
            token: None,
        };
        Ok(self.with_preflight(review))
    }

    /// Neither the machine of the record nor another one with its GPU may run.
    fn check_powered_off(&self, record: &TransferRecord, devices: &[PciAddress]) -> Result<Check> {
        // The definition may be gone, but a running machine always shows up.
        let assignments = self.vm_manager().pci_assignments()?;
        let running: Vec<&str> = assignments
            .machines
            .iter()
            .filter(|machine| {
                machine.state != VmPowerState::ShutOff
                    && (machine.vm_id.as_str() == record.vm_id
                        || machine
                            .devices
                            .iter()
                            .any(|device| devices.contains(&device.address)))
            })
            .map(|machine| machine.vm_name.as_str())
            .collect();
        Ok(if !running.is_empty() {
            Check::blocking(
                "Power state",
                Support::NeedsConfiguration,
                format!("{} must be powered off.", running.join(", ")),
            )
        } else if assignments.unchecked.is_empty() {
            Check::new(
                "Power state",
                Support::Supported,
                "No running machine uses the GPU.",
            )
        } else {
            Check::blocking(
                "Power state",
                Support::Unverified,
                format!(
                    "Could not check every machine: {}",
                    assignments.unchecked.join("; ")
                ),
            )
        })
    }

    pub(crate) fn check_dynamicgpu(
        &self,
        inventory: &GpuInventory,
        devices: &[PciAddress],
    ) -> Check {
        const TITLE: &str = "DynamicGPU";
        match self.dynamic_gpu().availability() {
            DynamicGpuAvailability::Connected(info) if info.simulated != inventory.simulated => {
                Check::blocking(
                    TITLE,
                    Support::Unsupported,
                    "Simulated and real hardware must not be combined.",
                )
            }
            DynamicGpuAvailability::Connected(info)
                if devices.iter().any(|device| !info.devices.contains(device)) =>
            {
                Check::blocking(
                    TITLE,
                    Support::Unsupported,
                    format!(
                        "It moves only {}, which is not this GPU. Its confirmed primary GPU decides which GPU moves.",
                        info.devices
                            .first()
                            .map_or_else(|| "no GPU".to_string(), ToString::to_string)
                    ),
                )
            }
            DynamicGpuAvailability::Connected(info) => Check::new(
                TITLE,
                Support::Supported,
                format!("Version {} can transfer this GPU.", info.version),
            ),
            other => Check::blocking(TITLE, Support::NeedsConfiguration, other.describe()),
        }
    }

    /// Ask DynamicGPU last, and only if nothing else refuses.
    fn with_preflight(&self, mut review: HandoffReview) -> HandoffReview {
        const TITLE: &str = "DynamicGPU preflight";
        if passthrough::first_blocker(&review.checks).is_some() {
            return review;
        }
        let request = TransferRequest {
            operation: String::new(),
            direction: review.direction,
            devices: review.devices.clone(),
        };
        match self.dynamic_gpu().preflight(&request) {
            Err(error) => review.checks.push(Check::blocking(
                TITLE,
                Support::Unverified,
                error.to_string(),
            )),
            Ok(preflight) => {
                for check in preflight.checks {
                    let title = format!("DynamicGPU: {}", check.title);
                    review.checks.push(match check.result {
                        PreflightResult::Passed => {
                            Check::new(&title, Support::Supported, check.detail)
                        }
                        PreflightResult::Warning => {
                            Check::new(&title, Support::Unverified, check.detail)
                        }
                        PreflightResult::Failed => {
                            Check::blocking(&title, Support::NeedsConfiguration, check.detail)
                        }
                    });
                }
                if passthrough::first_blocker(&review.checks).is_none() {
                    review.token = preflight.token;
                    if review.token.is_none() {
                        review.checks.push(Check::blocking(
                            TITLE,
                            Support::NeedsConfiguration,
                            "DynamicGPU does not allow this transfer and gives no reason.",
                        ));
                    }
                }
            }
        }
        review
    }

    /// Transfer the GPU and start the machine after the user confirmed it.
    ///
    /// Returns what happened. An error always says where the GPU is.
    pub fn start_with_gpu(
        &self,
        reviewed: &HandoffReview,
        progress: &mut dyn FnMut(String),
    ) -> Result<String> {
        let journal = self.journal()?;
        let lock = journal.lock()?;
        let open = match journal.load()? {
            None => OpenTransfer::None,
            Some(record) => OpenTransfer::Attention(record),
        };
        if self.hypervisor_uri().unwrap_or_default() != reviewed.connection {
            return Err(outdated());
        }
        // The host may have changed while the review was open.
        let confirmed = || {
            let review = self.review_start(&reviewed.vm_id, &open)?;
            let Some(token) = review.token.clone() else {
                return Err(review.blocker());
            };
            if review.devices != reviewed.devices
                || review.token != reviewed.token
                || !reviewed.allowed()
            {
                return Err(outdated());
            }
            Ok((review, token))
        };
        let (mut review, mut token) = confirmed()?;
        // The machine must be able to start before its GPU leaves the host.
        let prepared = self
            .vm_manager()
            .prepare_file_access(&reviewed.vm_id)
            .map_err(|error| Error::GpuTransfer(format!("{error}. The GPU was not moved")))?;
        if prepared {
            // An administrator may have been asked, which takes time.
            (review, token) = confirmed()?;
        }
        let before = self.gpu_manager().inventory()?;
        let mut record = TransferRecord {
            operation: uuid::Uuid::new_v4().to_string(),
            boot: journal.boot().to_string(),
            vm_id: review.vm_id.as_str().to_string(),
            vm_name: review.vm_name.clone(),
            connection: review.connection.clone(),
            gpu: review.gpu.to_string(),
            functions: recorded_functions(&before, &review.devices)?,
            stage: TransferStage::ToGuest,
            detail: String::new(),
        };
        journal.store(&record)?;
        let verified = self.run_transfer(&review, &token, &before, &mut record, &lock, progress)?;

        record.stage = TransferStage::WithGuest;
        journal.store(&record)?;
        progress(format!("Starting {}", review.vm_name));
        match self.start_transferred(&review) {
            Ok(()) => Ok(format!(
                "GPU {} was transferred and {} is running. {verified}. Whether the guest can use the GPU is not known.",
                review.gpu, review.vm_name
            )),
            Err(error) => Err(self.undo_start(error, &verified, record, &lock, progress)),
        }
    }

    fn start_transferred(&self, review: &HandoffReview) -> Result<()> {
        // Another window may have changed the connection meanwhile.
        if self.hypervisor_uri().unwrap_or_default() != review.connection {
            self.connect_hypervisor(&review.connection)?;
        }
        let assignments = self.vm_manager().pci_assignments()?;
        let machine = own_assignment(&assignments, &review.vm_id, &review.connection)?;
        let inventory = self.gpu_manager().inventory()?;
        passthrough::require_switchable(machine)?;
        passthrough::require_ready(&inventory, machine, &assignments)?;
        self.vm_manager()
            .start_vm_with_transferred_gpu(&review.vm_id)
    }

    /// The machine did not start, so the host gets its GPU back.
    fn undo_start(
        &self,
        error: Error,
        verified: &str,
        mut record: TransferRecord,
        lock: &TransferLock,
        progress: &mut dyn FnMut(String),
    ) -> Error {
        let id = VmId::new(record.vm_id.clone());
        let off = self
            .vm_manager()
            .power_state(&id)
            .is_ok_and(|state| state == VmPowerState::ShutOff);
        if !off {
            return Error::GpuTransfer(format!(
                "{} did not start normally ({error}; {verified}), and it is not known to be powered off; the GPU was left as it is",
                record.vm_name
            ));
        }
        progress(format!(
            "{} did not start. Returning the GPU to the host",
            record.vm_name
        ));
        match self.give_back(&mut record, lock, progress) {
            Ok(_) => Error::GpuTransfer(format!(
                "{} did not start: {error}. {verified}. The GPU is back with the host",
                record.vm_name
            )),
            Err(second) => Error::GpuTransfer(format!(
                "{} did not start: {error}. {verified}. The GPU could not be returned either: {second}",
                record.vm_name
            )),
        }
    }

    /// Return the GPU after the user confirmed it, or after the machine stopped.
    pub fn return_gpu(&self, progress: &mut dyn FnMut(String)) -> Result<String> {
        let journal = self.journal()?;
        let lock = journal.lock()?;
        let mut record = journal.load()?.ok_or_else(|| {
            Error::GpuTransfer("no GPU is waiting to be returned to the host".into())
        })?;
        // Returned without Veyron meanwhile. Nothing may move it again.
        if self.verify_returned(&record).is_ok() {
            journal.clear()?;
            return Ok(format!(
                "GPU {} was already back with the host, so nothing was moved. Its host drivers are bound, and DynamicGPU agrees.",
                record.gpu
            ));
        }
        self.give_back(&mut record, &lock, progress)
    }

    fn give_back(
        &self,
        record: &mut TransferRecord,
        lock: &TransferLock,
        progress: &mut dyn FnMut(String),
    ) -> Result<String> {
        let review = self.review_return(record)?;
        let Some(token) = review.token.clone() else {
            return Err(review.blocker());
        };
        let before = self.gpu_manager().inventory()?;
        record.stage = TransferStage::ToHost;
        self.journal()?.store(record)?;
        self.run_transfer(&review, &token, &before, record, lock, progress)?;
        self.journal()?.clear()?;
        Ok(format!(
            "GPU {} is back with the host. DynamicGPU verified it, and its host drivers are bound.",
            record.gpu
        ))
    }

    /// Run one transfer and prove its result. On an error the record is either
    /// deleted, because the host verifiably has the GPU, or marked. Returns what
    /// DynamicGPU reported.
    fn run_transfer(
        &self,
        review: &HandoffReview,
        token: &str,
        before: &GpuInventory,
        record: &mut TransferRecord,
        lock: &TransferLock,
        progress: &mut dyn FnMut(String),
    ) -> Result<String> {
        let request = TransferRequest {
            operation: record.operation.clone(),
            direction: review.direction,
            devices: review.devices.clone(),
        };
        let end = self.dynamic_gpu().transfer(&request, token, lock, progress);
        progress("Checking the drivers".into());
        let after = self.gpu_manager().inventory();
        let problem = match (&end, &after) {
            (TransferEnd::StillRunning { detail }, _) => format!(
                "DynamicGPU has not finished ({detail}). It keeps running and Veyron does not end it"
            ),
            (_, Err(error)) => format!("the GPU drivers could not be read: {error}"),
            (TransferEnd::Completed { detail }, Ok(after)) => {
                let moved = match review.direction {
                    TransferDirection::ToGuest => has_passthrough_drivers(after, &review.devices),
                    TransferDirection::ToHost => has_recorded_drivers(after, record),
                };
                let lost = lost_outputs(before, after);
                if !moved {
                    format!(
                        "DynamicGPU reported success ({detail}), but the drivers are not the expected ones: {}",
                        current_drivers(after, &review.devices)
                    )
                } else if !lost.is_empty() {
                    format!(
                        "the host no longer shows a picture on {}",
                        lost.join(", ")
                    )
                } else {
                    return Ok(detail.clone());
                }
            }
            (TransferEnd::RolledBack { detail }, Ok(after))
            | (TransferEnd::NotStarted { detail }, Ok(after))
                if review.direction == TransferDirection::ToGuest
                    && has_recorded_drivers(after, record) =>
            {
                self.journal()?.clear()?;
                return Err(Error::GpuTransfer(format!(
                    "the transfer failed: {detail}. The GPU is with the host again, and {} was not started",
                    review.vm_name
                )));
            }
            (TransferEnd::NotStarted { detail }, Ok(after))
                if review.direction == TransferDirection::ToHost
                    && has_passthrough_drivers(after, &review.devices) =>
            {
                // For example a cancelled password dialog. Nothing is unclear.
                record.stage = TransferStage::WithGuest;
                self.journal()?.store(record)?;
                return Err(Error::GpuTransfer(format!(
                    "the GPU was not returned: {detail}. It is ready for another attempt with Return GPU to host"
                )));
            }
            (TransferEnd::RolledBack { detail }, Ok(after)) => format!(
                "the transfer failed: {detail}. DynamicGPU reports that it was undone; the drivers are now: {}",
                current_drivers(after, &review.devices)
            ),
            (TransferEnd::NotStarted { detail } | TransferEnd::Unknown { detail }, Ok(after)) => {
                format!(
                    "the transfer failed: {detail}. The drivers are now: {}",
                    current_drivers(after, &review.devices)
                )
            }
        };
        record.stage = TransferStage::Attention;
        record.detail = problem.clone();
        self.journal()?.store(record)?;
        Err(Error::GpuTransfer(format!(
            "{problem}. The state of the GPU is not verified"
        )))
    }
}

/// A definition that lets libvirt manage the GPU, which Veyron never writes.
///
/// Once the GPU is on `vfio-pci`, libvirt leaves it there and the setting
/// changes nothing. Intel is the exception: many Intel cards also match Intel's
/// own VFIO driver, so libvirt would replace `vfio-pci` and, when the machine
/// stops, give the GPU back to Linux by itself. DynamicGPU's libvirt check
/// refuses that as well.
fn check_managed_definition(gpu: &GpuDevice) -> Check {
    if gpu.maker() == Vendor::Intel {
        return Check::blocking(
            "Definition",
            Support::NeedsConfiguration,
            "It lets libvirt manage this Intel GPU (managed='yes'). libvirt would replace vfio-pci with Intel's own VFIO driver and give the GPU back to Linux by itself when the machine stops. Set managed='no' for each GPU function in the definition.",
        );
    }
    Check::new(
        "Definition",
        Support::Supported,
        "It lets libvirt manage the GPU (managed='yes'). That changes nothing, because the GPU is transferred before the start.",
    )
}

fn outdated() -> Error {
    Error::GpuTransfer(
        "the situation changed since the review; nothing was changed, review it again".into(),
    )
}

fn own_assignment<'a>(
    assignments: &'a PciAssignments,
    id: &VmId,
    connection: &str,
) -> Result<&'a VmPciAssignment> {
    assignments
        .machines
        .iter()
        .find(|machine| machine.vm_id == *id && machine.connection == connection)
        .ok_or_else(|| {
            Error::GpuRefused(
                "the host PCI devices of this virtual machine could not be read".into(),
            )
        })
}

/// The one GPU of the definition, which has to contain all of its functions.
fn assigned_gpu<'a>(
    inventory: &'a GpuInventory,
    machine: &VmPciAssignment,
) -> Result<&'a GpuDevice> {
    inventory
        .gpus
        .iter()
        .find(|gpu| machine.is_exactly(gpu))
        .ok_or_else(|| {
            Error::GpuRefused(
                "the devices in the definition are not exactly one GPU of this computer; remove the GPU and assign it again".into(),
            )
        })
}

fn drivers<'a>(
    inventory: &'a GpuInventory,
    devices: &'a [PciAddress],
) -> impl Iterator<Item = (&'a PciAddress, Option<&'a str>)> {
    devices.iter().map(|address| {
        let driver = inventory
            .gpus
            .iter()
            .flat_map(|gpu| &gpu.functions)
            .find(|function| function.address == *address)
            .and_then(|function| function.driver.as_deref());
        (address, driver)
    })
}

fn current_drivers(inventory: &GpuInventory, devices: &[PciAddress]) -> String {
    drivers(inventory, devices)
        .map(|(address, driver)| format!("{address} {}", driver.unwrap_or("none")))
        .collect::<Vec<_>>()
        .join(", ")
}

fn has_passthrough_drivers(inventory: &GpuInventory, devices: &[PciAddress]) -> bool {
    !devices.is_empty()
        && drivers(inventory, devices)
            .all(|(_, driver)| driver == Some(crate::gpu::device::VFIO_DRIVER))
}

fn has_recorded_drivers(inventory: &GpuInventory, record: &TransferRecord) -> bool {
    let Ok(devices) = record.devices() else {
        return false;
    };
    !devices.is_empty()
        && drivers(inventory, &devices)
            .zip(&record.functions)
            .all(|((_, driver), known)| driver == Some(known.driver.as_str()))
}

/// A record like this could not tell a returned GPU from one that is away.
fn has_passthrough_driver(record: &TransferRecord) -> bool {
    record
        .functions
        .iter()
        .any(|function| function.driver == crate::gpu::device::VFIO_DRIVER)
}

fn recorded_functions(
    inventory: &GpuInventory,
    devices: &[PciAddress],
) -> Result<Vec<RecordedFunction>> {
    drivers(inventory, devices)
        .map(|(address, driver)| {
            let driver = driver.ok_or_else(|| {
                Error::GpuTransfer(format!(
                    "{address} has no host driver that it could return to; nothing was changed"
                ))
            })?;
            Ok(RecordedFunction {
                address: address.to_string(),
                driver: driver.to_string(),
            })
        })
        .collect()
}

/// Host displays that were active before and are not any more.
fn lost_outputs(before: &GpuInventory, after: &GpuInventory) -> Vec<String> {
    let active = |inventory: &GpuInventory| -> Vec<(PciAddress, String)> {
        inventory
            .gpus
            .iter()
            .flat_map(|gpu| {
                gpu.outputs
                    .iter()
                    .filter(|output| output.enabled)
                    .map(|output| (gpu.pci_address.clone(), output.name.clone()))
            })
            .collect()
    };
    let now = active(after);
    active(before)
        .into_iter()
        .filter(|output| !now.contains(output))
        .map(|(_, name)| name)
        .collect()
}
