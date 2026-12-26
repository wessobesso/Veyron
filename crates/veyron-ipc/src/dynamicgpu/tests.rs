//! The transfer scripts, with simulated copies of them.

use super::scripts::{contract, Report, LAUNCHER, PROXY_UNIT};
use super::*;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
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
            // The tests of `dynamicgpu run` start programs on the GPU of the
            // files, which would rightly stop these transfers.
            simulation.edit(direction, "=0000:e2:00.", "=0000:e4:00.");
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
        TransferJournal::new(self.folder.join("journal"))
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
            PciAddress::new(0, 0xe4, 0, 0),
            PciAddress::new(0, 0xe4, 0, 1),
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
    // The scripts are found above the program, which is preferred.
    assert_eq!(
        info.engines,
        [TransferEngine::Program, TransferEngine::Scripts]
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
    let packaged = Path::new(PACKAGED).is_file();
    let checkout = ["DynamicGPU", "Documents/DynamicGPU", "Projects/DynamicGPU"]
        .iter()
        .any(|folder| home.join(folder).join(script).is_file());
    if !packaged && !checkout {
        eprintln!("skipped: DynamicGPU is not installed");
        return;
    }
    let client = DynamicGpuProgram::new();
    let found = client.probe();
    assert!(found.is_usable(), "{}", found.describe());
    eprintln!("{}", found.describe());
    if packaged {
        let state = client.state();
        let program = state.program.as_ref().expect("the packaged program");
        assert_eq!(program.path, Path::new(PACKAGED));
        assert!(program.can_switch && program.can_run);
        let DynamicGpuAvailability::Connected(info) = &state.availability else {
            panic!("not connected");
        };
        assert_eq!(info.engines[0], TransferEngine::Program);
    }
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
    // The packaged program comes right after PATH, also when PATH lacks it,
    // and before any checkout.
    assert_eq!(places[1], PathBuf::from(PACKAGED));
    let none = usual_places(None, None, None);
    assert_eq!(none[0], PathBuf::from(PACKAGED));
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
    let deadline = Instant::now() + Duration::from_secs(30);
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

// ---------------------------------------- programs started with dynamicgpu run

/// A process of this test, started with or without DynamicGPU's mark.
fn spawn(script: &str, mark: Option<&str>) -> std::process::Child {
    let mut command = Command::new("sh");
    command
        .args(["-c", script])
        .env_remove("DYNAMICGPU_OFFLOAD")
        .stdin(Stdio::null());
    if let Some(gpu) = mark {
        command.env("DYNAMICGPU_OFFLOAD", gpu);
    }
    command.spawn().unwrap()
}

fn stop(mut child: std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn state_of(pid: u32) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .next()
        .map(String::from)
}

/// Runs the launcher's scan, as the user, over the real process list.
fn scan(gpu: &str) -> (String, String) {
    let output = Command::new("bash")
        .args([
            "-c",
            concat!(
                super::scripts::offload_scan!(),
                r#"offloaded "$1"; printf '%s\n%s\n' "$started" "$hidden""#
            ),
            "scan",
            gpu,
        ])
        .env_remove("DYNAMICGPU_OFFLOAD")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut lines = text.lines();
    (
        lines.next().unwrap_or_default().to_string(),
        lines.next().unwrap_or_default().to_string(),
    )
}

/// Scans until the result is as expected. While a program is being started,
/// Linux shows its environment as empty for a moment, so one scan can miss it.
fn assert_scan(gpu: &str, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut started = scan(gpu).0;
    while started != expected && Instant::now() < deadline {
        started = scan(gpu).0;
    }
    assert_eq!(started, expected);
}

#[test]
fn the_launcher_scan_finds_started_programs_but_not_zombies() {
    // An address that no other test uses, so that tests can run together. It
    // differs per run, so that a failed run cannot affect the next one.
    let domain = std::process::id() & 0xffff;
    let gpu = &format!("{domain:04x}:fa:00.0");
    // A scan reads every process of the computer, which takes seconds on a
    // busy one. So each wait has its own limit, and the programs outlive all.
    let limit = || Instant::now() + Duration::from_secs(30);
    let program = spawn("exec sleep 300", Some(gpu));
    let other_gpu = spawn("exec sleep 300", Some(&format!("{domain:04x}:fa:00.1")));
    let plain = spawn("exec sleep 300", None);
    let typed = spawn("exec env __NV_PRIME_RENDER_OFFLOAD=1 sleep 300", None);
    // A zombie: it has exited, and nobody collected it yet.
    let zombie = spawn("exit 0", Some(gpu));
    let deadline = limit();
    while state_of(zombie.id()).as_deref() != Some("Z") {
        assert!(Instant::now() < deadline, "no zombie");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_scan(gpu, &format!("sleep (PID {})", program.id()));
    stop(zombie);
    for child in [other_gpu, plain, typed] {
        stop(child);
    }

    // A program that crashed leaves its child behind, which still counts.
    let marker = std::env::temp_dir().join(format!("veyron-scan-{}", std::process::id()));
    let parent = spawn(
        &format!("sleep 300 & echo $! >{}; wait", marker.display()),
        Some(gpu),
    );
    let deadline = limit();
    let child: u32 = loop {
        if let Some(pid) = fs::read_to_string(&marker)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            break pid;
        }
        assert!(Instant::now() < deadline, "the child did not start");
        std::thread::sleep(Duration::from_millis(10));
    };
    stop(program);
    stop(parent);
    assert_scan(gpu, &format!("sleep (PID {child})"));
    let _ = Command::new("kill").arg(child.to_string()).status();
    assert_scan(gpu, "");
    let _ = fs::remove_file(marker);
}

/// Simulated scripts for a GPU that no other test uses.
fn simulation_for(bus: u8, scenario: &str) -> (Simulation, Vec<PciAddress>) {
    let simulation = Simulation::new(scenario);
    let devices = vec![PciAddress::new(0, bus, 0, 0), PciAddress::new(0, bus, 0, 1)];
    for direction in [ToGuest, ToHost] {
        simulation.edit(
            direction,
            "GPU=0000:e4:00.0",
            &format!("GPU={}", devices[0]),
        );
        simulation.edit(
            direction,
            "AUD=0000:e4:00.1",
            &format!("AUD={}", devices[1]),
        );
    }
    (simulation, devices)
}

fn transfer_of(
    simulation: &Simulation,
    direction: TransferDirection,
    devices: &[PciAddress],
) -> TransferEnd {
    assert!(simulation.program.probe().is_usable());
    let request = TransferRequest {
        operation: "test".into(),
        direction,
        devices: devices.to_vec(),
    };
    let preflight = simulation.program.preflight(&request).unwrap();
    let token = preflight.token.expect("the preflight allows it");
    let lock = simulation.journal().lock().unwrap();
    simulation
        .program
        .transfer(&request, &token, &lock, &mut |_| {})
}

#[test]
fn programs_started_on_the_gpu_stop_the_transfer_scripts() {
    let (simulation, devices) = simulation_for(0xe5, "");
    let gpu = devices[0].to_string();
    let program = spawn("exec sleep 30", Some(&gpu));
    match transfer_of(&simulation, ToGuest, &devices) {
        TransferEnd::NotStarted { detail } => {
            assert!(detail.contains("still running"), "{detail}");
            assert!(
                detail.contains(&format!("sleep (PID {})", program.id())),
                "{detail}"
            );
        }
        other => panic!("{other:?}"),
    }
    // Refused before the script ran: it left no files behind.
    assert!(!simulation.folder.join("log").exists());
    stop(program);
    assert!(matches!(
        transfer_of(&simulation, ToGuest, &devices),
        TransferEnd::Completed { .. }
    ));
    // The return is not held up by them: the GPU must always be able to come back.
    let program = spawn("exec sleep 30", Some(&gpu));
    assert!(matches!(
        transfer_of(&simulation, ToHost, &devices),
        TransferEnd::Completed { .. }
    ));
    stop(program);
}

#[test]
fn the_transfer_scripts_hold_dynamicgpu_lock() {
    let (mut simulation, devices) = simulation_for(0xe6, "");
    let state = simulation.folder.join("state");
    fs::create_dir_all(&state).unwrap();
    // dynamicgpu run, or a switch of the program, holds the lock.
    fs::write(state.join("lock"), "").unwrap();
    let running = File::open(state.join("lock")).unwrap();
    running.lock_shared().unwrap();
    match transfer_of(&simulation, ToGuest, &devices) {
        TransferEnd::NotStarted { detail } => assert!(detail.contains("busy"), "{detail}"),
        other => panic!("{other:?}"),
    }
    drop(running);

    // While the script runs, dynamicgpu run cannot take the lock.
    simulation
        .program
        .environment
        .push(("SIMULATION_DELAY".into(), "1".into()));
    let simulation = Arc::new(simulation);
    let transfer = std::thread::spawn({
        let simulation = Arc::clone(&simulation);
        let devices = devices.clone();
        move || transfer_of(&simulation, ToGuest, &devices)
    });
    let log = simulation.folder.join("log/simulated-to-vfio.log");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !fs::read_to_string(&log).is_ok_and(|text| text.contains("PRECHECKS")) {
        assert!(Instant::now() < deadline, "the script did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    let run = File::open(state.join("lock")).unwrap();
    assert!(matches!(
        run.try_lock_shared(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    assert!(matches!(
        transfer.join().unwrap(),
        TransferEnd::Completed { .. }
    ));
    // Released when the script ends.
    run.try_lock_shared().unwrap();
}
