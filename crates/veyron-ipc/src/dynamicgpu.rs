//! Client for the `dynamicgpu integration` commands.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{mpsc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::Deserialize;
use veyron_core::error::{Error, Result};
use veyron_core::gpu::journal::TransferLock;
use veyron_core::ids::PciAddress;
use veyron_core::integration::{
    DynamicGpuAvailability, DynamicGpuInfo, DynamicGpuIntegration, ObservedGpuOwner,
    OwnershipReport, PreflightCheck, PreflightResult, TransferDirection, TransferEnd,
    TransferPreflight, TransferRequest,
};

const PROTOCOL: &str = "dynamicgpu-integration";
const VERSION: u32 = 1;
const PROGRAM: &str = "dynamicgpu";
const PROGRAM_VARIABLE: &str = "VEYRON_DYNAMICGPU";
/// More than any valid answer. Protects against a program that never stops.
const OUTPUT_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Interface {
    None,
    /// Only `diagnostics`. This DynamicGPU cannot transfer anything.
    Diagnostics(PathBuf),
    Contract(PathBuf),
}

#[derive(Debug)]
struct State {
    availability: DynamicGpuAvailability,
    interface: Interface,
}

/// Runs DynamicGPU as a separate program, never as root.
#[derive(Debug)]
pub struct DynamicGpuProgram {
    /// Overrides the search in the environment.
    program: Option<PathBuf>,
    environment: Vec<(String, String)>,
    read_timeout: Duration,
    transfer_timeout: Duration,
    state: Mutex<State>,
}

impl Default for DynamicGpuProgram {
    fn default() -> Self {
        Self::new()
    }
}

impl DynamicGpuProgram {
    pub fn new() -> Self {
        Self {
            program: None,
            environment: Vec::new(),
            read_timeout: Duration::from_secs(20),
            transfer_timeout: Duration::from_secs(180),
            state: Mutex::new(State {
                availability: DynamicGpuAvailability::Unchecked,
                interface: Interface::None,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            // Some DynamicGPU commands write reports into the working folder.
            .current_dir("/")
            .envs(self.environment.iter().map(|(key, value)| (key, value)))
            // Ctrl+C in Veyron's terminal must not reach a transfer.
            .process_group(0);
        command
    }

    /// Run a command that changes nothing. It is ended if it takes too long.
    fn read(&self, program: &Path, arguments: &[String]) -> Result<(ExitStatus, String)> {
        let failed = |reason: String| Error::DynamicGpuUnavailable(reason);
        let mut child = self
            .command(program)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| failed(format!("could not run {}: {error}", program.display())))?;
        let output = child.stdout.take();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut text = Vec::new();
            if let Some(output) = output {
                let _ = output.take(OUTPUT_LIMIT).read_to_end(&mut text);
            }
            let _ = sender.send(text);
        });
        let text = receiver.recv_timeout(self.read_timeout);
        let deadline = Instant::now() + Duration::from_secs(2);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if text.is_ok() && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        match (text, status) {
            (Ok(text), Some(status)) => Ok((status, String::from_utf8_lossy(&text).into_owned())),
            _ => Err(failed(format!(
                "{} did not answer in time",
                program.display()
            ))),
        }
    }

    /// Run a contract command that answers with one JSON object.
    fn ask<T: for<'a> Deserialize<'a>>(&self, program: &Path, arguments: &[String]) -> Result<T> {
        let (status, text) = self.read(program, arguments)?;
        if !status.success() {
            return Err(Error::DynamicGpuUnavailable(format!(
                "{} ended with {status}",
                arguments.get(..2).unwrap_or(arguments).join(" ")
            )));
        }
        serde_json::from_str(&text).map_err(|error| {
            Error::DynamicGpuUnavailable(format!("the answer could not be read: {error}"))
        })
    }

    fn contract_program(&self) -> Result<PathBuf> {
        let state = self.state();
        match &state.interface {
            Interface::Contract(program) if state.availability.is_usable() => Ok(program.clone()),
            _ => Err(Error::DynamicGpuUnavailable(state.availability.describe())),
        }
    }

