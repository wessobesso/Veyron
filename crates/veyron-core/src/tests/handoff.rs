//! Runtime switching with a simulated host. Nothing here touches hardware.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::gpu::device::{
    DisplayOutput, FunctionKind, GpuDevice, GpuInventory, GpuProcess, IommuState, PciFunction,
    VfioState,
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

struct Transfers {
    host: Host,
    fault: Arc<Mutex<Fault>>,
    log: Arc<Mutex<Vec<TransferDirection>>>,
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
        }),
    )
    .with_transfer_journal(TransferJournal::new(&folder));
    Setup {
        runtime,
        host,
        fault,
        log,
        folder,
    }
}

fn setup(fault: Fault) -> Setup {
    setup_with(fault, |_| {})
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
