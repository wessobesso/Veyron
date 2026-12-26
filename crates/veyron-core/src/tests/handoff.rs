//! Runtime switching with a simulated host. Nothing here touches hardware.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::gpu::device::{
    DeviceNode, DisplayOutput, FunctionKind, GpuDevice, GpuInventory, GpuProcess, IommuState,
    PciFunction, StartedProgram, Vendor, VfioState,
};
use crate::gpu::handoff::OpenTransfer;
use crate::gpu::journal::{TransferJournal, TransferLock, TransferStage};
use crate::gpu::passthrough::{AssignedPciDevice, AssignmentMode, VmPciAssignment};
use crate::integration::*;

const HOST: [&str; 2] = ["nvidia", "snd_hda_intel"];
const GUEST: [&str; 2] = ["vfio-pci", "vfio-pci"];

fn addresses() -> Vec<PciAddress> {
    vec![
        PciAddress::new(0, 0xe2, 0, 0),
        PciAddress::new(0, 0xe2, 0, 1),
    ]
}

fn function(address: PciAddress, kind: FunctionKind, group: u32, driver: &str) -> PciFunction {
    PciFunction {
        address,
        vendor_id: 1,
        device_id: 2,
        kind,
        name: "Device".into(),
        driver: Some(driver.into()),
        driver_override: None,
        available_drivers: Vec::new(),
        iommu_group: Some(group),
        reset_methods: Vec::new(),
        linked_to_gpu: false,
    }
}

fn gpu(functions: Vec<PciFunction>, output: &str, enabled: bool) -> GpuDevice {
    GpuDevice {
        pci_address: functions[0].address.clone(),
        vendor: "Test".into(),
        product: "GPU".into(),
        current_driver: functions[0].driver.clone(),
        iommu_group: functions[0].iommu_group,
        vendor_id: 1,
        device_id: 2,
        integrated: false,
        boot_display: enabled,
        functions,
        group_neighbours: Vec::new(),
        outputs: vec![DisplayOutput {
            name: output.into(),
            connected: enabled,
            enabled,
        }],
        processes: Vec::new(),
        started: Vec::new(),
        device_nodes: Vec::new(),
        capabilities: Vec::new(),
    }
}

fn host() -> GpuInventory {
    let [first, second] = <[PciAddress; 2]>::try_from(addresses()).unwrap();
    GpuInventory {
        iommu: IommuState::Active,
        iommu_groups: 2,
        vfio: VfioState::Loaded,
        gpus: vec![
            gpu(
                vec![function(
                    PciAddress::new(0, 0, 2, 0),
                    FunctionKind::Display,
                    0,
                    "i915",
                )],
                "eDP-1",
                true,
            ),
            gpu(
                vec![
                    function(first, FunctionKind::Display, 9, HOST[0]),
                    function(second, FunctionKind::Audio, 9, HOST[1]),
                ],
                "HDMI-A-1",
                false,
            ),
        ],
        hidden_processes: 0,
        simulated: false,
    }
}

type Host = Arc<Mutex<GpuInventory>>;

fn bind(host: &Host, drivers: [&str; 2]) {
    let mut host = host.lock().unwrap();
    for (function, driver) in host.gpus[1].functions.iter_mut().zip(drivers) {
        function.driver = Some(driver.into());
    }
}

fn drivers(host: &Host) -> Vec<String> {
    host.lock().unwrap().gpus[1]
        .functions
        .iter()
        .map(|function| function.driver.clone().unwrap())
        .collect()
}

struct HostGpus(Host);

impl gpu::GpuManager for HostGpus {
    fn readiness(&self) -> BackendReadiness {
        BackendReadiness::Ready
    }