    fn look(&self) -> State {
        let unavailable = |interface, reason: String| State {
            availability: DynamicGpuAvailability::PresentUnconnected { reason },
            interface,
        };
        let program = match self.find_program() {
            Ok(Some(program)) => program,
            Ok(None) => {
                return State {
                    availability: DynamicGpuAvailability::Absent {
                        reason: format!(
                            "DynamicGPU is optional and was not found in PATH or {PROGRAM_VARIABLE}"
                        ),
                    },
                    interface: Interface::None,
                }
            }
            Err(reason) => return unavailable(Interface::None, reason),
        };
        let name = program.display().to_string();
        match self.ask::<Description>(&program, &["integration".into(), "describe".into()]) {
            Ok(found) if found.protocol != PROTOCOL => unavailable(
                Interface::None,
                format!("{name} speaks an unknown protocol"),
            ),
            Ok(found) if found.version != VERSION => unavailable(
                Interface::None,
                format!(
                    "DynamicGPU {} uses version {} of the interface, but this Veyron needs version {VERSION}. Update the older one.",
                    clean(&found.dynamicgpu_version),
                    found.version
                ),
            ),
            Ok(found) if !found.live_transfer => unavailable(
                Interface::Diagnostics(program),
                format!(
                    "DynamicGPU {} cannot transfer a GPU on this computer: {}",
                    clean(&found.dynamicgpu_version),
                    clean(&found.reason)
                ),
            ),
            Ok(found) => State {
                availability: DynamicGpuAvailability::Connected(DynamicGpuInfo {
                    version: clean(&found.dynamicgpu_version),
                    program: name,
                    simulated: found.simulated,
                }),
                interface: Interface::Contract(program),
            },
            Err(error) => match self.diagnostics(&program) {
                Ok(_) => unavailable(
                    Interface::Diagnostics(program),
                    format!(
                        "The DynamicGPU at {name} can inspect GPUs but has no transfer interface, so runtime switching is not available."
                    ),
                ),
                Err(_) => unavailable(
                    Interface::None,
                    format!("{name} is not a usable DynamicGPU: {error}"),
                ),
            },
        }
    }

    fn find_program(&self) -> std::result::Result<Option<PathBuf>, String> {
        let chosen = self.program.clone().or_else(|| {
            std::env::var_os(PROGRAM_VARIABLE)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        });
        let candidate = match chosen {
            Some(path) if !path.is_absolute() => {
                return Err(format!("{PROGRAM_VARIABLE} needs an absolute path"))
            }
            Some(path) if !path.exists() => return Ok(None),
            Some(path) => Some(path),
            None => std::env::var_os("PATH").and_then(|paths| {
                std::env::split_paths(&paths)
                    .filter(|folder| folder.is_absolute())
                    .map(|folder| folder.join(PROGRAM))
                    .find(|path| path.is_file())
            }),
        };
        let Some(path) = candidate.and_then(|path| path.canonicalize().ok()) else {
            return Ok(None);
        };
        let shown = path.display();
        let facts = fs::metadata(&path).map_err(|error| format!("{shown}: {error}"))?;
        let own = fs::metadata("/proc/self").map(|own| own.uid()).ok();
        if !facts.is_file() || facts.mode() & 0o111 == 0 {
            return Err(format!("{shown} is not a program"));
        }
        // Somebody else could replace what is about to control the GPU.
        if facts.mode() & 0o002 != 0 || (facts.uid() != 0 && Some(facts.uid()) != own) {
            return Err(format!(
                "{shown} can be changed by other users, so Veyron does not run it"
            ));
        }
        Ok(Some(path))
    }

    fn diagnostics(&self, program: &Path) -> Result<Diagnostics> {
        self.ask(
            program,
            &["diagnostics".into(), "--format".into(), "json".into()],
        )
    }
}

impl DynamicGpuIntegration for DynamicGpuProgram {
    fn availability(&self) -> DynamicGpuAvailability {
        self.state().availability.clone()
    }

    fn probe(&self) -> DynamicGpuAvailability {
        let found = self.look();
        let availability = found.availability.clone();
        *self.state() = found;
        availability
    }

    fn ownership(&self, devices: &[PciAddress]) -> Result<OwnershipReport> {
        let interface = self.state().interface.clone();
        match interface {
            Interface::None => Err(Error::DynamicGpuUnavailable(self.availability().describe())),
            Interface::Contract(program) => {
                let status: Status = self.ask(&program, &arguments("status", None, devices))?;
                Ok(OwnershipReport {
                    owner: owner(&status.owner),
                    detail: clean(&status.detail),
                })
            }
            Interface::Diagnostics(program) => {
                let report = self.diagnostics(&program)?;
                let target = report
                    .gpu_targets
                    .into_iter()
                    .find(|target| {
                        PciAddress::parse(&target.address)
                            .is_ok_and(|address| devices.contains(&address))
                    })
                    .ok_or_else(|| Error::NotFound("DynamicGPU does not list this GPU".into()))?;
                Ok(OwnershipReport {
                    owner: match target.owner.as_str() {
                        "host_nvidia" | "host_nouveau" => ObservedGpuOwner::Host,
                        "vfio" => ObservedGpuOwner::Guest,
                        _ => ObservedGpuOwner::Unknown,
                    },
                    detail: format!(
                        "driver {}",
                        clean(target.driver.as_deref().unwrap_or("none"))
                    ),
                })
            }
        }
    }

