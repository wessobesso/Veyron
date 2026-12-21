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
        Err(Error::Unimplemented("ownership"))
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
        assert!(test.needs_attention(), "{fault:?}");
        assert!(!test.running());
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
    // A permanent machine is never transferred.
    let test = setup_with(Fault::None, |vms| {
        vms.assignments = vec![machine("mem-1", GpuRole::PermanentPassthrough)];
    });
    assert!(test.runtime.review_gpu_start(&test.id()).is_err());
    // Its normal start needs the GPU on the passthrough driver and does not
    // ask DynamicGPU.
    assert!(test.runtime.start_vm(&test.id()).is_err());
    bind(&test.host, GUEST);
    test.runtime.start_vm(&test.id()).unwrap();
    assert_eq!(test.transfers(), 0);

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
        StartMode::Normal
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