    fn inventory(&self) -> Result<GpuInventory> {
        Ok(self.0.lock().unwrap().clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Fault {
    None,
    Absent,
    PreflightFails,
    RollsBack,
    /// Claims a rollback, but the drivers differ.
    RollbackLies,
    /// Claims success, but nothing moved.
    Lies,
    Crashes,
    Hangs,
    BlanksDisplay,
    ReturnFails,
    OtherScript,
    /// The password dialog for the return was cancelled.
    ReturnCancelled,
    /// DynamicGPU's own state is not settled, whatever the drivers are.
    Unsettled,
    /// DynamicGPU cannot say who has the GPU.
    NoOwner,
}

/// What the fake `dynamicgpu run` was asked to start.
type Launches = Arc<Mutex<Vec<Vec<String>>>>;

struct Transfers {
    host: Host,
    fault: Arc<Mutex<Fault>>,
    log: Arc<Mutex<Vec<TransferDirection>>>,
    launches: Launches,
    selection: Arc<Mutex<Option<DynamicGpuSelection>>>,
    offload: Arc<Mutex<OffloadAvailability>>,
    /// While set, a start waits until it receives something.
    gate: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
}

impl DynamicGpuIntegration for Transfers {
    fn availability(&self) -> DynamicGpuAvailability {
        match *self.fault.lock().unwrap() {
            Fault::Absent => DynamicGpuAvailability::Absent {
                reason: "not installed".into(),
            },
            _ => DynamicGpuAvailability::Connected(DynamicGpuInfo {
                version: "1".into(),
                program: "test".into(),
                devices: addresses(),
                simulated: false,
                engines: vec![TransferEngine::Program],
            }),
        }
    }

    fn probe(&self) -> DynamicGpuAvailability {
        self.availability()
    }

    fn ownership(&self, _: &[PciAddress]) -> Result<OwnershipReport> {
        let fault = *self.fault.lock().unwrap();
        if fault == Fault::NoOwner {
            return Err(Error::DynamicGpuUnavailable("no answer".into()));
        }
        let bound: Vec<_> = self.host.lock().unwrap().gpus[1]
            .functions
            .iter()
            .map(|function| function.driver.clone().unwrap_or_default())
            .collect();
        Ok(OwnershipReport {
            owner: if bound == HOST {
                ObservedGpuOwner::Host
            } else if bound == GUEST {
                ObservedGpuOwner::Guest
            } else {
                ObservedGpuOwner::Unknown
            },
            detail: bound.join(", "),
            unsettled: matches!(fault, Fault::Unsettled | Fault::Hangs)
                .then(|| "a switch is not finished".into()),
        })
    }

    fn selection(&self) -> Option<DynamicGpuSelection> {
        self.selection.lock().unwrap().clone()
    }

    fn offload(&self) -> OffloadAvailability {
        self.offload.lock().unwrap().clone()
    }

    fn start_program(
        &self,
        request: &OffloadRequest,
        ended: Box<dyn FnOnce(OffloadEnd) + Send>,
    ) -> Result<OffloadStarted> {
        assert_eq!(request.gpu, addresses()[0]);
        let gate = self.gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.recv().unwrap();
        }
        self.launches.lock().unwrap().push(request.command.clone());
        ended(OffloadEnd::Exited(0));
        Ok(OffloadStarted {
            pid: 4242,
            name: request.command[0].clone(),
            output: None,
            ended_early: None,
            confirmed: true,
        })
    }

    /// As DynamicGPU does with the sound server.
    fn releases(&self, _: &[PciAddress]) -> Vec<u32> {
        self.host.lock().unwrap().gpus[1]
            .processes
            .iter()
            .filter(|process| process.name == "wireplumber")
            .map(|process| process.pid)
            .collect()
    }

    fn preflight(&self, _: &TransferRequest) -> Result<TransferPreflight> {
        let failed = *self.fault.lock().unwrap() == Fault::PreflightFails;
        Ok(TransferPreflight {
            checks: vec![PreflightCheck {
                title: "References".into(),
                result: if failed {
                    PreflightResult::Failed
                } else {
                    PreflightResult::Passed
                },
                detail: "driver in use".into(),
            }],
            token: match *self.fault.lock().unwrap() {
                Fault::PreflightFails => None,
                Fault::OtherScript => Some("other".into()),
                _ => Some("token".into()),
            },
        })
    }

    fn transfer(
        &self,
        request: &TransferRequest,
        token: &str,
        _: &TransferLock,
        progress: &mut dyn FnMut(String),
    ) -> TransferEnd {
        assert_eq!(token, "token");
        assert_eq!(request.devices, addresses());
        self.log.lock().unwrap().push(request.direction);
        progress("moving".into());
        let detail = String::from("reported");
        let to_guest = request.direction == TransferDirection::ToGuest;
        let target = if to_guest { GUEST } else { HOST };
        match *self.fault.lock().unwrap() {
            Fault::RollsBack => return TransferEnd::RolledBack { detail },
            Fault::RollbackLies => {
                bind(&self.host, ["vfio-pci", HOST[1]]);
                return TransferEnd::RolledBack { detail };
            }
            Fault::Lies => return TransferEnd::Completed { detail },
            Fault::Crashes => {
                bind(&self.host, ["vfio-pci", HOST[1]]);
                return TransferEnd::Unknown { detail };
            }
            Fault::Hangs => return TransferEnd::StillRunning { detail },
            Fault::BlanksDisplay => {
                self.host.lock().unwrap().gpus[0].outputs[0].enabled = false;
            }
            Fault::ReturnCancelled if !to_guest => return TransferEnd::NotStarted { detail },
            Fault::ReturnFails if !to_guest => return TransferEnd::Unknown { detail },
            _ => {}
        }
        bind(&self.host, target);
        TransferEnd::Completed { detail }
    }
}

/// How many setups exist. While a program is being started, it holds a copy of
/// every open file for a moment, and with it the lock of a transfer that has
/// just ended. So a test of this process that starts programs waits for zero
/// and keeps this locked meanwhile.
static SETUPS: Mutex<usize> = Mutex::new(0);

fn setups() -> std::sync::MutexGuard<'static, usize> {
    SETUPS.lock().unwrap_or_else(|failed| failed.into_inner())
}

/// For tests that start programs: no transfer is tested while this is kept.
pub(crate) fn without_transfers() -> std::sync::MutexGuard<'static, usize> {
    loop {
        let count = setups();
        if *count == 0 {
            return count;
        }
        drop(count);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

struct Setup {
    runtime: AppRuntime,
    host: Host,
    fault: Arc<Mutex<Fault>>,
    log: Arc<Mutex<Vec<TransferDirection>>>,
    launches: Launches,
    selection: Arc<Mutex<Option<DynamicGpuSelection>>>,
    offload: Arc<Mutex<OffloadAvailability>>,
    gate: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
    folder: PathBuf,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
        *setups() -= 1;
    }
}

fn machine(id: &str, role: GpuRole) -> VmPciAssignment {
    VmPciAssignment {
        vm_id: VmId::new(id),
        vm_name: id.into(),
        connection: "qemu:///session".into(),
        state: vm::VmPowerState::ShutOff,
        role,
        saved_by_veyron: true,
        devices: addresses()
            .into_iter()
            .map(|address| AssignedPciDevice {
                address,
                in_definition: true,
                managed: false,
            })
            .collect(),
    }
}

fn setup_with(fault: Fault, change: impl FnOnce(&mut MemoryVms)) -> Setup {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    *setups() += 1;
    let folder = std::env::temp_dir().join(format!(
        "veyron-handoff-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let host: Host = Arc::new(Mutex::new(host()));
    let fault = Arc::new(Mutex::new(fault));
    let log = Arc::default();
    let launches = Launches::default();
    let selection = Arc::new(Mutex::new(Some(selection(true))));
    let offload = Arc::new(Mutex::new(OffloadAvailability::Available {
        program: "dynamicgpu test".into(),
        simulated: false,
    }));
    let gate = Arc::default();
    let mut vms = MemoryVms::new(vm::VmPowerState::ShutOff, false);
    vms.assignments = vec![machine("mem-1", GpuRole::DynamicHandoff)];
    change(&mut vms);
    let runtime = AppRuntime::new(
        Box::new(vms),
        Box::new(HostGpus(Arc::clone(&host))),
        Box::new(Transfers {
            host: Arc::clone(&host),
            fault: Arc::clone(&fault),
            log: Arc::clone(&log),
            launches: Arc::clone(&launches),
            selection: Arc::clone(&selection),
            offload: Arc::clone(&offload),
            gate: Arc::clone(&gate),
        }),
    )
    .with_transfer_journal(TransferJournal::new(&folder));
    Setup {
        runtime,
        host,
        fault,
        log,
        launches,
        selection,
        offload,
        gate,
        folder,
    }
}

fn setup(fault: Fault) -> Setup {
    setup_with(fault, |_| {})
}

/// DynamicGPU's roles: the Intel GPU stays, the second GPU moves.
fn selection(confirmed: bool) -> DynamicGpuSelection {
    let role = |address: PciAddress, vendor| RoleGpu {
        address,
        name: "GPU".into(),
        vendor,
    };
    DynamicGpuSelection {
        cpu: Vendor::Intel,
        host: Some(role(PciAddress::new(0, 0, 2, 0), Vendor::Intel)),
        primary: Some(role(addresses()[0].clone(), Vendor::Nvidia)),
        roles_confirmed: confirmed,
        implementations: Vec::new(),
        status: SelectionStatus::Verified,
        reasons: Vec::new(),
        changes: Vec::new(),
        verified_with_scripts: true,
        primary_devices: addresses(),
        can_switch: true,
    }
}

impl Setup {
    fn id(&self) -> VmId {
        VmId::new("mem-1")
    }

    fn start(&self) -> Result<String> {
        let review = self.runtime.review_gpu_start(&self.id())?;
        assert!(review.allowed(), "{:?}", review.checks);
        self.runtime.start_with_gpu(&review, &mut |_| {})
    }

    fn running(&self) -> bool {
        self.runtime.power_state(&self.id()).unwrap() == vm::VmPowerState::Running
    }

    fn transfers(&self) -> usize {
        self.log.lock().unwrap().len()
    }

    fn needs_attention(&self) -> bool {
        matches!(self.runtime.open_transfer(), OpenTransfer::Attention(_))
    }
}

#[test]
fn a_machine_gets_the_gpu_and_the_host_gets_it_back() {
    let test = setup(Fault::None);
    let message = test.start().unwrap();
    assert!(message.contains("not known"), "{message}");
    assert!(test.running());
    assert_eq!(drivers(&test.host), GUEST);
    assert!(matches!(
        test.runtime.open_transfer(),
        OpenTransfer::WithGuest(_)
    ));
    // Not while the guest uses it.
    let early = test.runtime.return_gpu(&mut |_| {}).unwrap_err();
    assert!(early.to_string().contains("powered off"), "{early}");
    assert_eq!(drivers(&test.host), GUEST);

    test.runtime.shutdown_vm(&test.id()).unwrap();
    test.runtime.return_gpu(&mut |_| {}).unwrap();
    assert_eq!(drivers(&test.host), HOST);
    assert_eq!(test.runtime.open_transfer(), OpenTransfer::None);
    assert!(test.runtime.return_gpu(&mut |_| {}).is_err());
    // And again, without a restart.
    test.start().unwrap();
}

#[test]
fn the_ordinary_start_never_transfers() {
    let test = setup(Fault::None);
    let refused = test.runtime.start_vm(&test.id()).unwrap_err();
    assert!(refused.to_string().contains("Start with GPU"));
    assert_eq!(test.transfers(), 0);
}

#[test]
fn reviews_refuse_before_anything_moves() {
    let refuse = |test: &Setup, expected: &str| {
        let review = test.runtime.review_gpu_start(&test.id()).unwrap();
        assert!(!review.allowed());
        assert!(
            review
                .checks
                .iter()
                .any(|check| check.blocks && check.detail.contains(expected)),
            "{expected}: {:?}",
            review.checks
        );
        assert!(test.runtime.start_with_gpu(&review, &mut |_| {}).is_err());
        assert_eq!(test.transfers(), 0);
        assert_eq!(test.runtime.open_transfer(), OpenTransfer::None);
        assert!(!test.running());
    };
    refuse(&setup(Fault::Absent), "not installed");
    refuse(&setup(Fault::PreflightFails), "driver in use");

    let other = setup_with(Fault::None, |vms| {
        let mut other = machine("other", GpuRole::PermanentPassthrough);
        other.state = vm::VmPowerState::Running;
        vms.assignments.push(other);
    });
    refuse(&other, "other uses this GPU");

    let busy = setup(Fault::None);
    busy.host.lock().unwrap().gpus[1].processes = vec![GpuProcess {
        pid: 7,
        name: "game".into(),
        device_nodes: Vec::new(),
    }];
    refuse(&busy, "game (7)");

    let shown = setup(Fault::None);
    shown.host.lock().unwrap().gpus[1].outputs[0].enabled = true;
    refuse(&shown, "host desktop is shown");

    let taken = setup(Fault::None);
    bind(&taken.host, GUEST);
    refuse(&taken, "does not have the whole GPU");

    let mixed = setup(Fault::None);
    mixed.host.lock().unwrap().simulated = true;
    refuse(&mixed, "must not be combined");
}

#[test]
fn a_change_after_the_review_is_noticed() {
    let test = setup(Fault::None);
    let review = test.runtime.review_gpu_start(&test.id()).unwrap();
    *test.fault.lock().unwrap() = Fault::PreflightFails;
    let refused = test
        .runtime
        .start_with_gpu(&review, &mut |_| {})
        .unwrap_err();
    assert!(refused.to_string().contains("nothing was changed"));
    assert_eq!(test.transfers(), 0);

    // The script of DynamicGPU is not the one that was reviewed.
    *test.fault.lock().unwrap() = Fault::OtherScript;
    let refused = test
        .runtime
        .start_with_gpu(&review, &mut |_| {})
        .unwrap_err();
    assert!(refused.to_string().contains("changed since the review"));
    assert_eq!(test.transfers(), 0);
}

#[test]
fn a_verified_rollback_leaves_nothing_open() {
    let test = setup(Fault::RollsBack);
    let error = test.start().unwrap_err().to_string();
    assert!(error.contains("with the host again"), "{error}");
    assert_eq!(test.runtime.open_transfer(), OpenTransfer::None);
    assert!(!test.running());
}

#[test]
fn unverified_ends_stay_open_and_start_nothing() {
    for fault in [
        Fault::RollbackLies,
        Fault::Lies,
        Fault::Crashes,
        Fault::Hangs,
        Fault::BlanksDisplay,
    ] {
        let test = setup(fault);
        let error = test.start().unwrap_err().to_string();
        assert!(error.contains("not verified"), "{fault:?}: {error}");
        assert!(!test.running());
        if fault == Fault::Lies {
            // Nothing ever left the host, and that can be verified.
            assert_eq!(test.runtime.open_transfer(), OpenTransfer::None);
            assert_eq!(drivers(&test.host), HOST);
            continue;
        }
        assert!(test.needs_attention(), "{fault:?}");
        // Nothing else may use this GPU now.
        let again = test.runtime.review_gpu_start(&test.id()).unwrap();
        assert!(!again.allowed());
        assert_eq!(test.transfers(), 1);
        // DynamicGPU works again, so the user can return the GPU.
        *test.fault.lock().unwrap() = Fault::None;
        test.host.lock().unwrap().gpus[0].outputs[0].enabled = true;
        test.runtime.return_gpu(&mut |_| {}).unwrap();
        assert_eq!(drivers(&test.host), HOST);
        assert_eq!(test.runtime.open_transfer(), OpenTransfer::None);
    }
}

/// The GPU went to a machine that is off again, as before a return.
fn with_a_stopped_guest() -> Setup {
    let test = setup(Fault::None);
    test.start().unwrap();
    test.runtime.shutdown_vm(&test.id()).unwrap();
    assert!(matches!(
        test.runtime.open_transfer(),
        OpenTransfer::WithGuest(_)
    ));
    test
}

/// As `dynamicgpu` in a terminal does it, which Veyron is not told about.
#[test]
fn a_return_without_veyron_closes_the_record() {
    let test = with_a_stopped_guest();
    bind(&test.host, HOST);
    assert_eq!(test.runtime.open_transfer(), OpenTransfer::None);
    assert!(TransferJournal::new(&test.folder).load().unwrap().is_none());
    // The machine can have the GPU again at once.
    test.start().unwrap();
    assert_eq!(test.transfers(), 2);

    // The same for a record that an earlier Veyron marked after it tried to
    // return a GPU that was already back.
    let test = with_a_stopped_guest();
    let journal = TransferJournal::new(&test.folder);
    let mut record = journal.load().unwrap().unwrap();
    record.stage = TransferStage::Attention;
    record.detail = "the transfer failed: GPU not vfio-pci (nvidia)".into();
    journal.store(&record).unwrap();
    assert!(test.needs_attention());
    bind(&test.host, HOST);
    assert!(test.runtime.review_gpu_start(&test.id()).unwrap().allowed());
    assert!(journal.load().unwrap().is_none());
}

#[test]
fn a_gpu_that_is_already_back_is_not_moved_again() {
    let test = with_a_stopped_guest();
    bind(&test.host, HOST);
    let message = test.runtime.return_gpu(&mut |_| {}).unwrap();
    assert!(message.contains("nothing was moved"), "{message}");
    assert_eq!(test.transfers(), 1, "only the start");
    assert_eq!(test.runtime.open_transfer(), OpenTransfer::None);
}

/// Every doubt keeps the record, and with it all refusals.
#[test]
fn a_return_that_cannot_be_verified_keeps_the_record() {
    let kept = |test: &Setup, why: &str| {
        assert_ne!(test.runtime.open_transfer(), OpenTransfer::None, "{why}");
        assert!(
            TransferJournal::new(&test.folder).load().unwrap().is_some(),
            "{why}"
        );
        assert!(
            test.runtime.require_no_open_transfer(&addresses()).is_err(),
            "{why}"
        );
    };
    for drivers in [
        GUEST,
        ["vfio-pci", HOST[1]],
        [HOST[0], "vfio-pci"],
        // A host driver, but not the one from before.
        ["nouveau", HOST[1]],
    ] {
        let test = with_a_stopped_guest();
        bind(&test.host, drivers);
        kept(&test, &drivers.join(" + "));
    }

    let test = with_a_stopped_guest();
    bind(&test.host, HOST);
    test.host.lock().unwrap().gpus[1].functions[1].driver = None;
    kept(&test, "a function without a driver");
    test.host.lock().unwrap().gpus[1].functions.pop();
    kept(&test, "a missing function");

    for fault in [Fault::Unsettled, Fault::NoOwner, Fault::Absent] {
        let test = with_a_stopped_guest();
        bind(&test.host, HOST);
        *test.fault.lock().unwrap() = fault;
        kept(&test, &format!("{fault:?}"));
    }

    // The machine still runs, whatever the drivers seem to be.
    let test = setup(Fault::None);
    test.start().unwrap();
    bind(&test.host, HOST);
    kept(&test, "a running machine");
    assert!(test.runtime.return_gpu(&mut |_| {}).is_err());
    assert_eq!(test.transfers(), 1);

    // Another connection cannot tell whether the machine is off.
    let test = with_a_stopped_guest();
    let journal = TransferJournal::new(&test.folder);
    let mut record = journal.load().unwrap().unwrap();
    record.connection = "other:///system".into();
    journal.store(&record).unwrap();
    bind(&test.host, HOST);
    kept(&test, "another connection");

    // A record that names vfio-pci as the host driver proves nothing.
    let test = with_a_stopped_guest();
    let mut record = journal_of(&test).load().unwrap().unwrap();
    record.functions[0].driver = "vfio-pci".into();
    journal_of(&test).store(&record).unwrap();
    bind(&test.host, ["vfio-pci", HOST[1]]);
    kept(&test, "vfio-pci in the record");

    // A transfer is running.
    let test = with_a_stopped_guest();
    bind(&test.host, HOST);
    let lock = journal_of(&test).lock().unwrap();
    assert_eq!(test.runtime.open_transfer(), OpenTransfer::Running);
    drop(lock);
}

fn journal_of(test: &Setup) -> TransferJournal {
    TransferJournal::new(&test.folder)
}

#[test]
fn a_failed_start_returns_the_gpu() {
    let test = setup_with(Fault::None, |vms| vms.start_fails = true);
    let error = test.start().unwrap_err().to_string();
    assert!(error.contains("no memory"), "{error}");
    assert!(error.contains("back with the host"), "{error}");
    assert_eq!(drivers(&test.host), HOST);
    assert_eq!(test.runtime.open_transfer(), OpenTransfer::None);

    let test = setup_with(Fault::ReturnFails, |vms| vms.start_fails = true);
    let error = test.start().unwrap_err().to_string();
    assert!(error.contains("could not be returned either"), "{error}");
    assert!(test.needs_attention());
}

#[test]
fn an_open_transfer_blocks_other_changes() {
    let test = setup(Fault::None);
    test.start().unwrap();
    test.runtime.shutdown_vm(&test.id()).unwrap();
    let refused = test
        .runtime
        .require_no_open_transfer(&addresses()[1..])
        .unwrap_err();
    assert!(refused.to_string().contains("not back with the host"));
    assert!(test
        .runtime
        .require_no_open_transfer(&[PciAddress::new(0, 5, 0, 0)])
        .is_ok());
    assert!(test
        .runtime
        .remove_vm(vm::RemoveVmRequest {
            vm_id: test.id(),
            confirmed: true,
            delete_storage_paths: Vec::new(),
        })
        .is_err());
}

#[test]
fn concurrent_requests_are_refused() {
    let test = setup(Fault::None);
    let review = test.runtime.review_gpu_start(&test.id()).unwrap();
    // As another window or another Veyron would do.
    let lock = TransferJournal::new(&test.folder).lock().unwrap();
    assert_eq!(test.runtime.open_transfer(), OpenTransfer::Running);
    let refused = test
        .runtime
        .start_with_gpu(&review, &mut |_| {})
        .unwrap_err();
    assert!(refused.to_string().contains("still running"));
    assert!(test.runtime.require_no_open_transfer(&addresses()).is_err());
    assert_eq!(test.transfers(), 0);
    drop(lock);
    test.runtime.start_with_gpu(&review, &mut |_| {}).unwrap();

    let test = Arc::new(setup(Fault::None));
    let review = test.runtime.review_gpu_start(&test.id()).unwrap();
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let (test, review) = (Arc::clone(&test), review.clone());
            std::thread::spawn(move || test.runtime.start_with_gpu(&review, &mut |_| {}).is_ok())
        })
        .collect();
    let started = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .filter(|ok| *ok)
        .count();
    assert_eq!((started, test.transfers()), (1, 1));
}

#[test]
fn an_interrupted_transfer_is_found_again() {
    let test = setup(Fault::None);
    test.start().unwrap();
    let journal = TransferJournal::new(&test.folder);
    let mut record = journal.load().unwrap().unwrap();
    // Veyron ended during the transfer.
    record.stage = TransferStage::ToGuest;
    journal.store(&record).unwrap();
    assert!(test.needs_attention());
    // A restart alone proves nothing while the drivers are not back.
    record.boot = "earlier".into();
    journal.store(&record).unwrap();
    assert!(test.needs_attention());
    bind(&test.host, HOST);
    assert_eq!(test.runtime.open_transfer(), OpenTransfer::None);
    assert!(journal.load().unwrap().is_none());

    std::fs::write(test.folder.join("record.json"), "{").unwrap();
    assert!(matches!(
        test.runtime.open_transfer(),
        OpenTransfer::Unreadable(_)
    ));
    assert!(test.runtime.require_no_open_transfer(&addresses()).is_err());
    let review = test.runtime.review_gpu_start(&test.id());
    assert!(review.is_err() || !review.unwrap().allowed());
}

#[test]
fn permanent_and_runtime_modes_do_not_mix() {
    // With the GPU on the passthrough driver since the boot, the start is the
    // ordinary one, and DynamicGPU is not asked.
    let test = permanent(Fault::None);
    bind(&test.host, GUEST);
    assert_eq!(
        test.runtime.start_mode(&test.id()).unwrap(),
        StartMode::Normal
    );
    let review = test.runtime.review_gpu_start(&test.id()).unwrap();
    assert!(!review.allowed());
    test.runtime.start_vm(&test.id()).unwrap();
    assert_eq!(test.transfers(), 0);

    // While the host has it, the ordinary start stays refused.
    let test = permanent(Fault::None);
    let refused = test.runtime.start_vm(&test.id()).unwrap_err();
    assert!(refused.to_string().contains("Start with GPU"), "{refused}");
    assert_eq!(test.transfers(), 0);
    assert!(!test.running());

    // Runtime switching can be set up only with a DynamicGPU that transfers.
    let test = setup(Fault::Absent);
    let review = test
        .runtime
        .review_gpu_assignment(&test.id(), &addresses()[0], AssignmentMode::Runtime)
        .unwrap();
    assert!(review.preview.is_none());
    assert!(review
        .checks
        .iter()
        .any(|check| check.blocks && check.title == "DynamicGPU"));
}

/// A machine that Veyron saved for permanent passthrough, with managed='no',
/// before DynamicGPU was used.
fn permanent(fault: Fault) -> Setup {
    setup_with(fault, |vms| {
        vms.assignments = vec![machine("mem-1", GpuRole::PermanentPassthrough)];
    })
}

#[test]
fn an_existing_assignment_makes_a_round_trip_without_a_change() {
    let test = permanent(Fault::None);
    assert_eq!(
        test.runtime.start_mode(&test.id()).unwrap(),
        StartMode::WithGpu
    );
    test.start().unwrap();
    assert!(test.running());
    assert_eq!(drivers(&test.host), GUEST);
    assert!(matches!(
        test.runtime.open_transfer(),
        OpenTransfer::WithGuest(_)
    ));

    test.runtime.shutdown_vm(&test.id()).unwrap();
    // The GPU is still away, so this is no machine for the ordinary start.
    assert_eq!(
        test.runtime.start_mode(&test.id()).unwrap(),
        StartMode::WithGpu
    );
    test.runtime.return_gpu(&mut |_| {}).unwrap();
    assert_eq!(drivers(&test.host), HOST);
    assert_eq!(test.runtime.open_transfer(), OpenTransfer::None);
    assert_eq!(test.transfers(), 2);

    // A switch that only claims success is not believed.
    let test = permanent(Fault::Lies);
    assert!(test.start().is_err());
    assert!(!test.running());
}

#[test]
fn an_existing_assignment_needs_a_dynamicgpu_for_this_gpu() {
    let normal = |test: &Setup| {
        assert_eq!(
            test.runtime.start_mode(&test.id()).unwrap(),
            StartMode::Normal
        );
        assert!(test.runtime.start_vm(&test.id()).is_err());
        assert!(!test.running());
        assert_eq!(test.transfers(), 0);
    };
    let absent = permanent(Fault::Absent);
    normal(&absent);
    assert!(!absent
        .runtime
        .review_gpu_start(&absent.id())
        .unwrap()
        .allowed());

    for status in [
        SelectionStatus::Unsupported,
        SelectionStatus::NotImplemented,
        SelectionStatus::Experimental,
    ] {
        let test = permanent(Fault::None);
        test.selection.lock().unwrap().as_mut().unwrap().status = status;
        normal(&test);
    }

    // Only half of the GPU is in the definition.
    let half = setup_with(Fault::None, |vms| {
        let mut machine = machine("mem-1", GpuRole::PermanentPassthrough);
        machine.devices.truncate(1);
        vms.assignments = vec![machine];
    });
    normal(&half);

    // DynamicGPU knows real hardware, and this host is simulated.
    let simulated = permanent(Fault::None);
    simulated.host.lock().unwrap().simulated = true;
    normal(&simulated);
}

#[test]
fn an_existing_assignment_is_adopted_but_never_doubled() {
    let review = |test: &Setup, mode| {
        test.runtime
            .review_gpu_assignment(&test.id(), &addresses()[0], mode)
            .unwrap()
    };
    let test = permanent(Fault::None);
    let adopted = review(&test, AssignmentMode::Runtime);
    assert!(adopted.adopts(), "{:?}", adopted.checks);
    test.runtime.apply_gpu_review(&adopted).unwrap();
    assert_eq!(test.transfers(), 0);
    assert_eq!(drivers(&test.host), HOST);
    let again = review(&test, AssignmentMode::Permanent);
    assert!(again.is_pointless() && again.preview.is_none());

    // It is set up already.
    let test = setup(Fault::None);
    assert!(review(&test, AssignmentMode::Runtime).is_pointless());

    let refused = |change: fn(&mut VmPciAssignment), words: &str| {
        let test = setup_with(Fault::None, |vms| {
            let mut machine = machine("mem-1", GpuRole::PermanentPassthrough);
            change(&mut machine);
            vms.assignments = vec![machine];
        });
        let review = review(&test, AssignmentMode::Runtime);
        assert!(review.preview.is_none());
        assert!(
            review
                .checks
                .iter()
                .any(|check| check.blocks && check.detail.contains(words)),
            "{words}: {:?}",
            review.checks
        );
    };
    refused(
        |machine| {
            machine
                .devices
                .iter_mut()
                .for_each(|item| item.managed = true)
        },
        "managed='yes'",
    );
    refused(|machine| machine.devices.truncate(1), "a part of this GPU");
    refused(
        |machine| {
            let mut extra = machine.devices[0].clone();
            extra.address = PciAddress::new(0, 0x55, 0, 0);
            machine.devices.push(extra);
        },
        "other host PCI devices",
    );
}

#[test]
fn what_dynamicgpu_releases_does_not_block_and_the_rest_does() {
    let process = |pid, name: &str| GpuProcess {
        pid,
        name: name.into(),
        device_nodes: Vec::new(),
    };
    let test = permanent(Fault::None);
    test.host.lock().unwrap().gpus[1].processes = vec![process(1654, "wireplumber")];
    let review = test.runtime.review_gpu_start(&test.id()).unwrap();
    assert!(review.allowed(), "{:?}", review.checks);
    let check = review
        .checks
        .iter()
        .find(|check| check.title == "Host programs")
        .unwrap();
    assert!(check.detail.contains("wireplumber (1654)"), "{check:?}");
    assert!(check.detail.contains("let go"), "{check:?}");

    test.host.lock().unwrap().gpus[1]
        .processes
        .push(process(7, "game"));
    let review = test.runtime.review_gpu_start(&test.id()).unwrap();
    assert!(!review.allowed());
    let check = review
        .checks
        .iter()
        .find(|check| check.title == "Host programs")
        .unwrap();
    assert!(check.blocks && check.detail.contains("game (7)"));
    assert!(!check.detail.contains("wireplumber"), "{check:?}");
}

/// The GPU never leaves the host for a machine that cannot open its files.
#[test]
fn files_are_prepared_before_the_gpu_moves() {
    let with = |change: fn(&mut MemoryFiles)| {
        let files = Arc::new(Mutex::new(MemoryFiles::default()));
        change(&mut files.lock().unwrap());
        let copy = Arc::clone(&files);
        (setup_with(Fault::None, |vms| vms.files = copy), files)
    };
    let grant = |files: &mut MemoryFiles| {
        files.review.account = "libvirt-qemu".into();
        files.review.grants = vec!["enter /home/someone".into()];
    };
    let check = |test: &Setup| {
        let review = test.runtime.review_gpu_start(&test.id()).unwrap();
        let check = review
            .checks
            .iter()
            .find(|check| check.title == "Files of the machine")
            .unwrap()
            .clone();
        (review, check)
    };
    let unmoved = |test: &Setup| {
        assert_eq!(test.transfers(), 0);
        assert_eq!(drivers(&test.host), HOST);
        assert_eq!(test.runtime.open_transfer(), OpenTransfer::None);
        assert!(!test.running());
    };

    // The review says what will be allowed, and to whom.
    let (test, files) = with(grant);
    let (review, shown) = check(&test);
    assert!(review.allowed());
    assert!(shown.detail.contains("libvirt-qemu"), "{shown:?}");
    assert!(shown.detail.contains("enter /home/someone"), "{shown:?}");
    assert_eq!(files.lock().unwrap().prepared, 0);
    test.runtime.start_with_gpu(&review, &mut |_| {}).unwrap();
    assert!(test.running());
    assert_eq!(files.lock().unwrap().prepared, 1);

    // The password dialog was cancelled.
    let (test, files) = with(grant);
    files.lock().unwrap().declined = Some("the authorization was cancelled".into());
    let error = test.start().unwrap_err().to_string();
    assert!(error.contains("authorization was cancelled"), "{error}");
    assert!(error.contains("GPU was not moved"), "{error}");
    unmoved(&test);

    // It cannot be granted at all.
    let (test, _files) = with(|files| {
        files.review.problems = vec!["/home/other/a.iso belongs to another user".into()];
    });
    let (review, shown) = check(&test);
    assert!(shown.blocks && !review.allowed());
    assert!(test.runtime.start_with_gpu(&review, &mut |_| {}).is_err());
    unmoved(&test);

    // The file disappeared after the review.
    let (test, files) = with(|_| {});
    let (review, _) = check(&test);
    files.lock().unwrap().review.problems = vec!["a.iso does not exist".into()];
    let error = test.runtime.start_with_gpu(&review, &mut |_| {});
    assert!(error.unwrap_err().to_string().contains("does not exist"));
    unmoved(&test);
}

#[test]
fn a_definition_that_veyron_did_not_write_can_switch() {
    let foreign = |id: &str| {
        let mut machine = machine(id, GpuRole::PermanentPassthrough);
        machine.saved_by_veyron = false;
        machine
            .devices
            .iter_mut()
            .for_each(|item| item.managed = true);
        machine
    };
    // Several powered off machines may have the same GPU.
    let test = setup_with(Fault::None, |vms| {
        vms.assignments = vec![foreign("mem-1"), foreign("other")];
    });
    // The ordinary start refuses it and moves nothing.
    assert_eq!(
        test.runtime.start_mode(&test.id()).unwrap(),
        StartMode::WithGpu
    );
    let refused = test.runtime.start_vm(&test.id()).unwrap_err();
    assert!(refused.to_string().contains("Start with GPU"), "{refused}");
    assert_eq!(test.transfers(), 0);

    test.start().unwrap();
    assert!(test.running());
    assert_eq!(drivers(&test.host), GUEST);
    assert_eq!(test.transfers(), 1);
}

/// libvirt would hand an Intel GPU to Intel's own VFIO driver, and give it back
/// to Linux by itself, so only an unmanaged definition may receive one.
#[test]
fn an_intel_gpu_needs_an_unmanaged_definition() {
    let intel = |managed: bool| {
        let mut machine = machine("mem-1", GpuRole::PermanentPassthrough);
        machine.saved_by_veyron = false;
        machine
            .devices
            .iter_mut()
            .for_each(|item| item.managed = managed);
        let test = setup_with(Fault::None, |vms| vms.assignments = vec![machine]);
        test.host.lock().unwrap().gpus[1].vendor_id = 0x8086;
        test
    };
    let test = intel(true);
    let review = test.runtime.review_gpu_start(&test.id()).unwrap();
    assert!(!review.allowed());
    let check = review
        .checks
        .iter()
        .find(|check| check.title == "Definition")
        .unwrap();
    assert!(
        check.blocks && check.detail.contains("managed='no'"),
        "{check:?}"
    );
    assert_eq!(test.transfers(), 0);

    let test = intel(false);
    test.start().unwrap();
    assert_eq!(drivers(&test.host), GUEST);
}

#[test]
fn each_machine_is_offered_the_start_that_fits() {
    let mode = |machines: Vec<VmPciAssignment>| {
        let test = setup_with(Fault::None, |vms| vms.assignments = machines);
        test.runtime.start_mode(&test.id()).unwrap()
    };
    assert_eq!(
        mode(vec![machine("mem-1", GpuRole::DynamicHandoff)]),
        StartMode::WithGpu
    );
    assert_eq!(
        mode(vec![machine("mem-1", GpuRole::PermanentPassthrough)]),
        StartMode::WithGpu
    );
    // Another kind of device is not a GPU that DynamicGPU could move.
    let mut card = machine("mem-1", GpuRole::PermanentPassthrough);
    card.saved_by_veyron = false;
    card.devices.truncate(1);
    card.devices[0].address = PciAddress::new(0, 0x55, 0, 0);
    assert_eq!(mode(vec![card]), StartMode::Normal);

    // A machine without a host GPU starts normally, also without DynamicGPU.
    let plain = setup_with(Fault::Absent, |vms| {
        vms.assignments = vec![machine("other", GpuRole::DynamicHandoff)];
    });
    let id = plain.id();
    assert_eq!(plain.runtime.start_mode(&id).unwrap(), StartMode::Normal);
    plain.runtime.start_vm(&id).unwrap();
    assert!(plain.running());
    assert_eq!(plain.transfers(), 0);
}

#[test]
fn a_cancelled_return_can_be_repeated() {
    let test = setup_with(Fault::ReturnCancelled, |vms| vms.start_fails = true);
    let error = test.start().unwrap_err().to_string();
    assert!(error.contains("ready for another attempt"), "{error}");
    assert!(matches!(
        test.runtime.open_transfer(),
        OpenTransfer::WithGuest(_)
    ));
    assert_eq!(drivers(&test.host), GUEST);
    *test.fault.lock().unwrap() = Fault::None;
    test.runtime.return_gpu(&mut |_| {}).unwrap();
    assert_eq!(drivers(&test.host), HOST);
}

// ------------------------------------------------- programs on the primary GPU

impl Setup {
    /// The moving GPU is an NVIDIA GPU on its driver, with its device files.
    fn nvidia(self) -> Self {
        {
            let mut host = self.host.lock().unwrap();
            let gpu = &mut host.gpus[1];
            gpu.vendor_id = 0x10de;
            gpu.device_nodes = ["/dev/dri/renderD129", "/dev/nvidia0", "/dev/nvidiactl"]
                .iter()
                .map(|path| DeviceNode {
                    path: path.to_string(),
                    present: true,
                })
                .collect();
        }
        self
    }