    fn preflight(&self, request: &TransferRequest) -> Result<TransferPreflight> {
        let program = self.contract_program()?;
        let answer: Preflight = self.ask(
            &program,
            &arguments("preflight", Some(request.direction), &request.devices),
        )?;
        let checks: Vec<PreflightCheck> = answer
            .checks
            .into_iter()
            .map(|check| PreflightCheck {
                title: clean(&check.title),
                result: match check.result.as_str() {
                    "passed" => PreflightResult::Passed,
                    "warning" => PreflightResult::Warning,
                    // An unknown result is no permission.
                    _ => PreflightResult::Failed,
                },
                detail: clean(&check.detail),
            })
            .collect();
        let allowed = answer.passed
            && checks
                .iter()
                .all(|check| check.result != PreflightResult::Failed);
        Ok(TransferPreflight {
            checks,
            token: answer
                .token
                .filter(|token| allowed && !token.is_empty() && !token.contains('\0')),
        })
    }

    fn transfer(
        &self,
        request: &TransferRequest,
        token: &str,
        lock: &TransferLock,
        progress: &mut dyn FnMut(String),
    ) -> TransferEnd {
        let not_started = |detail: String| TransferEnd::NotStarted { detail };
        let program = match self.contract_program() {
            Ok(program) => program,
            Err(error) => return not_started(error.to_string()),
        };
        // Files, not pipes: DynamicGPU must be able to finish without Veyron.
        // Standard input carries the lock, so it stays taken until then.
        let files = || -> std::io::Result<(File, File, File)> {
            let output = File::create(lock.output_path())?;
            Ok((lock.share()?, output, File::open(lock.output_path())?))
        };
        let (held, output, mut reader) = match files() {
            Ok(files) => files,
            Err(error) => return not_started(format!("the output file failed: {error}")),
        };
        let mut arguments = arguments("transfer", Some(request.direction), &request.devices);
        arguments.extend([
            "--token".into(),
            token.into(),
            "--operation".into(),
            request.operation.clone(),
        ]);
        let mut child = match self
            .command(&program)
            .args(&arguments)
            .stdin(Stdio::from(held))
            .stdout(Stdio::from(output))
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => return not_started(format!("DynamicGPU could not be run: {error}")),
        };
        let deadline = Instant::now() + self.transfer_timeout;
        let mut lines = Lines::default();
        let status = loop {
            // Ask first, so that output written before the end is not missed.
            let status = child.try_wait();
            lines.read(&mut reader, progress);
            match status {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => {
                    // Never end it. Interrupting a driver change can block the
                    // kernel. The thread only collects the finished process.
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    return TransferEnd::StillRunning {
                        detail: format!(
                            "no result after {} seconds",
                            self.transfer_timeout.as_secs()
                        ),
                    };
                }
            }
        };
        judge(lines.result, status, request.direction)
    }
}

/// Only a complete and consistent report counts as a success.
fn judge(
    result: Option<TransferResult>,
    status: ExitStatus,
    direction: TransferDirection,
) -> TransferEnd {
    let Some(result) = result else {
        return TransferEnd::Unknown {
            detail: format!("DynamicGPU ended without a result ({status})"),
        };
    };
    let detail = clean(&result.detail);
    match result.outcome.as_str() {
        "completed" if !status.success() => TransferEnd::Unknown {
            detail: format!("DynamicGPU reported success but ended with {status}"),
        },
        "completed" if owner(&result.owner) != direction.owner() => TransferEnd::Unknown {
            detail: format!(
                "DynamicGPU reported success, but for the owner {}",
                clean(&result.owner)
            ),
        },
        "completed" if !result.usable => TransferEnd::Unknown {
            detail: format!("the GPU moved but could not be verified as usable: {detail}"),
        },
        "completed" => TransferEnd::Completed { detail },
        "rolled_back" if result.usable => TransferEnd::RolledBack { detail },
        "rolled_back" => TransferEnd::Unknown {
            detail: format!("the transfer was undone, but the GPU is not usable: {detail}"),
        },
        _ => TransferEnd::Unknown { detail },
    }
}

