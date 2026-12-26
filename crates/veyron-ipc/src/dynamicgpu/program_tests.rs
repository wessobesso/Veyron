//! The `dynamicgpu` program, with a simulated copy of it.
//!
//! The simulated program answers with the fields of DynamicGPU's real answers,
//! including the `dynamicgpu.switch.v1` response of its interface for
//! programs, and its vendors can be chosen. These tests show that Veyron reads
//! those answers and acts on them for every mix of vendors. They cannot show
//! that DynamicGPU itself chooses correctly, or that any real GPU moves.

use super::program::{Report as ProgramReport, Status, LAUNCHER as PROGRAM_LAUNCHER};
use super::*;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::sync::atomic::{AtomicU32, Ordering};
use veyron_core::gpu::device::Vendor;
use veyron_core::gpu::journal::TransferJournal;
use veyron_core::integration::{ObservedGpuOwner, SelectionStatus};
use TransferDirection::{ToGuest, ToHost};

/// A folder with a simulated DynamicGPU program in `target/release`.
struct Fake {
    folder: PathBuf,
    client: DynamicGpuProgram,
}

impl Fake {
    fn new(scenario: &str) -> Self {
        Self::with(scenario, &[])
    }

    fn with(scenario: &str, vendors: &[(&str, &str)]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let folder = std::env::temp_dir().join(format!(
            "veyron-ipc-program-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let release = folder.join("target/release");
        fs::create_dir_all(&release).unwrap();
        fs::write(folder.join(SIMULATED), "simulated\n").unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("simulation/bin")
            .join(PROGRAM);
        fs::copy(source, release.join(PROGRAM)).unwrap();
        fs::set_permissions(release.join(PROGRAM), fs::Permissions::from_mode(0o755)).unwrap();
        wait_until_runnable(&release.join(PROGRAM));
        let mut environment = vec![
            ("SIMULATION".to_string(), scenario.to_string()),
            // Never follow the environment of the tests.
            ("SIMULATION_FILE".into(), String::new()),
            ("VEYRON_GPU_TEST_ROOT".into(), String::new()),
            (
                "SIMULATION_STATE".into(),
                folder.join("state").display().to_string(),
            ),
            // So that it can tell whether it inherited Veyron's lock.
            (
                "SIMULATION_LOCK".into(),
                folder.join("journal/lock").display().to_string(),
            ),
        ];
        environment.extend(
            vendors
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string())),
        );
        Self {
            client: DynamicGpuProgram {
                location: Mutex::new(Some(folder.clone())),
                environment,
                ..DynamicGpuProgram::new()
            },
            folder,
        }
    }