    fn launch(&self, command: &[&str]) -> Result<OffloadStarted> {
        let ended = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&ended);
        let result = self.runtime.start_offloaded(
            &addresses()[0],
            command.iter().map(ToString::to_string).collect(),
            Box::new(move |end| *seen.lock().unwrap() = Some(end)),
        );
        if result.is_ok() {
            assert_eq!(*ended.lock().unwrap(), Some(OffloadEnd::Exited(0)));
        }
        result
    }

    fn launched(&self) -> usize {
        self.launches.lock().unwrap().len()
    }

    fn set_started(&self, programs: &[(u32, &str)]) {
        self.host.lock().unwrap().gpus[1].started = programs
            .iter()
            .map(|(pid, name)| StartedProgram {
                pid: *pid,
                name: name.to_string(),
            })
            .collect();
    }

    #[track_caller]
    fn offload_refused(&self, title: &str, words: &str) {
        let review = self.runtime.review_offload(&addresses()[0]).unwrap();
        assert!(!review.allowed());
        let blocker = review.blocker().unwrap();
        assert!(blocker.starts_with(title), "{blocker}");
        assert!(blocker.contains(words), "{blocker}");
        let before = self.launched();
        let error = self.launch(&["vkcube"]).unwrap_err();
        assert!(matches!(error, Error::OffloadRefused(_)), "{error}");
        assert!(error.to_string().contains(words), "{error}");
        assert_eq!(self.launched(), before, "nothing may start");
    }
}

