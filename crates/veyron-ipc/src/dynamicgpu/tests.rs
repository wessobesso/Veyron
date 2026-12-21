//! The transfer scripts, with simulated copies of them.

use super::scripts::{contract, Report, LAUNCHER, PROXY_UNIT};
use super::*;
use std::sync::atomic::{AtomicU32, Ordering};
use veyron_core::gpu::journal::TransferJournal;

/// A copy of the simulated DynamicGPU with its own log folder.
struct Simulation {
    folder: PathBuf,
    program: DynamicGpuProgram,
}

impl Simulation {
    fn new(scenario: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let folder = std::env::temp_dir().join(format!(
            "veyron-ipc-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("simulation");
        fs::create_dir_all(folder.join("reports/r0")).unwrap();
        for name in [
            SIMULATED,
            "reports/r0/common.sh",
            contract(TransferDirection::ToGuest).file,
            contract(TransferDirection::ToHost).file,
        ] {
            fs::copy(source.join(name), folder.join(name)).unwrap();
        }
        let simulation = Self {
            program: DynamicGpuProgram {
                location: Mutex::new(Some(folder.clone())),
                environment: vec![
                    ("SIMULATION".into(), scenario.into()),
                    // Never follow the environment of the tests.
                    ("SIMULATION_FILE".into(), String::new()),
                    ("VEYRON_GPU_TEST_ROOT".into(), String::new()),
                    (
                        "SIMULATION_STATE".into(),
                        folder.join("state").display().to_string(),
                    ),
                ],
                ..DynamicGpuProgram::new()
            },
            folder,
        };
        for direction in [TransferDirection::ToGuest, TransferDirection::ToHost] {
            let log = simulation.folder.join("log").display().to_string();
            simulation.edit(direction, "@LOG_DIR@", &log);
        }
        simulation
    }

    fn edit(&self, direction: TransferDirection, old: &str, new: &str) {
        let path = self.folder.join(contract(direction).file);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(old));
        fs::write(&path, text.replace(old, new)).unwrap();
    }

    fn journal(&self) -> TransferJournal {
        TransferJournal::new(self.folder.join("state"))
    }

    fn run(&self, direction: TransferDirection) -> (TransferEnd, Vec<String>) {
        assert!(self.program.probe().is_usable());
        let preflight = self.program.preflight(&request(direction)).unwrap();
        let token = preflight.token.expect("the preflight allows it");
        let lock = self.journal().lock().unwrap();
        let mut steps = Vec::new();
        let end = self
            .program
            .transfer(&request(direction), &token, &lock, &mut |step| {
                steps.push(step)
            });
        (end, steps)
    }
}

impl Drop for Simulation {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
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

use TransferDirection::{ToGuest, ToHost};

#[test]
fn a_wrong_folder_is_explained() {
    let program = DynamicGpuProgram::new();
    assert_eq!(program.availability(), DynamicGpuAvailability::Unchecked);
    let empty = Simulation::new("");
    fs::remove_dir_all(empty.folder.join("reports")).unwrap();
    for (place, expected) in [
        (PathBuf::from("/nonexistent/DynamicGPU"), "cannot be opened"),
        (PathBuf::from("DynamicGPU"), "not an absolute path"),
        (empty.folder.clone(), "does not contain DynamicGPU"),
    ] {
        program.set_location(Some(place));
        let found = program.probe();
        let reason = found.describe();
        assert_eq!(found.label(), "cannot be used");
        assert!(reason.contains(expected), "{reason}");
        assert!(reason.contains("Preferences > GPU"), "{reason}");
        assert!(program.preflight(&request(ToGuest)).is_err());
    }
}

/// The scripts need neither the program nor the GPUs window.
#[test]
fn the_folder_or_a_program_in_it_can_be_chosen() {
    let simulation = Simulation::new("");
    let tool = simulation.folder.join("target/release").join(PROGRAM);
    assert_eq!(simulation.program.probe().label(), "ready (simulated)");
    assert_eq!(simulation.program.state().program, None);
    fs::create_dir_all(tool.parent().unwrap()).unwrap();
    let fake = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("simulation/bin")
        .join(PROGRAM);
    fs::copy(fake, &tool).unwrap();
    super::program_tests::wait_until_runnable(&tool);
    simulation.program.set_location(Some(tool.clone()));
    let DynamicGpuAvailability::Connected(info) = simulation.program.probe() else {
        panic!("not usable");
    };
    // The scripts are found above the program, and the scripts move their GPU.
    assert_eq!(
        info.engines,
        [TransferEngine::Scripts, TransferEngine::Program]
    );
    assert_eq!(
        simulation.program.state().program.as_ref().unwrap().path,
        tool
    );
}

/// Finds the DynamicGPU of this computer, if it has one. This runs its
/// read-only commands, so it is skipped unless VEYRON_TEST_INSTALLED_DYNAMICGPU
/// is set.
#[test]
fn an_installed_dynamicgpu_is_found_without_configuration() {
    if std::env::var_os("VEYRON_TEST_INSTALLED_DYNAMICGPU").is_none() {
        eprintln!("skipped: set VEYRON_TEST_INSTALLED_DYNAMICGPU to ask the real DynamicGPU");
        return;
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let script = contract(ToGuest).file;
    let installed = ["DynamicGPU", "Documents/DynamicGPU", "Projects/DynamicGPU"]
        .iter()
        .any(|folder| home.join(folder).join(script).is_file());
    if !installed {
        eprintln!("skipped: DynamicGPU is not installed");
        return;
    }
    let client = DynamicGpuProgram::new();
    let found = client.probe();
    assert!(found.is_usable(), "{}", found.describe());
    eprintln!("{}", found.describe());
    if let Some(selection) = client.selection() {
        eprintln!(
            "{}: {}; {:?}",
            selection.combination(),
            selection.status.label(),
            selection.reasons
        );
    }
}

#[test]
fn the_search_covers_the_usual_places() {
    let folder = Simulation::new("").folder.clone();
    let tools = folder.join("bin");
    fs::create_dir_all(&tools).unwrap();
    fs::write(tools.join(PROGRAM), "").unwrap();
    let places = usual_places(
        Some(std::env::join_paths([tools.as_path(), Path::new("relative")]).unwrap()),
        Some("/home/someone".into()),
        Some("/src/Veyron/target/release/veyron".into()),
    );
    assert_eq!(places[0], tools.join(PROGRAM));
    for expected in [
        "/src/DynamicGPU",
        "/home/someone/Documents/DynamicGPU",
        "/opt/dynamicgpu",
    ] {
        assert!(places.contains(&expected.into()), "{expected}");
    }
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn both_directions_work_repeatedly() {
    let simulation = Simulation::new("");
    for _ in 0..2 {
        let (end, steps) = simulation.run(ToGuest);
        assert!(matches!(end, TransferEnd::Completed { .. }), "{end:?}");
        assert_eq!(steps.last().unwrap(), "DynamicGPU verifies the result");
        let (end, _) = simulation.run(ToHost);
        assert!(matches!(end, TransferEnd::Completed { .. }), "{end:?}");
    }
    // The second round archived the first one and deleted nothing.
    let archives = fs::read_dir(simulation.folder.join("log"))
        .unwrap()
        .filter(|entry| {
            let name = entry.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with("archive-veyron-")
        })
        .count();
    assert_eq!(archives, 2);
}

#[test]
fn every_end_of_a_script_is_understood() {
    let end = |scenario: &str, direction| Simulation::new(scenario).run(direction).0;
    // Stopped by a check of DynamicGPU, before any change.
    for (scenario, direction, reason) in [
        ("held", ToGuest, "holder on /dev/nvidia0"),
        ("still-running", ToHost, "qemu still running"),
    ] {
        match end(scenario, direction) {
            TransferEnd::NotStarted { detail } => assert!(detail.contains(reason), "{detail}"),
            other => panic!("{scenario}: {other:?}"),
        }
    }
    assert!(matches!(
        end("recovers", ToGuest),
        TransferEnd::RolledBack { .. }
    ));
    for (scenario, direction) in [
        ("gpu-fails", ToGuest),
        ("killed", ToGuest),
        ("desktop-fails", ToGuest),
        ("silent", ToGuest),
        ("return-fails", ToHost),
    ] {
        let end = end(scenario, direction);
        assert!(
            matches!(end, TransferEnd::Unknown { .. }),
            "{scenario}: {end:?}"
        );
    }
    match end("audio-hangs", ToGuest) {
        TransferEnd::Unknown { detail } => assert!(detail.contains("restart the computer")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_failed_run_needs_a_human_first() {
    let simulation = Simulation::new("gpu-fails");
    simulation.run(ToGuest);
    let preflight = simulation.program.preflight(&request(ToGuest)).unwrap();
    assert_eq!(preflight.token, None);
    assert!(preflight
        .checks
        .iter()
        .any(|check| check.result == PreflightResult::Failed && check.detail.contains("Review")));
    // A run that only failed its checks changed nothing.
    let simulation = Simulation::new("held");
    simulation.run(ToGuest);
    simulation.run(ToGuest);
}

#[test]
fn only_the_reviewed_script_runs() {
    let simulation = Simulation::new("");
    simulation.program.probe();
    let token = simulation
        .program
        .preflight(&request(ToGuest))
        .unwrap()
        .token
        .unwrap();
    simulation.edit(ToGuest, "both on vfio-pci", "something else");
    let lock = simulation.journal().lock().unwrap();
    match simulation
        .program
        .transfer(&request(ToGuest), &token, &lock, &mut |_| {})
    {
        TransferEnd::NotStarted { detail } => assert!(detail.contains("changed since"), "{detail}"),
        other => panic!("{other:?}"),
    }
    assert!(!simulation.folder.join("log").exists());
}

#[test]
fn unknown_scripts_and_other_gpus_are_refused() {
    let simulation = Simulation::new("");
    simulation.program.probe();
    let mut other = request(ToGuest);
    other.devices = vec![PciAddress::new(0, 2, 0, 0)];
    assert_eq!(simulation.program.preflight(&other).unwrap().token, None);

    simulation.edit(ToGuest, "TO_VFIO_PASS", "FINISHED");
    let found = simulation.program.probe();
    assert!(!found.is_usable());
    assert!(found.describe().contains("does not know it"));

    let simulation = Simulation::new("");
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        simulation.folder.join(contract(ToHost).file),
        fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    assert!(simulation
        .program
        .probe()
        .describe()
        .contains("other users"));
}

#[test]
fn a_slow_transfer_is_never_ended_and_keeps_the_lock() {
    let mut simulation = Simulation::new("");
    simulation.program.transfer_timeout = Duration::from_millis(150);
    simulation
        .program
        .environment
        .push(("SIMULATION_DELAY".into(), "1.5".into()));
    let (end, _) = simulation.run(ToGuest);
    assert!(matches!(end, TransferEnd::StillRunning { .. }));
    // As if Veyron had ended: only the process holds the lock now.
    let journal = simulation.journal();
    assert!(journal.is_locked().unwrap());
    assert!(journal.lock().is_err());
    let deadline = Instant::now() + Duration::from_secs(10);
    while journal.is_locked().unwrap() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    let output = journal.lock().unwrap().output_path().to_path_buf();
    assert!(fs::read_to_string(output).unwrap().contains("TO_VFIO_PASS"));
}

/// The lines of real runs on 2026-12-18 that decide the result.
#[test]
fn the_output_of_real_runs_is_a_success() {
    use std::os::unix::process::ExitStatusExt;
    for (direction, lines) in [
        (
            ToGuest,
            "MILESTONE 2026-12-18T18:47:18-05:00 PHASE=START uid=0 run=vfio-vm-to-vfio-20261218T184715\n\
             MILESTONE 2026-12-18T18:47:18-05:00 PHASE=OVERRIDES_VFIO\n\
             MILESTONE 2026-12-18T18:47:21-05:00 PHASE=GPU_TO_VFIO\n\
             OK: bound bdf=0000:02:00.0 driver=vfio-pci writer_rc=0\n\
             MILESTONE 2026-12-18T18:47:23-05:00 PHASE=TO_VFIO_DONE\n\
             TO_VFIO_PASS: both on vfio-pci; /dev/vfio/12 free; Intel desktop OK\n",
        ),
        (
            ToHost,
            "MILESTONE 2026-12-19T09:11:30-05:00 PHASE=RESTORE_START uid=0 run=vfio-vm-restore-20261218T110226\n\
             MILESTONE 2026-12-19T09:11:31-05:00 PHASE=RESTORE_PRE_OK\n\
             OK: bound bdf=0000:02:00.0 driver=nvidia writer_rc=0\n\
             MILESTONE 2026-12-19T09:11:37-05:00 PHASE=DONE\n\
             RESTORE_PASS EXIT=0\n",
        ),
    ] {
        let mut report = Report::default();
        for line in lines.lines() {
            report.line(line, &mut |_| {});
        }
        assert!(matches!(
            report.judge(ExitStatus::from_raw(0), direction),
            TransferEnd::Completed { .. }
        ));
    }
}

#[test]
fn a_hang_or_a_blocked_return_stops_the_other_direction() {
    let blocked = |simulation: &Simulation, direction| {
        let preflight = simulation.program.preflight(&request(direction)).unwrap();
        assert_eq!(preflight.token, None);
        preflight
            .checks
            .into_iter()
            .find(|check| check.result == PreflightResult::Failed)
            .unwrap()
            .detail
    };
    // The script has ended, but its driver change has not.
    let simulation = Simulation::new("audio-hangs");
    simulation.run(ToGuest);
    assert!(blocked(&simulation, ToHost).contains("restart the computer"));

    // Killed, or started by hand and still running.
    let simulation = Simulation::new("killed");
    simulation.run(ToGuest);
    assert!(blocked(&simulation, ToHost).contains("still runs or was interrupted"));

    // The scripts ended properly, so the host may get the GPU back.
    let simulation = Simulation::new("desktop-fails");
    simulation.run(ToGuest);
    let preflight = simulation.program.preflight(&request(ToHost)).unwrap();
    assert!(preflight.token.is_some());

    // A GPU that could not return must not leave again.
    let simulation = Simulation::new("return-fails");
    simulation.run(ToHost);
    assert!(blocked(&simulation, ToGuest).contains("did not finish correctly"));
}

/// Runs the launcher with a fake `systemctl`.
#[test]
fn the_proxy_counts_only_when_it_is_ready() {
    for (systemctl, ready, expected) in [
        ("exit 0", true, false),
        ("exit 0", false, true),
        ("[ $1 != start ]", true, true),
        ("[ $1 != is-active ]", true, true),
        // Not installed.
        ("[ $1 != cat ]", false, false),
    ] {
        let simulation = Simulation::new("");
        simulation.program.probe();
        let script = simulation.program.state().scripts.clone().unwrap().to_guest;
        let tools = simulation.folder.join("tools");
        fs::create_dir(&tools).unwrap();
        let program = tools.join("systemctl");
        fs::write(&program, format!("#!/bin/bash\n{systemctl}\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let marker = simulation.folder.join("ready");
        if ready {
            fs::write(&marker, "ready").unwrap();
        }
        let token = simulation.program.token(&script).unwrap();
        let (script_sum, status_sum) = token.split_once('-').unwrap();
        let output = simulation
            .program
            .command(Path::new("/usr/bin/bash"))
            .env("PATH", format!("{}:/usr/bin", tools.display()))
            .args(["-c", LAUNCHER, "veyron-transfer"])
            .arg(&script.path)
            .arg(script_sum)
            .arg(&script.status)
            .args([status_sum, PROXY_UNIT])
            .arg(&marker)
            .output()
            .unwrap();
        assert!(output.status.success());
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("TO_VFIO_PASS"));
        assert_eq!(
            text.contains("VEYRON_PROXY_FAILED"),
            expected,
            "{systemctl} {ready}: {text}"
        );
    }
}