/// Collects the JSON lines of a running transfer.
#[derive(Default)]
struct Lines {
    position: u64,
    pending: Vec<u8>,
    result: Option<TransferResult>,
}

impl Lines {
    fn read(&mut self, file: &mut File, progress: &mut dyn FnMut(String)) {
        let left = OUTPUT_LIMIT.saturating_sub(self.position);
        if left == 0 || file.seek(SeekFrom::Start(self.position)).is_err() {
            return;
        }
        let mut new = Vec::new();
        let Ok(count) = file.take(left).read_to_end(&mut new) else {
            return;
        };
        self.position += count as u64;
        self.pending.extend(new);
        while let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            match serde_json::from_slice::<Event>(&line) {
                Ok(Event::Progress { step }) => progress(clean(&step)),
                Ok(Event::Result(result)) => self.result = Some(result),
                Ok(Event::Other) | Err(_) => {}
            }
        }
    }
}

fn arguments(
    command: &str,
    direction: Option<TransferDirection>,
    devices: &[PciAddress],
) -> Vec<String> {
    let mut arguments = vec!["integration".to_string(), command.into()];
    if let Some(direction) = direction {
        arguments.push("--to".into());
        arguments.push(
            match direction {
                TransferDirection::ToGuest => "guest",
                TransferDirection::ToHost => "host",
            }
            .into(),
        );
    }
    for device in devices {
        arguments.push("--device".into());
        arguments.push(device.to_string());
    }
    arguments
}

fn owner(text: &str) -> ObservedGpuOwner {
    match text {
        "host" => ObservedGpuOwner::Host,
        "guest" => ObservedGpuOwner::Guest,
        "transitioning" => ObservedGpuOwner::Transitioning,
        _ => ObservedGpuOwner::Unknown,
    }
}

/// Text from another program, safe to show in one line.
fn clean(text: &str) -> String {
    let text: String = text
        .chars()
        .map(|letter| if letter.is_control() { ' ' } else { letter })
        .take(400)
        .collect();
    text.trim().trim_end_matches('.').to_string()
}

#[derive(Deserialize)]
struct Description {
    protocol: String,
    version: u32,
    dynamicgpu_version: String,
    live_transfer: bool,
    #[serde(default)]
    reason: String,
    simulated: bool,
}

#[derive(Deserialize)]
struct Status {
    owner: String,
    #[serde(default)]
    detail: String,
}

#[derive(Deserialize)]
struct Preflight {
    passed: bool,
    token: Option<String>,
    checks: Vec<Check>,
}

#[derive(Deserialize)]
struct Check {
    title: String,
    result: String,
    #[serde(default)]
    detail: String,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Progress {
        step: String,
    },
    Result(TransferResult),
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct TransferResult {
    outcome: String,
    owner: String,
    usable: bool,
    #[serde(default)]
    detail: String,
}

/// The part of `diagnostics --format json` that shows the owner.
#[derive(Deserialize)]
struct Diagnostics {
    gpu_targets: Vec<DiagnosticTarget>,
}

#[derive(Deserialize)]
struct DiagnosticTarget {
    address: String,
    driver: Option<String>,
    owner: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use veyron_core::gpu::journal::TransferJournal;