#[test]
fn programs_start_only_while_linux_has_the_gpu() {
    let test = setup(Fault::None).nvidia();
    let review = test.runtime.review_offload(&addresses()[0]).unwrap();
    assert!(review.allowed(), "{:?}", review.checks);
    let started = test.launch(&["vkcube", "--present-mode", "0"]).unwrap();
    assert_eq!(started.pid, 4242);
    assert_eq!(
        test.launches.lock().unwrap()[0],
        ["vkcube", "--present-mode", "0"]
    );

    // The machine has the GPU now.
    test.start().unwrap();
    test.offload_refused("Owner", "transferred to memory");
    // Also without Veyron's record, for example with permanent passthrough.
    std::fs::remove_file(test.folder.join("record.json")).unwrap();
    test.offload_refused("Owner", "Linux does not have the whole GPU");

    bind(&test.host, HOST);
    assert!(test.launch(&["vkcube"]).is_ok());
    assert_eq!(test.launched(), 2);
}

#[test]
fn started_programs_and_their_children_block_the_transfer() {
    let test = setup(Fault::None).nvidia();
    test.set_started(&[(4000, "GravityMark.x64"), (4001, "helper")]);
    let blocked = |words: &str| {
        let review = test.runtime.review_gpu_start(&test.id()).unwrap();
        assert!(!review.allowed());
        let check = review
            .checks
            .iter()
            .find(|check| check.title == "Programs on the GPU")
            .unwrap();
        assert!(check.blocks);
        assert!(check.detail.contains(words), "{}", check.detail);
        // Refused before DynamicGPU was asked.
        assert!(!review
            .checks
            .iter()
            .any(|check| check.title.starts_with("DynamicGPU:")));
    };
    blocked("GravityMark.x64 (PID 4000), helper (PID 4001)");
    // The program crashes, and the helper it started keeps running.
    test.set_started(&[(4001, "helper")]);
    blocked("still running: helper (PID 4001)");
    assert_eq!(test.transfers(), 0);
    // Everything has exited: the transfer is allowed again.
    test.set_started(&[]);
    test.start().unwrap();
    assert!(test.running());
}