    /// What the simulated program wrote about its last run.
    fn written(&self, name: &str) -> String {
        fs::read_to_string(self.folder.join("state").join(name))
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    fn journal(&self) -> TransferJournal {
        TransferJournal::new(self.folder.join("journal"))
    }

    fn preflight(&self, direction: TransferDirection) -> TransferPreflight {
        self.client.preflight(&request(direction)).unwrap()
    }

    fn run(&self, direction: TransferDirection) -> (TransferEnd, Vec<String>) {
        assert!(self.client.probe().is_usable());
        let preflight = self.preflight(direction);
        let token = preflight
            .token
            .unwrap_or_else(|| panic!("refused: {:?}", preflight.checks));
        let lock = self.journal().lock().unwrap();
        let mut steps = Vec::new();
        let end = self
            .client
            .transfer(&request(direction), &token, &lock, &mut |step| {
                steps.push(step)
            });
        (end, steps)
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// Another test may fork while this file is still open for writing. The child
/// keeps a copy of that handle until it runs its own program, and until then
/// Linux refuses to run this file ("text file busy").
pub(super) fn wait_until_runnable(program: &Path) {
    const TEXT_FILE_BUSY: i32 = 26;
    for _ in 0..200 {
        match Command::new(program).arg("--version").output() {
            Err(error) if error.raw_os_error() == Some(TEXT_FILE_BUSY) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => return,
        }
    }
    panic!("{} stays busy", program.display());
}

fn request(direction: TransferDirection) -> TransferRequest {
    TransferRequest {
        operation: "test".into(),
        direction,
        devices: vec![
            PciAddress::new(0, 0xe2, 0, 0),
            PciAddress::new(0, 0xe2, 0, 1),
        ],
    }
}

fn failed(preflight: &TransferPreflight) -> Vec<&PreflightCheck> {
    preflight
        .checks
        .iter()
        .filter(|check| check.result == PreflightResult::Failed)
        .collect()
}

#[test]
fn what_dynamicgpu_detected_and_selected_is_known() {
    let fake = Fake::new("");
    let DynamicGpuAvailability::Connected(info) = fake.client.probe() else {
        panic!("not usable");
    };
    assert!(info.simulated);
    assert_eq!(info.engines, [TransferEngine::Program]);
    assert_eq!(info.devices, request(ToGuest).devices);
    assert_eq!(info.version, "0.1.0-simulated");
    let selection = fake.client.selection().unwrap();
    assert_eq!(selection.cpu, Vendor::Intel);
    assert_eq!(selection.host.as_ref().unwrap().vendor, Vendor::Intel);
    let primary = selection.primary.clone().unwrap();
    assert_eq!(primary.vendor, Vendor::Nvidia);
    assert_eq!(primary.name, "Simulated NVIDIA GPU");
    assert_eq!(selection.combination(), "Intel + Intel + NVIDIA");
    assert_eq!(selection.status, SelectionStatus::Verified);
    assert!(selection.roles_confirmed && selection.can_switch);
}

/// Each part is chosen by its own vendor. An NVIDIA GPU makes a round trip
/// beside every other host GPU; AMD and Intel GPUs are never moved.
#[test]
fn every_mix_of_vendors_is_handled() {
    for cpu in ["intel", "amd"] {
        for host in ["intel", "amd", "nvidia"] {
            for primary in ["nvidia", "amd", "intel"] {
                let fake = Fake::with(
                    "",
                    &[
                        ("SIMULATION_CPU", cpu),
                        ("SIMULATION_HOST", host),
                        ("SIMULATION_PRIMARY", primary),
                    ],
                );
                let mix = format!("{cpu} + {host} + {primary}");
                assert!(fake.client.probe().is_usable(), "{mix}");
                let selection = fake.client.selection().unwrap();
                let label = |name: &str| match name {
                    "intel" => "Intel",
                    "amd" => "AMD",
                    _ => "NVIDIA",
                };
                assert_eq!(
                    selection.combination(),
                    format!("{} + {} + {}", label(cpu), label(host), label(primary)),
                );
                if (host, primary) == ("nvidia", "nvidia") {
                    let preflight = fake.preflight(ToGuest);
                    assert_eq!(preflight.token, None, "{mix}");
                    assert!(
                        failed(&preflight)
                            .iter()
                            .any(|check| check.detail.contains("Two NVIDIA GPUs")),
                        "{mix}: {:?}",
                        preflight.checks
                    );
                    continue;
                }
                if primary != "nvidia" {
                    assert_eq!(selection.status, SelectionStatus::Experimental, "{mix}");
                    let preflight = fake.preflight(ToGuest);
                    assert_eq!(preflight.token, None, "{mix}");
                    assert!(
                        failed(&preflight)
                            .iter()
                            .any(|check| check.title == "Verification"
                                && check.detail.contains("not supported")),
                        "{mix}: {:?}",
                        preflight.checks
                    );
                    assert_eq!(fake.written("arguments"), "", "{mix}");
                    continue;
                }
                for direction in [ToGuest, ToHost] {
                    let (end, steps) = fake.run(direction);
                    assert!(
                        matches!(end, TransferEnd::Completed { .. }),
                        "{mix}: {end:?}"
                    );
                    assert!(steps
                        .iter()
                        .any(|step| step == "DynamicGPU is switching the GPU"));
                    let command = match direction {
                        ToGuest => "switch-to-vm",
                        ToHost => "switch-to-host",
                    };
                    assert_eq!(
                        fake.written("arguments"),
                        format!("{command} --json --authorize {command}:0000:e2:00.0"),
                        "{mix}"
                    );
                }
            }
        }
    }
}

/// The released DynamicGPU supports NVIDIA GPUs on computers that nobody has
/// verified. Veyron says so, and never asks for a trial.
#[test]
fn an_unverified_computer_is_a_warning_and_not_a_trial() {
    let fake = Fake::new("unverified");
    fake.client.probe();
    let preflight = fake.preflight(ToGuest);
    let verification = preflight
        .checks
        .iter()
        .find(|check| check.title == "Verification")
        .unwrap();
    assert_eq!(verification.result, PreflightResult::Warning);
    assert!(
        verification.detail.contains("save your work"),
        "{}",
        verification.detail
    );
    for (direction, command) in [(ToGuest, "switch-to-vm"), (ToHost, "switch-to-host")] {
        let (end, _) = fake.run(direction);
        assert!(matches!(end, TransferEnd::Completed { .. }), "{end:?}");
        assert_eq!(
            fake.written("arguments"),
            format!("{command} --json --authorize {command}:0000:e2:00.0")
        );
    }
}

#[test]
fn a_build_from_before_the_release_only_answers_questions() {
    let fake = Fake::new("earlier-build");
    let found = fake.client.probe();
    assert_eq!(found.label(), "cannot be used");
    assert!(
        found.describe().contains("DynamicGPU 0.1.0 or newer"),
        "{}",
        found.describe()
    );
    let selection = fake.client.selection().unwrap();
    assert!(!selection.can_switch);
    assert_eq!(selection.status, SelectionStatus::NotImplemented);
    assert!(fake.client.preflight(&request(ToGuest)).is_err());
    // It still says who has the GPU.
    let owner = fake.client.ownership(&request(ToGuest).devices).unwrap();
    assert_eq!(owner.owner, ObservedGpuOwner::Host);
}

#[test]
fn anything_that_blocks_the_switch_is_shown_first() {
    let fake = Fake::new("unconfirmed");
    fake.client.probe();
    let preflight = fake.preflight(ToGuest);
    assert_eq!(preflight.token, None);
    let roles = failed(&preflight)
        .into_iter()
        .find(|check| check.title == "GPU roles")
        .unwrap();
    // Veyron sends the user to DynamicGPU's own first launch, and never to the
    // former `roles confirm` step.
    assert!(
        roles.detail.contains("application menu") && roles.detail.contains("run dynamicgpu"),
        "{}",
        roles.detail
    );
    assert!(!roles.detail.contains("roles confirm"), "{}", roles.detail);

    // Another GPU than DynamicGPU's primary GPU.
    let fake = Fake::new("");
    fake.client.probe();
    let mut other = request(ToGuest);
    other.devices = vec![PciAddress::new(0, 3, 0, 0)];
    let preflight = fake.client.preflight(&other).unwrap();
    assert_eq!(preflight.token, None);
    assert_eq!(failed(&preflight)[0].title, "Devices");

    // Nothing to return.
    assert_eq!(fake.preflight(ToHost).token, None);
}

/// Runs a switch in a scenario and returns how it ended, with the GPU first on
/// Linux, or for a return first on the virtual machine side. The scenario
/// starts after the review, as if something changed meanwhile.
fn ending(scenario: &str, direction: TransferDirection) -> (Fake, TransferEnd) {
    let mut fake = Fake::new("");
    let file = fake.folder.join("scenario");
    fs::write(&file, "").unwrap();
    for (key, value) in &mut fake.client.environment {
        if key == "SIMULATION_FILE" {
            *value = file.display().to_string();
        }
    }
    if direction == ToHost {
        assert!(matches!(fake.run(ToGuest).0, TransferEnd::Completed { .. }));
    }
    assert!(fake.client.probe().is_usable());
    let token = fake.preflight(direction).token.expect("allowed");
    fs::write(&file, scenario).unwrap();
    let lock = fake.journal().lock().unwrap();
    let end = fake
        .client
        .transfer(&request(direction), &token, &lock, &mut |_| {});
    drop(lock);
    (fake, end)
}

#[track_caller]
fn detail(end: &TransferEnd) -> &str {
    match end {
        TransferEnd::Completed { detail }
        | TransferEnd::RolledBack { detail }
        | TransferEnd::Unknown { detail }
        | TransferEnd::NotStarted { detail }
        | TransferEnd::StillRunning { detail } => detail,
    }
}

#[test]
fn every_end_of_a_switch_is_understood() {
    type Expect = fn(&TransferEnd) -> bool;
    let not_started: Expect = |end| matches!(end, TransferEnd::NotStarted { .. });
    let unknown: Expect = |end| matches!(end, TransferEnd::Unknown { .. });
    let rolled_back: Expect = |end| matches!(end, TransferEnd::RolledBack { .. });
    let cases: [(&str, TransferDirection, Expect, &str); 15] = [
        ("refused", ToGuest, not_started, "in use by game"),
        ("refused", ToHost, not_started, "virtual machine is running"),
        ("busy", ToGuest, not_started, "already running"),
        ("ruled-out", ToGuest, not_started, "known defect"),
        ("rolls-back", ToGuest, rolled_back, "did not attach"),
        ("attention", ToGuest, unknown, "Rollback:"),
        (
            "verify-fails",
            ToHost,
            unknown,
            "should be on snd_hda_intel",
        ),
        ("record-mismatch", ToGuest, unknown, "record does not agree"),
        ("stuck", ToGuest, unknown, "Restart the computer"),
        ("interrupted", ToGuest, unknown, "stopped part-way"),
        // Success is never taken on trust.
        (
            "lies",
            ToGuest,
            unknown,
            "record or the GPU's owner disagrees",
        ),
        // No usable answer: the saved record decides.
        ("killed-early", ToGuest, not_started, "GPU was not changed"),
        ("killed", ToGuest, unknown, "interrupted"),
        ("killed", ToHost, unknown, "interrupted"),
        ("malformed", ToHost, not_started, "not valid JSON"),
    ];
    for (scenario, direction, expected, text) in cases {
        let (_fake, end) = ending(scenario, direction);
        assert!(expected(&end), "{scenario} {direction:?}: {end:?}");
        assert!(
            detail(&end).contains(text),
            "{scenario} {direction:?}: {end:?}"
        );
    }
    // The error code and DynamicGPU's advice come with the details.
    let (_fake, end) = ending("attention", ToGuest);
    assert!(
        detail(&end).contains("(DynamicGPU: switch_failed)"),
        "{end:?}"
    );
    assert!(detail(&end).contains("restart the computer"), "{end:?}");
}

/// A format that this Veyron does not know is never read as success.
#[test]
fn an_unknown_answer_format_is_not_trusted() {
    let (fake, end) = ending("schema", ToGuest);
    assert!(matches!(end, TransferEnd::Unknown { .. }), "{end:?}");
    assert!(detail(&end).contains("dynamicgpu.switch.v2"), "{end:?}");
    // The record shows the GPU moved, but without a known answer that is not
    // confirmed; the GPU stays blocked until it is returned.
    assert!(detail(&end).contains("record shows vm"), "{end:?}");
    assert_eq!(fake.written("position"), "vm");
}

/// The GPU that Veyron's review showed is the only one it authorizes.
#[test]
fn only_the_reviewed_gpu_is_authorized() {
    let fake = Fake::new("");
    fake.client.probe();
    let preflight = fake.preflight(ToGuest);
    let authorization = preflight
        .checks
        .iter()
        .find(|check| check.title == "Authorization")
        .unwrap();
    assert!(authorization
        .detail
        .contains("switch-to-vm for 0000:e2:00.0 only"));
    let token = preflight.token.unwrap();
    // DynamicGPU's roles were confirmed again, for another GPU, after the review.
    fs::create_dir_all(fake.folder.join("state")).unwrap();
    fs::write(fake.folder.join("state/primary"), "0000:e3:00.0\n").unwrap();
    let lock = fake.journal().lock().unwrap();
    let end = fake
        .client
        .transfer(&request(ToGuest), &token, &lock, &mut |_| {});
    match &end {
        TransferEnd::NotStarted { detail } => {
            assert!(detail.contains("no longer 0000:e2:00.0"), "{detail}");
            assert!(detail.contains("Review the transfer again"), "{detail}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(fake.written("position"), "");

    // A review is never used for another GPU's transfer.
    let mut other = request(ToGuest);
    other.devices = vec![PciAddress::new(0, 0xe3, 0, 0)];
    let end = fake.client.transfer(&other, &token, &lock, &mut |_| {});
    assert!(
        matches!(&end, TransferEnd::NotStarted { detail } if detail.contains("authorized 0000:e2:00.0")),
        "{end:?}"
    );
    assert_eq!(fake.written("position"), "");

    // Without confirmed roles there is nothing to authorize.
    let fake = Fake::new("unconfirmed");
    fake.client.probe();
    assert_eq!(fake.preflight(ToGuest).token, None);
}

/// The review never authorizes a switch that DynamicGPU rules out.
#[test]
fn unsupported_hardware_is_never_authorized() {
    let fake = Fake::with(
        "",
        &[
            ("SIMULATION_HOST", "nvidia"),
            ("SIMULATION_PRIMARY", "nvidia"),
        ],
    );
    fake.client.probe();
    let preflight = fake.preflight(ToGuest);
    assert_eq!(preflight.token, None);
    assert!(failed(&preflight)
        .iter()
        .any(|check| check.title == "Verification" && check.detail.contains("Two NVIDIA GPUs")));
}

/// After a switch that did not finish, nothing is retried: both directions
/// stay blocked until the GPU is recovered. A clean rollback allows a new try.
#[test]
fn an_unfinished_switch_blocks_both_directions() {
    for scenario in [
        "attention",
        "stuck",
        "interrupted",
        "killed",
        "record-mismatch",
    ] {
        let (fake, end) = ending(scenario, ToGuest);
        assert!(
            matches!(end, TransferEnd::Unknown { .. }),
            "{scenario}: {end:?}"
        );
        fs::write(fake.folder.join("scenario"), "").unwrap();
        for direction in [ToGuest, ToHost] {
            let preflight = fake.client.preflight(&request(direction)).unwrap();
            assert_eq!(preflight.token, None, "{scenario} {direction:?}");
            assert!(
                failed(&preflight)
                    .iter()
                    .any(|check| check.title == "Last switch"),
                "{scenario} {direction:?}: {:?}",
                preflight.checks
            );
        }
    }
    let (fake, end) = ending("rolls-back", ToGuest);
    assert!(matches!(end, TransferEnd::RolledBack { .. }), "{end:?}");
    fs::write(fake.folder.join("scenario"), "").unwrap();
    assert!(fake.preflight(ToGuest).token.is_some());
    assert_eq!(fake.preflight(ToHost).token, None);
}

#[test]
fn only_the_reviewed_program_runs() {
    let fake = Fake::new("");
    fake.client.probe();
    let token = fake.preflight(ToGuest).token.unwrap();
    let program = fake.folder.join("target/release").join(PROGRAM);
    let mut text = fs::read_to_string(&program).unwrap();
    text.push_str("# changed\n");
    fs::write(&program, text).unwrap();
    wait_until_runnable(&program);
    let lock = fake.journal().lock().unwrap();
    match fake
        .client
        .transfer(&request(ToGuest), &token, &lock, &mut |_| {})
    {
        TransferEnd::NotStarted { detail } => {
            assert!(detail.contains("changed since the review"), "{detail}")
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(fake.written("arguments"), "");
}

#[test]
fn a_slow_switch_is_never_ended_and_keeps_the_lock() {
    let mut fake = Fake::new("");
    fake.client.transfer_timeout = Duration::from_millis(150);
    fake.client
        .environment
        .push(("SIMULATION_DELAY".into(), "1.5".into()));
    let (end, _) = fake.run(ToGuest);
    assert!(matches!(end, TransferEnd::StillRunning { .. }), "{end:?}");
    let journal = fake.journal();
    assert!(journal.is_locked().unwrap());
    let deadline = Instant::now() + Duration::from_secs(30);
    while journal.is_locked().unwrap() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(fake.written("lock"), "held");
    assert_eq!(fake.written("position"), "vm");
}

/// A value that DynamicGPU does not have means a DynamicGPU that Veyron does
/// not know.
#[test]
fn unknown_answers_are_refused() {
    let fake = Fake::new("garbled");
    let found = fake.client.probe();
    assert!(!found.is_usable());
    assert!(
        found.describe().contains("does not know"),
        "{}",
        found.describe()
    );
}

/// The menu launcher of a source folder is a script that builds and opens a
/// menu. It is never run.
#[test]
fn only_a_real_program_is_run_outside_a_test_copy() {
    let fake = Fake::new("");
    fs::remove_file(fake.folder.join(SIMULATED)).unwrap();
    let found = fake.client.probe();
    assert!(!found.is_usable());
    assert!(
        found.describe().contains("is not the dynamicgpu program"),
        "{}",
        found.describe()
    );
    assert_eq!(fake.written("arguments"), "");
}

#[test]
fn the_owner_comes_from_dynamicgpu_status() {
    let fake = Fake::new("");
    fake.client.probe();
    let devices = request(ToGuest).devices;
    let before = fake.client.ownership(&devices).unwrap();
    assert_eq!(before.owner, ObservedGpuOwner::Host);
    assert!(
        before.detail.starts_with("primary GPU, with Linux"),
        "{}",
        before.detail
    );
    fake.run(ToGuest);
    let after = fake.client.ownership(&devices).unwrap();
    assert_eq!(after.owner, ObservedGpuOwner::Guest);
    assert!(
        after.detail.contains("0000:e2:00.1 vfio-pci"),
        "{}",
        after.detail
    );
}

/// DynamicGPU says why each process has the GPU open. Only the reasons that its
/// switch handles by itself count, and only for its own primary GPU.
#[test]
fn only_what_dynamicgpu_releases_is_released() {
    let users = r#"[
        {"pid": 1654, "name": "wireplumber", "nodes": ["/dev/snd/controlC0"], "holder": "sound", "unit": null},
        {"pid": 900, "name": "nvidia-powerd", "nodes": ["/dev/nvidia0"], "holder": "service", "unit": "nvidia-powerd.service"},
        {"pid": 7, "name": "game", "nodes": ["/dev/nvidia0"], "holder": "program", "unit": null},
        {"pid": 8, "name": "kwin_wayland", "nodes": ["/dev/dri/card1"], "holder": "desktop", "unit": null},
        {"pid": 9, "name": "new", "nodes": [], "holder": "something new", "unit": null},
        {"pid": 10, "name": "old", "nodes": []}
    ]"#;
    let fake = Fake::with("", &[("SIMULATION_USERS", users)]);
    fake.client.probe();
    let devices = request(ToGuest).devices;
    assert_eq!(fake.client.releases(&devices), [1654, 900]);
    assert!(fake
        .client
        .releases(&[PciAddress::new(0, 0, 2, 0)])
        .is_empty());

    // A build that cannot switch releases nothing.
    let old = Fake::with("earlier-build", &[("SIMULATION_USERS", users)]);
    old.client.probe();
    assert!(old.client.releases(&devices).is_empty());
}

/// The owner alone is not enough while DynamicGPU has something unfinished.
#[test]
fn an_unfinished_switch_makes_the_owner_unsettled() {
    let fake = Fake::new("");
    fake.client.probe();
    let devices = request(ToHost).devices;
    let report = || fake.client.ownership(&devices).unwrap();
    assert_eq!(report().owner, ObservedGpuOwner::Host);
    assert_eq!(report().unsettled, None);
    fs::create_dir_all(fake.folder.join("state")).unwrap();
    let record = |position: &str| {
        fs::write(fake.folder.join("state/position"), position).unwrap();
    };
    for settled in ["host", "vm"] {
        record(settled);
        assert_eq!(report().unsettled, None, "{settled}");
    }
    for position in ["moving", "needs_attention", "reboot_required"] {
        record(position);
        assert!(report().unsettled.is_some(), "{position}");
    }
    let busy = Fake::new("busy");
    busy.client.probe();
    assert!(busy.client.ownership(&devices).unwrap().unsettled.is_some());
}

/// The program moves the GPU if it can. A GPU returns with the engine that
/// moved it: DynamicGPU's record shows whether that was the program.
#[test]
fn the_engine_follows_the_gpu() {
    let fake = Fake::new("");
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("simulation");
    fs::create_dir_all(fake.folder.join("reports/r0")).unwrap();
    for name in [
        "reports/r0/common.sh",
        "reports/r0/_run_nvidia_to_vfio_once.sh",
        "reports/r0/_run_vfio_to_nvidia_once.sh",
    ] {
        let text = fs::read_to_string(scripts.join(name)).unwrap();
        let log = fake.folder.join("log").display().to_string();
        fs::write(fake.folder.join(name), text.replace("@LOG_DIR@", &log)).unwrap();
        fs::set_permissions(fake.folder.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let DynamicGpuAvailability::Connected(info) = fake.client.probe() else {
        panic!("not usable");
    };
    assert_eq!(
        info.engines,
        [TransferEngine::Program, TransferEngine::Scripts]
    );
    let token = |direction| fake.preflight(direction).token.unwrap_or_default();
    // The released program is preferred, also for the GPU that they name.
    assert!(token(ToGuest).starts_with("program:"));
    // Linux has it, whether the program never moved it or has returned it. The
    // scripts are not asked to return it as well.
    fs::create_dir_all(fake.folder.join("state")).unwrap();
    for position in ["", "host"] {
        fs::write(fake.folder.join("state/position"), position).unwrap();
        let preflight = fake.preflight(ToHost);
        assert_eq!(preflight.token, None, "{position}");
        assert!(failed(&preflight)[0].detail.contains("nothing to return"));
    }
    // The scripts moved it: DynamicGPU's record does not say so, the drivers do.
    let scripts_moved = fake.folder.join("state/moved-by-scripts");
    fs::write(&scripts_moved, "").unwrap();
    assert!(token(ToHost).starts_with("scripts:"));
    fs::remove_file(&scripts_moved).unwrap();
    // The program moved it.
    fs::write(fake.folder.join("state/position"), "vm\n").unwrap();
    assert!(token(ToHost).starts_with("program:"));
    assert_eq!(token(ToGuest), "", "already on the VM side");
    // A program switch that did not finish is never handed to the scripts,
    // even for the GPU that they name: the program's state blocks both ways.
    for position in ["moving", "needs_attention", "reboot_required"] {
        fs::write(fake.folder.join("state/position"), format!("{position}\n")).unwrap();
        for direction in [ToGuest, ToHost] {
            let preflight = fake.preflight(direction);
            assert_eq!(preflight.token, None, "{position} {direction:?}");
            assert!(
                failed(&preflight)
                    .iter()
                    .any(|check| check.title == "Last switch"),
                "{position} {direction:?}: {:?}",
                preflight.checks
            );
        }
    }

    // Scripts for another GPU leave this one to the program.
    for name in [
        "reports/r0/_run_nvidia_to_vfio_once.sh",
        "reports/r0/_run_vfio_to_nvidia_once.sh",
    ] {
        let path = fake.folder.join(name);
        let text = fs::read_to_string(&path).unwrap().replace("e2:00", "e3:00");
        fs::write(&path, text).unwrap();
    }
    fs::remove_file(fake.folder.join("state/position")).unwrap();
    fake.client.probe();
    assert!(token(ToGuest).starts_with("program:"));
}

/// The parts of a response that decide, built by hand.
fn response(result: &str, code: i32, changes: &[(&str, &str)]) -> String {
    let mut value: serde_json::Value = serde_json::from_str(&format!(
        r#"{{
          "schema": "dynamicgpu.switch.v1", "operation": "switch-to-vm",
          "check_only": false, "trial": false,
          "authorization": {{"state": "accepted", "accepted": true, "gpu": "0000:e2:00.0", "message": null}},
          "result": "{result}", "started": true, "succeeded": {succeeded}, "exit_code": {code},
          "error": null,
          "verification": {{"performed": true, "passed": true, "problems": []}},
          "rollback": {{"attempted": false, "succeeded": null, "problems": []}},
          "hardware_status": "verified",
          "assignment": {{"gpu": "0000:e2:00.0", "owner": "vfio", "drivers": []}},
          "record": {{"position": "vm", "milestone": "GPU on VFIO", "switching_now": false}},
          "status": null, "status_error": null, "log_file": null, "advice": []
        }}"#,
        succeeded = result == "completed",
    ))
    .unwrap();
    for (path, json) in changes {
        let mut target = &mut value;
        for key in path.split('.') {
            target = &mut target[key];
        }
        *target = serde_json::from_str(json).unwrap();
    }
    value.to_string()
}

fn status(recorded: &str, owner: &str) -> std::result::Result<Status, String> {
    Ok(serde_json::from_str(&format!(
        r#"{{"gpus": [{{"address": "0000:e2:00.0", "name": "GPU", "role": "primary",
            "owner": "{owner}", "drivers": [["0000:e2:00.0", "GPU", null]],
            "users": [], "usage_complete": true}}],
           "switching_now": false, "recorded": {recorded}, "milestone": null,
           "sleep": {{"blocked": false, "reason": null}}, "problem": false,
           "advice": [], "last_log": null}}"#
    ))
    .unwrap())
}

fn judge(lines: &str, code: i32, after: std::result::Result<Status, String>) -> TransferEnd {
    let mut report = ProgramReport::default();
    for line in lines.lines() {
        report.line(line, &mut |_| {});
    }
    let gpu = PciAddress::new(0, 0xe2, 0, 0);
    report.judge(ExitStatus::from_raw(code << 8), ToGuest, &gpu, || after)
}

fn answered(json: &str, code: i32) -> TransferEnd {
    judge(
        &format!("VEYRON_STARTED\n{json}"),
        code,
        Err("not needed".into()),
    )
}

/// Only an answer that agrees with itself and with the saved record succeeds.
#[test]
fn success_needs_verification_and_an_agreeing_record() {
    assert!(matches!(
        answered(&response("completed", 0, &[]), 0),
        TransferEnd::Completed { .. }
    ));
    let doubtful: [&[(&str, &str)]; 7] = [
        &[("verification.passed", "false")],
        &[
            ("verification.performed", "false"),
            ("verification.passed", "null"),
        ],
        &[("record.position", "\"moving\"")],
        &[("assignment.owner", "\"linux\"")],
        &[("assignment.gpu", "\"0000:e3:00.0\"")],
        &[
            ("authorization.state", "\"not_checked\""),
            ("authorization.accepted", "false"),
        ],
        &[
            ("succeeded", "false"),
            ("exit_code", "5"),
            (
                "error",
                r#"{"code": "record_mismatch", "message": "not recorded", "details": []}"#,
            ),
        ],
    ];
    for changes in doubtful {
        let code = if changes.iter().any(|(path, _)| *path == "exit_code") {
            5
        } else {
            0
        };
        let end = answered(&response("completed", code, changes), code);
        assert!(
            matches!(end, TransferEnd::Unknown { .. }),
            "{changes:?}: {end:?}"
        );
    }
}

/// An answer that is not one this Veyron knows is not read as one: the saved
/// record decides, and never towards success.
#[test]
fn unusable_answers_fall_back_to_the_record() {
    let good = response("completed", 0, &[]);
    let unusable = [
        (good.replace("switch.v1", "switch.v2"), 0, "format"),
        (
            good.replace("\"completed\"", "\"finished\""),
            0,
            "does not match",
        ),
        (
            good.replace("switch-to-vm", "switch-to-host"),
            0,
            "instead of",
        ),
        (good.clone(), 4, "exit code 0"),
        (good[..good.len() / 2].to_string(), 0, "not valid JSON"),
        (
            good.replace("\"schema\"", "\"scheme\""),
            0,
            "names no format",
        ),
    ];
    for (text, code, why) in unusable {
        // The record shows the GPU moved: that is not confirmed.
        let end = judge(
            &format!("VEYRON_STARTED\n{text}"),
            code,
            status(r#""vm""#, "vfio"),
        );
        assert!(matches!(end, TransferEnd::Unknown { .. }), "{why}: {end:?}");
        assert!(detail(&end).contains(why), "{why}: {end:?}");
        // The record and the drivers show the GPU unchanged.
        let end = judge(
            &format!("VEYRON_STARTED\n{text}"),
            code,
            status("null", "linux"),
        );
        assert!(
            matches!(end, TransferEnd::NotStarted { .. }),
            "{why}: {end:?}"
        );
    }
    // Killed without an answer, and DynamicGPU's state unreadable.
    let end = judge("VEYRON_STARTED", 137, Err("gone".into()));
    assert!(matches!(end, TransferEnd::Unknown { .. }), "{end:?}");
    assert!(detail(&end).contains("could not be read"), "{end:?}");
    // Killed part-way: the record says so, and nothing is retried.
    let end = judge("VEYRON_STARTED", 137, status(r#""moving""#, "nobody"));
    assert!(detail(&end).contains("interrupted"), "{end:?}");
    // Stray lines around the answer are kept for the user, the answer still counts.
    let end = judge(
        &format!("VEYRON_STARTED\nwarning: something\n{good}"),
        0,
        Err("".into()),
    );
    assert!(matches!(end, TransferEnd::Completed { .. }), "{end:?}");
}

#[test]
fn refusals_and_failures_are_told_apart() {
    let refusal = |code: &str, state: &str, result: &str, exit: i32| {
        response(
            result,
            exit,
            &[
                ("started", "false"),
                ("succeeded", "false"),
                ("authorization.state", &format!("\"{state}\"")),
                (
                    "authorization.accepted",
                    if state == "accepted" { "true" } else { "false" },
                ),
                ("authorization.message", "\"Why.\""),
                ("verification.performed", "false"),
                ("verification.passed", "null"),
                ("record.position", "null"),
                ("assignment.owner", "\"linux\""),
                (
                    "error",
                    &format!(
                        r#"{{"code": "{code}", "message": "Because.", "details": ["Because."]}}"#
                    ),
                ),
            ],
        )
    };
    for (code, state, result, exit, text) in [
        (
            "authorization",
            "missing",
            "unauthorized",
            3,
            "did not accept",
        ),
        (
            "authorization",
            "invalid",
            "unauthorized",
            3,
            "did not accept",
        ),
        (
            "authorization",
            "mismatch",
            "unauthorized",
            3,
            "no longer 0000:e2:00.0",
        ),
        (
            "roles_unconfirmed",
            "not_checked",
            "refused",
            1,
            "roles_unconfirmed",
        ),
        ("not_allowed", "accepted", "refused", 1, "not_allowed"),
        ("preflight", "accepted", "refused", 1, "preflight"),
        ("busy", "not_checked", "refused", 1, "busy"),
        ("usage", "not_checked", "usage", 2, "usage"),
    ] {
        let end = answered(&refusal(code, state, result, exit), exit);
        assert!(
            matches!(end, TransferEnd::NotStarted { .. }),
            "{code}: {end:?}"
        );
        assert!(detail(&end).contains(text), "{code}: {end:?}");
        assert!(detail(&end).contains("Because"), "{code}: {end:?}");
    }
    // A refusal that says it started is not believed.
    let odd = response("refused", 1, &[("succeeded", "false")]);
    assert!(matches!(answered(&odd, 1), TransferEnd::Unknown { .. }));

    let failed = |result: &str, exit: i32, changes: &[(&str, &str)]| {
        let mut all = vec![("succeeded", "false")];
        all.extend_from_slice(changes);
        answered(&response(result, exit, &all), exit)
    };
    let back = [
        ("rollback.attempted", "true"),
        ("rollback.succeeded", "true"),
        ("record.position", "\"host\""),
        ("assignment.owner", "\"linux\""),
    ];
    assert!(matches!(
        failed("rolled_back", 4, &back),
        TransferEnd::RolledBack { .. }
    ));
    // A rollback that the record does not confirm.
    let mut unconfirmed = back.to_vec();
    unconfirmed[2] = ("record.position", "\"needs_attention\"");
    assert!(matches!(
        failed("rolled_back", 4, &unconfirmed),
        TransferEnd::Unknown { .. }
    ));
    for (result, exit, text) in [
        ("needs_attention", 5, "needs attention"),
        ("reboot_required", 6, "Restart the computer"),
        ("interrupted", 7, "stopped part-way"),
        ("ready", 0, "does not fit"),
    ] {
        let end = failed(result, exit, &[]);
        assert!(
            matches!(end, TransferEnd::Unknown { .. }),
            "{result}: {end:?}"
        );
        assert!(detail(&end).contains(text), "{result}: {end:?}");
    }
}

#[test]
fn the_password_dialog_and_the_launcher_are_understood() {
    // pkexec: the password dialog was cancelled, or the launcher refused.
    assert!(matches!(
        judge("", 126, Err("not asked".into())),
        TransferEnd::NotStarted { detail } if detail.contains("cancelled")
    ));
    assert!(matches!(
        judge("", 127, Err("not asked".into())),
        TransferEnd::NotStarted { detail } if detail.contains("not given")
    ));
    assert!(matches!(
        judge(
            "VEYRON_REFUSED the dynamicgpu program changed since the review",
            98,
            Err("not asked".into())
        ),
        TransferEnd::NotStarted { .. }
    ));
}

/// The launcher passes the authorization and the lock on, and never answers a
/// question: standard input stays the lock.
#[test]
fn the_launcher_hands_over_the_lock_and_the_authorization() {
    let fake = Fake::new("");
    let program = fake.folder.join("target/release").join(PROGRAM);
    let sum = fake.client.hash(&program).unwrap();
    let lock = fake.journal().lock().unwrap();
    let output = fake
        .client
        .command(Path::new("/usr/bin/bash"))
        .args(["-c", PROGRAM_LAUNCHER, "veyron-transfer"])
        .arg(&program)
        .args([sum.as_str(), "switch-to-vm", "0000:e2:00.0", "0"])
        .stdin(Stdio::from(lock.share().unwrap()))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    let answer = text.strip_prefix("VEYRON_STARTED\n").expect("started");
    let value: serde_json::Value = serde_json::from_str(answer).unwrap();
    assert_eq!(value["schema"], "dynamicgpu.switch.v1");
    assert_eq!(value["result"], "completed");
    assert_eq!(fake.written("lock"), "held");
    assert_eq!(
        fake.written("arguments"),
        "switch-to-vm --json --authorize switch-to-vm:0000:e2:00.0"
    );
    assert!(!PROGRAM_LAUNCHER.contains("<<<"), "no answer is fed to it");
}

// ------------------------------------------------- dynamicgpu run -- <program>

impl Fake {
    fn run_request(command: &[&str]) -> OffloadRequest {
        OffloadRequest {
            gpu: PciAddress::new(0, 0xe2, 0, 0),
            command: command.iter().map(ToString::to_string).collect(),
        }
    }

    /// Start a program and wait for its end.
    fn start(&self, command: &[&str]) -> (Result<OffloadStarted>, Option<OffloadEnd>) {
        self.client.probe();
        let (sender, receiver) = mpsc::channel();
        let result = self.client.start_program(
            &Self::run_request(command),
            Box::new(move |end| {
                let _ = sender.send(end);
            }),
        );
        let end = receiver.recv_timeout(Duration::from_secs(30)).ok();
        (result, end)
    }

    fn refused(&self, words: &str) {
        let marker = self.folder.join("started");
        let (result, end) = self.start(&["touch", marker.to_str().unwrap()]);
        let error = result.unwrap_err();
        assert!(matches!(error, Error::OffloadRefused(_)), "{error}");
        assert!(error.to_string().contains(words), "{error}");
        assert_eq!(end, None, "nothing ran, so nothing ended");
        assert!(!marker.exists(), "the program must not run");
    }
}

#[test]
fn run_is_offered_only_by_a_dynamicgpu_that_has_it() {
    // Every build has it, also the normal build that cannot switch.
    for scenario in ["", "normal-build"] {
        let fake = Fake::new(scenario);
        fake.client.probe();
        let available = fake.client.offload();
        assert!(available.is_available(), "{scenario}: {available:?}");
        assert!(matches!(
            available,
            OffloadAvailability::Available {
                simulated: true,
                ..
            }
        ));
    }
    let old = Fake::new("no-run");
    old.client.probe();
    let reason = old.client.offload().describe();
    assert!(reason.contains("has no run command"), "{reason}");
    old.refused("has no run command");

    let missing = DynamicGpuProgram::new();
    missing.set_location(Some("/nonexistent/DynamicGPU".into()));
    missing.probe();
    assert!(!missing.offload().is_available());
}

#[test]
fn a_program_gets_the_nvidia_settings_and_nothing_else_changes() {
    let mut fake = Fake::new("");
    // As inherited from the desktop file that keeps programs on the host GPU.
    fake.client.environment.extend([
        (
            "VK_DRIVER_FILES".to_string(),
            "/usr/share/vulkan/icd.d/intel_icd.json".to_string(),
        ),
        (
            "VK_ICD_FILENAMES".into(),
            "/usr/share/vulkan/icd.d/intel_icd.json".into(),
        ),
        (
            "__EGL_VENDOR_LIBRARY_FILENAMES".into(),
            "/usr/share/glvnd/egl_vendor.d/50_mesa.json".into(),
        ),
        ("KWIN_DRM_DEVICES".into(), "/dev/dri/card1".into()),
        ("DISABLE_LAYER_NV_OPTIMUS_1".into(), "1".into()),
        ("LANG".into(), "C.UTF-8".into()),
    ]);
    let output = fake.folder.join("environment");
    let script = format!("env >{}; sleep 0.3", output.display());
    let (started, end) = fake.start(&["sh", "-c", &script]);
    let started = started.unwrap();
    assert!(started.confirmed, "the mark was seen");
    assert_eq!(started.ended_early, None);
    assert_eq!(started.name, "sh");
    assert_eq!(end, Some(OffloadEnd::Exited(0)));
    let environment: BTreeMap<String, String> = fs::read_to_string(&output)
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    // OpenGL through GLX and EGL, and Vulkan through NVIDIA's layer.
    assert_eq!(environment["__NV_PRIME_RENDER_OFFLOAD"], "1");
    assert_eq!(environment["__GLX_VENDOR_LIBRARY_NAME"], "nvidia");
    assert_eq!(environment["__VK_LAYER_NV_optimus"], "NVIDIA_only");
    assert_eq!(environment["DYNAMICGPU_OFFLOAD"], "0000:e2:00.0");
    // The desktop's limits to the host GPU are lifted for this program only.
    for limit in [
        "VK_DRIVER_FILES",
        "VK_ICD_FILENAMES",
        "__EGL_VENDOR_LIBRARY_FILENAMES",
        "DISABLE_LAYER_NV_OPTIMUS_1",
    ] {
        assert!(!environment.contains_key(limit), "{limit}");
    }
    // KWin's settings and everything else pass unchanged.
    assert_eq!(environment["KWIN_DRM_DEVICES"], "/dev/dri/card1");
    assert_eq!(environment["LANG"], "C.UTF-8");
    // Veyron's own environment was not changed.
    assert!(std::env::var_os("__NV_PRIME_RENDER_OFFLOAD").is_none());
}

#[test]
fn arguments_and_exit_codes_pass_through_unchanged() {
    let fake = Fake::new("");
    let output = fake.folder.join("arguments");
    let script = format!("printf '%s\\n' \"$@\" >{}; exit 7", output.display());
    let (started, end) = fake.start(&["sh", "-c", &script, "sh", "a b", "", "--flag"]);
    let started = started.unwrap();
    assert_eq!(end, Some(OffloadEnd::Exited(7)));
    // Ended so quickly that it may have been seen or not.
    if let Some(code) = started.ended_early {
        assert_eq!(code, 7);
    }
    assert_eq!(fs::read_to_string(output).unwrap(), "a b\n\n--flag\n");
}

#[test]
fn a_crashed_program_is_reported_as_such() {
    let fake = Fake::new("");
    let (started, end) = fake.start(&["sh", "-c", "sleep 0.3; kill -SEGV $$"]);
    assert!(started.unwrap().confirmed);
    assert_eq!(end, Some(OffloadEnd::Signalled(11)));
}

#[test]
fn run_refuses_while_the_vm_side_has_the_gpu() {
    let fake = Fake::new("");
    assert!(matches!(fake.run(ToGuest).0, TransferEnd::Completed { .. }));
    fake.refused("with the VM side. Return it first");
    assert!(matches!(fake.run(ToHost).0, TransferEnd::Completed { .. }));
    let (started, _) = fake.start(&["true"]);
    assert!(started.is_ok());
}

#[test]
fn run_refuses_after_an_unfinished_switch() {
    let fake = Fake::new("");
    fs::create_dir_all(fake.folder.join("state")).unwrap();
    fs::write(fake.folder.join("state/position"), "needs_attention\n").unwrap();
    fake.refused("did not finish cleanly");
}

#[test]
fn run_refuses_during_a_switch() {
    let fake = Fake::new("");
    fs::create_dir_all(fake.folder.join("state")).unwrap();
    fs::write(fake.folder.join("state/lock"), "").unwrap();
    // A switch holds DynamicGPU's lock exclusively.
    let switching = File::open(fake.folder.join("state/lock")).unwrap();
    switching.lock().unwrap();
    fake.refused("A switch is running right now");
    drop(switching);
    assert!(fake.start(&["true"]).0.is_ok());
}

#[test]
fn run_refuses_without_confirmed_roles_and_for_amd_and_intel() {
    Fake::new("unconfirmed").refused("roles have not been confirmed");
    for (vendor, name) in [("amd", "an AMD"), ("intel", "an Intel")] {
        Fake::with("", &[("SIMULATION_PRIMARY", vendor)])
            .refused(&format!("cannot start programs on {name} primary GPU yet"));
    }
}

#[test]
fn a_missing_program_is_explained() {
    let fake = Fake::new("");
    let (result, end) = fake.start(&["veyron-no-such-program"]);
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("veyron-no-such-program could not be started"),
        "{error}"
    );
    assert_eq!(end, None);
    let error = fake
        .client
        .start_program(&Fake::run_request(&["./relative"]), Box::new(|_| {}))
        .unwrap_err();
    assert!(error.to_string().contains("not a full path"), "{error}");
}

#[test]
fn the_output_of_a_program_is_kept_per_program() {
    let mut fake = Fake::new("");
    let folder = fake.folder.join("programs");
    fake.client.output_folder = Some(folder.clone());
    let (started, end) = fake.start(&["sh", "-c", "echo hello; echo trouble >&2; sleep 0.2"]);
    let started = started.unwrap();
    assert_eq!(end, Some(OffloadEnd::Exited(0)));
    assert_eq!(
        started.output.as_deref(),
        Some(folder.join("sh.log").as_path())
    );
    assert_eq!(
        fs::read_to_string(folder.join("sh.log")).unwrap(),
        "hello\ntrouble\n"
    );
    // A refusal is read from the same file.
    fs::write(fake.folder.join("state/position"), "vm\n").unwrap();
    fake.refused("with the VM side");
}

/// On real hardware, with the real DynamicGPU, while Linux has the primary
/// GPU: `VEYRON_REAL_DYNAMICGPU=<DynamicGPU folder or program> cargo test -p veyron-ipc
/// -- --ignored real_dynamicgpu`. Starts `vulkaninfo --summary` and
/// `glxinfo -B` through Veyron's own launch code and checks that they ran on
/// the NVIDIA GPU; nothing is switched.
#[test]
#[ignore = "needs the real DynamicGPU and an NVIDIA primary GPU on the nvidia driver"]
fn real_dynamicgpu_starts_programs_on_the_nvidia_gpu() {
    let folder = PathBuf::from(
        std::env::var_os("VEYRON_REAL_DYNAMICGPU").expect("set VEYRON_REAL_DYNAMICGPU"),
    );
    let output = std::env::temp_dir().join(format!("veyron-real-run-{}", std::process::id()));
    let client = DynamicGpuProgram::new().with_output_folder(Some(output.clone()));
    client.set_location(Some(folder));
    assert!(client.probe().is_usable() || client.offload().is_available());
    let available = client.offload();
    assert!(
        matches!(
            available,
            OffloadAvailability::Available {
                simulated: false,
                ..
            }
        ),
        "{available:?}"
    );
    let selection = client.selection().expect("DynamicGPU reports its roles");
    assert!(selection.roles_confirmed);
    let gpu = selection.primary.expect("a primary GPU").address;
    let start = |command: &[&str]| {
        let (sender, receiver) = mpsc::channel();
        let started = client
            .start_program(
                &OffloadRequest {
                    gpu: gpu.clone(),
                    command: command.iter().map(ToString::to_string).collect(),
                },
                Box::new(move |end| {
                    let _ = sender.send(end);
                }),
            )
            .unwrap();
        let end = receiver.recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(end, OffloadEnd::Exited(0), "{command:?}");
        fs::read_to_string(started.output.unwrap()).unwrap()
    };
    let vulkan = start(&["vulkaninfo", "--summary"]);
    let first = vulkan
        .split("GPU0:")
        .nth(1)
        .and_then(|gpu| gpu.lines().find(|line| line.contains("deviceName")))
        .unwrap_or_default()
        .to_string();
    assert!(
        first.contains("NVIDIA"),
        "Vulkan's first GPU: {first}\n{vulkan}"
    );
    let opengl = start(&["glxinfo", "-B"]);
    assert!(
        opengl
            .lines()
            .any(|line| line.starts_with("OpenGL renderer string") && line.contains("NVIDIA")),
        "{opengl}"
    );
    let environment = start(&["sh", "-c", "env"]);
    assert!(
        environment.contains(&format!("DYNAMICGPU_OFFLOAD={gpu}")),
        "{environment}"
    );
    let _ = fs::remove_dir_all(output);
}