    fn simulated(scenario: &str) -> DynamicGpuProgram {
        DynamicGpuProgram {
            program: Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("simulation/dynamicgpu")),
            environment: vec![
                ("SIMULATION".into(), scenario.into()),
                // Never follow a folder from the environment of the tests.
                ("VEYRON_GPU_TEST_ROOT".into(), String::new()),
            ],
            read_timeout: Duration::from_secs(5),
            ..DynamicGpuProgram::new()
        }
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            Self(std::env::temp_dir().join(format!(
                "veyron-ipc-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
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

    fn transfer(scenario: &str) -> (TransferEnd, Vec<String>) {
        let program = simulated(scenario);
        assert!(program.probe().is_usable());
        let folder = Folder::new();
        let lock = TransferJournal::new(&folder.0).lock().unwrap();
        let mut steps = Vec::new();
        let end = program.transfer(
            &request(TransferDirection::ToGuest),
            "simulated-guest",
            &lock,
            &mut |step| steps.push(step),
        );
        (end, steps)
    }

    #[test]
    fn a_missing_program_is_absent() {
        let program = DynamicGpuProgram {
            program: Some("/nonexistent/dynamicgpu".into()),
            ..DynamicGpuProgram::new()
        };
        assert_eq!(program.availability(), DynamicGpuAvailability::Unchecked);
        assert!(matches!(
            program.probe(),
            DynamicGpuAvailability::Absent { .. }
        ));
        assert!(program
            .preflight(&request(TransferDirection::ToGuest))
            .is_err());
    }

    #[test]
    fn todays_dynamicgpu_is_read_only() {
        let program = simulated("legacy");
        let found = program.probe();
        assert!(!found.is_usable());
        assert!(found.describe().contains("no transfer interface"));
        let report = program
            .ownership(&request(TransferDirection::ToGuest).devices)
            .unwrap();
        assert_eq!(report.owner, ObservedGpuOwner::Host);
        assert!(program
            .preflight(&request(TransferDirection::ToGuest))
            .is_err());
        // Even a caller that ignores the preflight starts nothing.
        let folder = Folder::new();
        let lock = TransferJournal::new(&folder.0).lock().unwrap();
        let end = program.transfer(
            &request(TransferDirection::ToGuest),
            "t",
            &lock,
            &mut |_| {},
        );
        assert!(matches!(end, TransferEnd::NotStarted { .. }));
        assert!(!lock.output_path().exists());
    }

    #[test]
    fn unusable_versions_and_programs_are_explained() {
        for (scenario, expected) in [
            ("newer", "version 2"),
            ("unsupported", "cannot release this GPU"),
            ("garbage", "not a usable DynamicGPU"),
        ] {
            let found = simulated(scenario).probe();
            assert!(!found.is_usable());
            assert!(found.describe().contains(expected), "{}", found.describe());
        }
        let slow = DynamicGpuProgram {
            read_timeout: Duration::from_millis(200),
            ..simulated("hang-reads")
        };
        assert!(slow.probe().describe().contains("did not answer"));
    }

    #[test]
    fn a_program_that_others_can_change_is_not_run() {
        let folder = Folder::new();
        fs::create_dir_all(&folder.0).unwrap();
        let path = folder.0.join("dynamicgpu");
        fs::write(&path, "#!/bin/sh\ntouch ran\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
        let program = DynamicGpuProgram {
            program: Some(path),
            ..DynamicGpuProgram::new()
        };
        assert!(program.probe().describe().contains("other users"));
    }

    #[test]
    fn preflight_needs_a_consistent_permission() {
        let token = |scenario: &str| {
            let program = simulated(scenario);
            program.probe();
            program.preflight(&request(TransferDirection::ToGuest))
        };
        assert_eq!(token("").unwrap().token.as_deref(), Some("simulated-guest"));
        assert_eq!(token("preflight-fails").unwrap().token, None);
        assert_eq!(token("preflight-contradicts").unwrap().token, None);
        assert!(token("preflight-crashes").is_err());
    }

    #[test]
    fn a_transfer_reports_progress_and_its_end() {
        let (end, steps) = transfer("");
        assert!(matches!(end, TransferEnd::Completed { .. }));
        assert_eq!(steps, ["Releasing the GPU", "Binding the new driver"]);
        assert!(matches!(
            transfer("rolls-back").0,
            TransferEnd::RolledBack { .. }
        ));
        for scenario in [
            "rollback-fails",
            "crashes",
            "silent",
            "unusable",
            "wrong-exit",
        ] {
            let (end, _) = transfer(scenario);
            assert!(
                matches!(end, TransferEnd::Unknown { .. }),
                "{scenario}: {end:?}"
            );
        }
    }

    #[test]
    fn a_slow_transfer_is_never_ended_and_keeps_the_lock() {
        let mut program = simulated("");
        program.transfer_timeout = Duration::from_millis(150);
        program
            .environment
            .push(("SIMULATION_DELAY".into(), "1.5".into()));
        program.probe();
        let folder = Folder::new();
        let journal = TransferJournal::new(&folder.0);
        let lock = journal.lock().unwrap();
        let output = lock.output_path().to_path_buf();
        let end = program.transfer(
            &request(TransferDirection::ToGuest),
            "simulated-guest",
            &lock,
            &mut |_| {},
        );
        assert!(matches!(end, TransferEnd::StillRunning { .. }));
        // As if Veyron had ended: only the process holds the lock now.
        drop(lock);
        assert!(journal.is_locked().unwrap());
        assert!(journal.lock().is_err());
        let deadline = Instant::now() + Duration::from_secs(10);
        while journal.is_locked().unwrap() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(fs::read_to_string(output).unwrap().contains("completed"));
    }
}