#[test]
fn a_program_that_starts_after_the_review_still_stops_the_transfer() {
    let test = setup(Fault::None).nvidia();
    let review = test.runtime.review_gpu_start(&test.id()).unwrap();
    assert!(review.allowed());
    // Started between the review and the confirmation.
    test.set_started(&[(4100, "vkcube")]);
    let error = test
        .runtime
        .start_with_gpu(&review, &mut |_| {})
        .unwrap_err();
    assert!(error.to_string().contains("vkcube (PID 4100)"), "{error}");
    assert_eq!(test.transfers(), 0);
    assert!(matches!(test.runtime.open_transfer(), OpenTransfer::None));
}

#[test]
fn launches_and_transfers_exclude_each_other() {
    let test = Arc::new(setup(Fault::None).nvidia());
    // A transfer holds Veyron's lock: no program starts meanwhile.
    let journal = TransferJournal::new(&test.folder);
    let transferring = journal.lock().unwrap();
    let error = test.launch(&["vkcube"]).unwrap_err();
    assert!(error.to_string().contains("transfer is running"), "{error}");
    assert_eq!(test.launched(), 0);
    drop(transferring);

    // A start holds the lock until its program runs: no transfer meanwhile.
    let review = test.runtime.review_gpu_start(&test.id()).unwrap();
    assert!(review.allowed());
    let (open, gate) = std::sync::mpsc::channel();
    *test.gate.lock().unwrap() = Some(gate);
    let launching = std::thread::spawn({
        let test = Arc::clone(&test);
        move || test.launch(&["vkcube"]).map(|started| started.pid)
    });
    while test.gate.lock().unwrap().is_some() {
        std::thread::yield_now();
    }
    let error = test
        .runtime
        .start_with_gpu(&review, &mut |_| {})
        .unwrap_err();
    assert!(error.to_string().contains("still running"), "{error}");
    assert_eq!(test.transfers(), 0);
    open.send(()).unwrap();
    assert_eq!(launching.join().unwrap().unwrap(), 4242);
    // Once the program has exited, the transfer goes ahead.
    test.start().unwrap();
    assert_eq!(test.transfers(), 1);
}

#[test]
fn amd_and_intel_gpus_are_prepared_but_refused() {
    for (vendor, name) in [(0x1002, "AMD"), (0x8086, "Intel")] {
        let test = setup(Fault::None).nvidia();
        test.host.lock().unwrap().gpus[1].vendor_id = vendor;
        test.offload_refused(
            "GPU vendor",
            &format!("does not start programs on {name} primary GPUs yet"),
        );
        let review = test.runtime.review_offload(&addresses()[0]).unwrap();
        let vendor = review
            .checks
            .iter()
            .find(|check| check.title == "GPU vendor")
            .unwrap();
        assert_eq!(
            vendor.support,
            crate::gpu::passthrough::Support::Unsupported
        );
    }
    let test = setup(Fault::None).nvidia();
    test.host.lock().unwrap().gpus[1].vendor_id = 0x1234;
    test.offload_refused("GPU vendor", "only on NVIDIA");
}

#[test]
fn the_nvidia_driver_and_its_device_files_are_required() {
    let test = setup(Fault::None).nvidia();
    test.host.lock().unwrap().gpus[1].current_driver = Some("nouveau".into());
    test.offload_refused(
        "Owner",
        "uses nouveau, but programs can only start on it with nvidia",
    );

    let test = setup(Fault::None).nvidia();
    for node in &mut test.host.lock().unwrap().gpus[1].device_nodes {
        node.present = node.path != "/dev/nvidiactl";
    }
    test.offload_refused("Device files", "Missing: /dev/nvidiactl");

    let test = setup(Fault::None).nvidia();
    test.host.lock().unwrap().gpus[1].device_nodes.clear();
    test.offload_refused("Device files", "a render device");
}

#[test]
fn dynamicgpu_decides_where_programs_may_start() {
    let test = setup(Fault::None).nvidia();
    *test.offload.lock().unwrap() = OffloadAvailability::Unavailable {
        reason: "dynamicgpu has no run command".into(),
    };
    test.offload_refused("DynamicGPU", "no run command");

    let test = setup(Fault::None).nvidia();
    *test.selection.lock().unwrap() = Some(selection(false));
    test.offload_refused("GPU roles", "not confirmed");

    let test = setup(Fault::None).nvidia();
    *test.selection.lock().unwrap() = None;
    test.offload_refused("GPU roles", "could not be read");

    // The desktop's own GPU needs no help.
    let test = setup(Fault::None).nvidia();
    let review = test
        .runtime
        .review_offload(&PciAddress::new(0, 0, 2, 0))
        .unwrap();
    assert!(review
        .blocker()
        .unwrap()
        .contains("keeps the Linux desktop"));

    // Simulated hardware and a real DynamicGPU never meet.
    let test = setup(Fault::None).nvidia();
    test.host.lock().unwrap().simulated = true;
    test.offload_refused("DynamicGPU", "must not be combined");
}

#[test]
fn an_empty_command_starts_nothing() {
    let test = setup(Fault::None).nvidia();
    for command in [&[][..], &[""][..]] {
        let error = test.launch(command).unwrap_err();
        assert!(error.to_string().contains("no program"), "{error}");
    }
    assert_eq!(test.launched(), 0);
}

/// An import with these devices, on a host with this fault. Returns what the
/// review said, the note of the import, and the assignments that were saved.
fn import(
    fault: Fault,
    change: impl FnOnce(&mut Vec<gpu::restore::PassthroughRecord>),
    prepare: impl FnOnce(&Host),
) -> (String, String, Vec<gpu::passthrough::GpuChange>) {
    use crate::portability::{ImportInspectRequest, ImportRequest, NoopControl};
    let mut records: Vec<_> = addresses()
        .iter()
        .map(|address| gpu::restore::PassthroughRecord {
            address: address.to_string(),
            managed: true,
            ..Default::default()
        })
        .collect();
    gpu::restore::describe(&mut records, &host());
    // On the original computer the card was in another slot.
    for record in &mut records {
        record.address = record.address.replace("e2", "01");
        record.gpu = record.gpu.replace("e2", "01");
    }
    change(&mut records);
    let saved = Arc::new(Mutex::new(Vec::new()));
    let test = setup_with(fault, |vms| {
        vms.imported = records;
        vms.gpu_changes = Arc::clone(&saved);
        vms.assignments[0].devices.clear();
        vms.assignments[0].role = GpuRole::Emulated;
    });
    prepare(&test.host);
    let inspect = ImportInspectRequest {
        source_path: std::env::temp_dir().display().to_string(),
        name: String::new(),
        pool: "default".into(),
        destination_dir: String::new(),
        dest_format: vm::DiskFormat::Qcow2,
        copy_disks: true,
        generate_new_identity: false,
    };
    let review = test.runtime.inspect_import(inspect.clone()).unwrap();
    assert!(saved.lock().unwrap().is_empty(), "a review changes nothing");
    let request = ImportRequest {
        inspect,
        confirmed: true,
    };
    let outcome = test.runtime.import_vm(request, &NoopControl).unwrap();
    assert_eq!(test.transfers(), 0, "an import never moves a GPU");
    let saved = saved.lock().unwrap().clone();
    (review.gpu_plan, outcome.notes.join(" "), saved)
}

#[test]
fn an_import_assigns_the_same_gpu_again() {
    let (plan, note, saved) = import(Fault::None, |_| {}, |_| {});
    assert!(plan.contains("same GPU"), "{plan}");
    assert!(note.contains("assigned again"), "{note}");
    // At the address of this computer, not at the original one.
    assert_eq!(
        saved,
        [gpu::passthrough::GpuChange::Assign {
            vm_id: VmId::new("imported"),
            devices: addresses(),
            mode: AssignmentMode::Runtime,
        }]
    );
    // A GPU that is reserved for machines stays a permanent assignment.
    let (_, note, saved) = import(Fault::Absent, |_| {}, |host| bind(host, GUEST));
    assert!(note.contains("permanently"), "{note}");
    assert!(matches!(
        saved.as_slice(),
        [gpu::passthrough::GpuChange::Assign {
            mode: AssignmentMode::Permanent,
            ..
        }]
    ));
}

#[test]
fn an_import_never_assigns_a_gpu_that_may_not_fit() {
    let refuse = |expected: &str, result: (String, String, Vec<gpu::passthrough::GpuChange>)| {
        let (plan, note, saved) = result;
        assert!(plan.contains(expected), "{expected}: {plan}");
        assert_eq!(plan, note);
        assert!(saved.is_empty());
    };
    // Another model.
    refuse(
        "no such GPU",
        import(
            Fault::None,
            |records| records[0].device_id = Some(9),
            |_| {},
        ),
    );
    // Only a part of the card, and only the processor's own GPU is like it.
    refuse(
        "no such GPU",
        import(
            Fault::None,
            |records| records.truncate(1),
            |host| host.lock().unwrap().gpus[0].integrated = true,
        ),
    );
    // A package that does not say what the devices were.
    refuse(
        "does not say",
        import(Fault::None, |records| records[1].vendor_id = None, |_| {}),
    );
    // Not a GPU, or more than one.
    refuse(
        "single GPU",
        import(
            Fault::None,
            |records| records[1].gpu = "other".into(),
            |_| {},
        ),
    );
    // Two equal cards.
    refuse(
        "does not choose",
        import(
            Fault::None,
            |_| {},
            |host| {
                let mut host = host.lock().unwrap();
                let mut twin = host.gpus[1].clone();
                twin.pci_address = PciAddress::new(0, 0xe5, 0, 0);
                twin.functions[0].address = twin.pci_address.clone();
                twin.functions[1].address = PciAddress::new(0, 0xe5, 0, 1);
                host.gpus.push(twin);
            },
        ),
    );
    // The same card, but nothing can take it from Linux.
    refuse("cannot move it now", import(Fault::Absent, |_| {}, |_| {}));
}

#[test]
fn an_export_records_what_the_assigned_devices_are() {
    use crate::portability::{ExportKind, ExportRequest, NoopControl};
    let exported = Arc::new(Mutex::new(Vec::new()));
    let test = setup_with(Fault::None, |vms| vms.exported = Arc::clone(&exported));
    let request = ExportRequest {
        vm_id: test.id(),
        destination: "/tmp/anywhere".into(),
        kind: ExportKind::Definition,
        disks: Vec::new(),
        convert_format: None,
        passthrough: Vec::new(),
        confirmed: true,
    };
    let _ = test.runtime.export_vm(request, &NoopControl);
    let exported = exported.lock().unwrap();
    let records = &exported[0].passthrough;
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|record| record.runtime
        && record.vendor_id == Some(1)
        && record.device_id == Some(2)
        && record.gpu == addresses()[0].to_string()));
    assert_eq!(
        (records[0].kind.as_str(), records[1].kind.as_str()),
        ("display", "audio")
    );
}
