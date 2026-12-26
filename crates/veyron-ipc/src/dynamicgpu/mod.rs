//! Client for DynamicGPU.
//!
//! DynamicGPU works in five steps: detect, select, check, run, confirm. Veyron
//! asks the `dynamicgpu` program for the first three with its read-only
//! commands `discover`, `check`, and `status` (all with `--json`). It then runs
//! one switch as root, and confirms the result with DynamicGPU's answer and
//! saved record, and with its own look at the drivers. The terminal menu and
//! the interactive commands of DynamicGPU are never used.
//!
//! Two engines can run the switch:
//!
//! - the `dynamicgpu` program, which the Veyron package installs. Veyron uses
//!   its interface for programs (`--json --authorize`), which never asks and
//!   answers in JSON. It moves NVIDIA GPUs; AMD and Intel are not supported.
//! - the older transfer scripts in `reports/r0` of a DynamicGPU checkout. They
//!   work only on the one computer that they name.
//!
//! The program is preferred. The scripts are used only where no program can
//! switch, or to return a GPU that they moved: a GPU returns with the engine
//! that moved it.
//!
//! The program's `run` command also starts single programs on the primary GPU
//! while Linux has it (`run.rs`). Programs started that way block a transfer
//! to the virtual machine: DynamicGPU's own switch refuses while they run, and
//! the launcher of the transfer scripts checks for them under DynamicGPU's
//! lock, because the scripts themselves do not know them.

mod program;
mod run;
mod scripts;

use std::ffi::{OsStr, OsString};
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
    DynamicGpuAvailability, DynamicGpuInfo, DynamicGpuIntegration, DynamicGpuSelection,
    OffloadAvailability, OffloadEnd, OffloadRequest, OffloadStarted, OwnershipReport,
    PreflightCheck, PreflightResult, TransferDirection, TransferEnd, TransferEngine,
    TransferPreflight, TransferRequest,
};

use program::{Position, Program};
use scripts::Scripts;

const PROGRAM: &str = "dynamicgpu";
/// Where DynamicGPU keeps its roles, its record, and its lock.
const DYNAMICGPU_STATE: &str = "/var/lib/dynamicgpu";
/// The name of its source folder.
const FOLDER: &str = "DynamicGPU";
/// Ends every message about a DynamicGPU that cannot be found.
const FIX: &str = "To fix this, open Preferences > GPU and choose the DynamicGPU folder, or let Veyron search for it. The Veyron package installs DynamicGPU as /usr/bin/dynamicgpu";
/// Where the Veyron package, and DynamicGPU's own package, install the
/// program. Searched even when `PATH` does not contain it.
pub(super) const PACKAGED: &str = "/usr/bin/dynamicgpu";
/// Marks a test copy. It runs without root and never touches hardware.
const SIMULATED: &str = "SIMULATED";
/// More than any valid answer. Protects against a program that never stops.
const OUTPUT_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Debug)]
struct State {
    availability: DynamicGpuAvailability,
    scripts: Option<Scripts>,
    /// The `dynamicgpu` program, in any build.
    program: Option<Program>,
    selection: Option<DynamicGpuSelection>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            availability: DynamicGpuAvailability::Unchecked,
            scripts: None,
            program: None,
            selection: None,
        }
    }
}

/// Runs DynamicGPU as a separate program.
#[derive(Debug)]
pub struct DynamicGpuProgram {
    /// Chosen by the user. Without it Veyron searches.
    location: Mutex<Option<PathBuf>>,
    environment: Vec<(String, String)>,
    read_timeout: Duration,
    transfer_timeout: Duration,
    /// How long `dynamicgpu run` may check before its program starts.
    run_timeout: Duration,
    /// Where started programs write their output. Without it, nowhere.
    output_folder: Option<PathBuf>,
    /// DynamicGPU's state folder, with the lock that its switches and its
    /// `run` take. The transfer scripts take it as well.
    state_folder: PathBuf,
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
            location: Mutex::default(),
            environment: Vec::new(),
            read_timeout: Duration::from_secs(20),
            transfer_timeout: Duration::from_secs(240),
            run_timeout: Duration::from_secs(15),
            output_folder: None,
            state_folder: PathBuf::from(DYNAMICGPU_STATE),
            state: Mutex::default(),
        }
    }

    /// Keep the output of started programs in `folder`, one file per program.
    pub fn with_output_folder(mut self, folder: Option<PathBuf>) -> Self {
        self.output_folder = folder;
        self
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn location(&self) -> MutexGuard<'_, Option<PathBuf>> {
        self.location.lock().unwrap_or_else(PoisonError::into_inner)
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
    fn read<S: AsRef<OsStr>>(
        &self,
        program: &Path,
        arguments: &[S],
    ) -> Result<(ExitStatus, String)> {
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

    /// Run a command that answers with one JSON object.
    fn ask<T: for<'a> Deserialize<'a>>(&self, program: &Path, arguments: &[&str]) -> Result<T> {
        let (status, text) = self.read(program, arguments)?;
        if !status.success() {
            return Err(Error::DynamicGpuUnavailable(format!(
                "{PROGRAM} {} ended with {status}",
                arguments.join(" ")
            )));
        }
        serde_json::from_str(&text).map_err(|error| {
            Error::DynamicGpuUnavailable(format!(
                "the answer to {PROGRAM} {} could not be read: {error}. This Veyron does not know this DynamicGPU",
                arguments.join(" ")
            ))
        })
    }

    fn hash(&self, path: &Path) -> Result<String> {
        let (status, text) = self.read(
            Path::new("/usr/bin/sha256sum"),
            &["--".into(), path.display().to_string()],
        )?;
        text.split_whitespace()
            .next()
            .filter(|sum| status.success() && sum.len() == 64)
            .map(str::to_string)
            .ok_or_else(|| {
                Error::DynamicGpuUnavailable(format!("{} could not be read", path.display()))
            })
    }

    /// Where to look: the chosen place alone, or the usual places.
    fn places(&self) -> std::result::Result<(Vec<PathBuf>, Option<PathBuf>), String> {
        let configured = self.location().clone();
        let places = match &configured {
            Some(place) if !place.is_absolute() => {
                return Err(format!(
                    "The configured DynamicGPU folder \"{}\" is not an absolute path. {FIX}",
                    place.display()
                ))
            }
            Some(place) => match place.canonicalize() {
                Ok(place) => vec![place],
                Err(error) => {
                    return Err(format!(
                        "The configured DynamicGPU folder {} cannot be opened: {error}. {FIX}",
                        place.display()
                    ))
                }
            },
            None => usual_places(
                std::env::var_os("PATH"),
                std::env::var_os("HOME").map(PathBuf::from),
                std::env::current_exe().ok(),
            )
            .into_iter()
            .filter_map(|place| place.canonicalize().ok())
            .collect(),
        };
        Ok((places, configured))
    }

    fn look(&self) -> State {
        let (places, configured) = match self.places() {
            Ok(found) => found,
            Err(reason) => {
                return State {
                    availability: DynamicGpuAvailability::PresentUnconnected { reason },
                    ..State::default()
                }
            }
        };
        let (scripts, mut problem) = scripts::find(&places);
        let (mut program, mut selection) = (None, None);
        match self.find_program(&places, scripts.as_ref().map(|s| s.simulated)) {
            Ok(Some(found)) => match self.select(&found) {
                Ok(chosen) => (program, selection) = (Some(found), Some(chosen)),
                // The scripts do not need the program.
                Err(error) => {
                    problem = problem.or(Some(format!(
                        "{} cannot be used: {error}",
                        found.describe()
                    )))
                }
            },
            Ok(None) => {}
            Err(reason) => problem = problem.or(Some(reason)),
        }
        let availability = availability(
            scripts.as_ref(),
            program.as_ref(),
            selection.as_ref(),
            problem,
            configured.as_deref(),
        );
        State {
            availability,
            scripts,
            program,
            selection,
        }
    }

    /// The engine for a transfer, and why there is none.
    fn engine(
        &self,
        scripts: Option<&Scripts>,
        program: Option<&Program>,
        moves: &[PciAddress],
        request: &TransferRequest,
    ) -> std::result::Result<TransferEngine, String> {
        let covered =
            scripts.is_some_and(|scripts| same_devices(&scripts.devices(), &request.devices));
        let switching = program.filter(|program| program.can_switch);
        // DynamicGPU's own record shows whether its program moved the GPU, or
        // left a switch unfinished. Then the GPU is the program's in both
        // directions: its state explains what to do, and the scripts must
        // never touch the GPU.
        let status = program.map(|program| self.status(program)).transpose()?;
        let held_by_program = status.as_ref().is_some_and(|status| {
            matches!(
                status.recorded,
                Some(
                    Position::Vm
                        | Position::Moving
                        | Position::NeedsAttention
                        | Position::RebootRequired
                )
            )
        });
        // Its record says "host" both after its own return and while the
        // scripts have the GPU. The drivers tell these apart.
        let with_linux = status
            .as_ref()
            .is_some_and(|status| status.is_with_linux(&request.devices));
        let only_the_program = "The dynamicgpu program moved this GPU or did not finish a switch, and this build of it cannot return or recover it. Install DynamicGPU 0.1.0 or newer (dynamicgpu status explains the state), or restart the computer.";
        match request.direction {
            _ if held_by_program => match switching {
                Some(_) => Ok(TransferEngine::Program),
                None => Err(only_the_program.into()),
            },
            // Scripts for a GPU that the program does not move still work.
            TransferDirection::ToGuest
                if switching.is_some() && (!covered || same_devices(moves, &request.devices)) =>
            {
                Ok(TransferEngine::Program)
            }
            TransferDirection::ToGuest if covered => Ok(TransferEngine::Scripts),
            TransferDirection::ToHost if with_linux => {
                Err("Linux already has every part of this GPU, so there is nothing to return.".into())
            }
            TransferDirection::ToHost if covered => Ok(TransferEngine::Scripts),
            TransferDirection::ToHost => Err("DynamicGPU did not move this GPU since the computer started, so it does not return it. Restart the computer to give the GPU back to the host.".into()),
            TransferDirection::ToGuest => Err(match program {
                Some(program) => format!(
                    "{} can check this computer but not move a GPU; install DynamicGPU 0.1.0 or newer{}",
                    program.describe(),
                    match scripts {
                        Some(scripts) => format!(
                            ", and its transfer scripts are made for {}",
                            list(&scripts.devices())
                        ),
                        None => String::new(),
                    }
                ),
                None => "DynamicGPU's transfer scripts are made for another GPU".into(),
            }),
        }
    }
}

/// What DynamicGPU can do for Veyron.
fn availability(
    scripts: Option<&Scripts>,
    program: Option<&Program>,
    selection: Option<&DynamicGpuSelection>,
    problem: Option<String>,
    configured: Option<&Path>,
) -> DynamicGpuAvailability {
    let switching = program
        .zip(selection)
        .filter(|(program, selection)| program.can_switch && !selection.primary_devices.is_empty());
    let mut engines = Vec::new();
    let mut devices = Vec::new();
    if let Some((_, selection)) = switching {
        engines.push(TransferEngine::Program);
        devices.extend(selection.primary_devices.iter().cloned());
    }
    if let Some(scripts) = scripts {
        engines.push(TransferEngine::Scripts);
        for device in scripts.devices() {
            if !devices.contains(&device) {
                devices.push(device);
            }
        }
    }
    if !engines.is_empty() {
        return DynamicGpuAvailability::Connected(DynamicGpuInfo {
            version: program
                .map(|program| program.version.clone())
                .or_else(|| scripts.map(|scripts| scripts.version.clone()))
                .unwrap_or_else(|| "unknown".into()),
            program: switching
                .map(|(program, _)| program.path.display().to_string())
                .or_else(|| scripts.map(|scripts| scripts.root.display().to_string()))
                .unwrap_or_default(),
            devices,
            simulated: scripts.is_some_and(|scripts| scripts.simulated)
                || program.is_some_and(|program| program.simulated),
            engines,
        });
    }
    let reason = match (program, selection, problem, configured) {
        (Some(program), Some(selection), problem, _) => format!(
            "{} can check this computer but not move a GPU. {}{}",
            program.describe(),
            if program.can_switch {
                format!(
                    "It has no primary GPU to move ({}).",
                    selection.status.label()
                )
            } else {
                "Moving a GPU needs DynamicGPU 0.1.0 or newer, which the Veyron package installs as /usr/bin/dynamicgpu.".into()
            },
            problem.map_or_else(String::new, |problem| format!(" Its transfer scripts: {problem}"))
        ),
        (_, _, Some(problem), _) => format!("{problem}. {FIX}"),
        (_, _, None, Some(place)) => format!(
            "{} does not contain DynamicGPU: neither its {PROGRAM} program nor its transfer scripts were found. {FIX}",
            place.display()
        ),
        (_, _, None, None) => {
            return DynamicGpuAvailability::Absent {
                reason: format!(
                    "DynamicGPU was not found, so no GPU can be moved while the computer runs. Virtual machines without a switched GPU work as usual. {FIX}"
                ),
            }
        }
    };
    DynamicGpuAvailability::PresentUnconnected { reason }
}

/// Where DynamicGPU usually is, in this order: its program in `PATH`, the
/// packaged program, a checkout next to a folder that contains Veyron or in
/// the home folder, or a system folder. The first program found is used,
/// unless a later one can switch and it cannot.
fn usual_places(
    path: Option<OsString>,
    home: Option<PathBuf>,
    veyron: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut places: Vec<PathBuf> = path
        .iter()
        .flat_map(std::env::split_paths)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(PROGRAM))
        .filter(|path| path.is_file())
        .collect();
    places.push(PathBuf::from(PACKAGED));
    places.extend(
        veyron
            .iter()
            .flat_map(|program| program.ancestors().skip(1))
            .map(|folder| folder.join(FOLDER)),
    );
    places.extend(home.iter().flat_map(|home| {
        [
            "DynamicGPU",
            "Documents/DynamicGPU",
            "Projects/DynamicGPU",
            ".local/share/dynamicgpu",
        ]
        .map(|folder| home.join(folder))
    }));
    places.extend(
        [
            "/opt/dynamicgpu",
            "/opt/DynamicGPU",
            "/usr/local/share/dynamicgpu",
            "/usr/share/dynamicgpu",
            "/usr/lib/dynamicgpu",
        ]
        .map(PathBuf::from),
    );
    places
}

/// Nobody else may replace what is about to control the GPU.
fn require_trusted(path: &Path) -> std::result::Result<(), String> {
    let shown = path.display();
    let facts = fs::metadata(path).map_err(|error| format!("{shown}: {error}"))?;
    let own = fs::metadata("/proc/self").map(|own| own.uid()).ok();
    if !facts.is_file() || facts.mode() & 0o111 == 0 {
        return Err(format!("{shown} is not a program"));
    }
    if facts.mode() & 0o002 != 0 || (facts.uid() != 0 && Some(facts.uid()) != own) {
        return Err(format!(
            "{shown} can be changed by other users, so Veyron does not run it"
        ));
    }
    Ok(())
}

/// A test copy marks its folder, or a folder up to three levels above.
fn is_simulated(path: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .take(3)
        .any(|folder| folder.join(SIMULATED).is_file())
}

impl DynamicGpuIntegration for DynamicGpuProgram {
    fn set_location(&self, location: Option<PathBuf>) {
        *self.location() = location;
    }

    fn availability(&self) -> DynamicGpuAvailability {
        self.state().availability.clone()
    }

    fn probe(&self) -> DynamicGpuAvailability {
        let found = self.look();
        let availability = found.availability.clone();
        *self.state() = found;
        availability
    }

    fn selection(&self) -> Option<DynamicGpuSelection> {
        self.state().selection.clone()
    }

    fn ownership(&self, devices: &[PciAddress]) -> Result<OwnershipReport> {
        let program = self.state().program.clone().ok_or_else(|| {
            Error::DynamicGpuUnavailable("the dynamicgpu program was not found".into())
        })?;
        program::ownership(
            &self
                .status(&program)
                .map_err(Error::DynamicGpuUnavailable)?,
            devices,
        )
    }

    fn releases(&self, devices: &[PciAddress]) -> Vec<u32> {
        // The transfer scripts expect every program to be closed.
        let program = self
            .state()
            .program
            .clone()
            .filter(|program| program.can_switch);
        program
            .and_then(|program| self.status(&program).ok())
            .map(|status| status.releases(devices))
            .unwrap_or_default()
    }

    fn preflight(&self, request: &TransferRequest) -> Result<TransferPreflight> {
        let state = self.state();
        if !state.availability.is_usable() {
            return Err(Error::DynamicGpuUnavailable(state.availability.describe()));
        }
        let (scripts, program) = (state.scripts.clone(), state.program.clone());
        let moves = state
            .selection
            .as_ref()
            .map(|selection| selection.primary_devices.clone())
            .unwrap_or_default();
        // Asking DynamicGPU takes time, and the window reads the state meanwhile.
        drop(state);
        let engine = self.engine(scripts.as_ref(), program.as_ref(), &moves, request);
        match engine {
            Err(reason) => Ok(TransferPreflight {
                checks: vec![PreflightCheck {
                    title: "Engine".into(),
                    result: PreflightResult::Failed,
                    detail: reason,
                }],
                token: None,
            }),
            Ok(TransferEngine::Scripts) => {
                let scripts = scripts.expect("the engine needs the scripts");
                let mut preflight = self.preflight_scripts(&scripts, request)?;
                if let Some(program) = &program {
                    self.add_program_state(program, &mut preflight);
                }
                Ok(preflight)
            }
            Ok(TransferEngine::Program) => {
                self.preflight_program(&program.expect("the engine needs the program"), request)
            }
        }
    }

    fn offload(&self) -> OffloadAvailability {
        run::availability(&self.state())
    }

    fn start_program(
        &self,
        request: &OffloadRequest,
        ended: Box<dyn FnOnce(OffloadEnd) + Send>,
    ) -> Result<OffloadStarted> {
        let (program, available) = {
            let state = self.state();
            (state.program.clone(), run::availability(&state))
        };
        match program.filter(|program| program.can_run) {
            Some(program) => self.run_program(&program, request, ended),
            None => Err(Error::OffloadRefused(available.describe())),
        }
    }

    fn transfer(
        &self,
        request: &TransferRequest,
        token: &str,
        lock: &TransferLock,
        progress: &mut dyn FnMut(String),
    ) -> TransferEnd {
        let not_started = |detail: String| TransferEnd::NotStarted { detail };
        let (scripts, program) = {
            let state = self.state();
            (state.scripts.clone(), state.program.clone())
        };
        if let Some(token) = token.strip_prefix(scripts::TOKEN) {
            match scripts {
                Some(scripts) => self.transfer_scripts(&scripts, request, token, lock, progress),
                None => not_started("DynamicGPU's transfer scripts are gone".into()),
            }
        } else if let Some(token) = token.strip_prefix(program::TOKEN) {
            match program.filter(|program| program.can_switch) {
                Some(program) => self.transfer_program(&program, request, token, lock, progress),
                None => not_started("the dynamicgpu program that was reviewed is gone".into()),
            }
        } else {
            not_started("the review is not valid".into())
        }
    }
}

/// Reads what a transfer prints, line by line, while it runs.
trait Output {
    fn line(&mut self, line: &str, progress: &mut dyn FnMut(String));
    /// The transfer has begun to talk, so the password has been given.
    fn started(&self) -> bool;
}

/// What a transfer printed so far, as far as it was read.
#[derive(Debug, Default)]
struct Follower {
    position: u64,
    pending: Vec<u8>,
}

impl Follower {
    fn read(&mut self, file: &mut File, output: &mut dyn Output, progress: &mut dyn FnMut(String)) {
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
            output.line(String::from_utf8_lossy(&line).trim_end(), progress);
        }
    }
}

impl DynamicGpuProgram {
    /// Run a launcher as root and follow what it prints.
    ///
    /// The output goes to files, not pipes: DynamicGPU must be able to finish
    /// without Veyron. Standard input carries the lock, so it stays taken until
    /// then. Returns the exit status, or how the transfer ended without one.
    fn launch(
        &self,
        simulated: bool,
        launcher: &str,
        arguments: &[OsString],
        lock: &TransferLock,
        output: &mut dyn Output,
        progress: &mut dyn FnMut(String),
    ) -> std::result::Result<ExitStatus, TransferEnd> {
        let not_started = |detail: String| TransferEnd::NotStarted { detail };
        let files = || -> std::io::Result<(File, File, File, File)> {
            let output = File::create(lock.output_path())?;
            let errors = output.try_clone()?;
            let reader = File::open(lock.output_path())?;
            Ok((lock.share()?, output, errors, reader))
        };
        let (held, written, errors, mut reader) = match files() {
            Ok(files) => files,
            Err(error) => return Err(not_started(format!("the output file failed: {error}"))),
        };
        let mut command = if simulated {
            self.command(Path::new("/usr/bin/bash"))
        } else {
            let mut command = self.command(Path::new("/usr/bin/pkexec"));
            command.args(["--disable-internal-agent", "/usr/bin/bash"]);
            command
        };
        command
            .args(["-c", launcher, "veyron-transfer"])
            .args(arguments)
            .stdin(Stdio::from(held))
            .stdout(Stdio::from(written))
            .stderr(Stdio::from(errors));
        if !simulated {
            progress("Waiting for your authorization".into());
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return Err(not_started(format!("DynamicGPU could not be run: {error}"))),
        };
        let mut follower = Follower::default();
        // The time for the password does not count.
        let mut deadline = None;
        loop {
            // Ask first, so that output written before the end is not missed.
            let status = child.try_wait();
            follower.read(&mut reader, output, progress);
            if deadline.is_none() && output.started() {
                deadline = Some(Instant::now() + self.transfer_timeout);
            }
            match status {
                Ok(Some(status)) => return Ok(status),
                Ok(None) if deadline.is_none_or(|deadline| Instant::now() < deadline) => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => {
                    // Never end it. Interrupting a driver change can block the
                    // kernel. The thread only collects the finished process.
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    return Err(TransferEnd::StillRunning {
                        detail: format!(
                            "no result after {} seconds",
                            self.transfer_timeout.as_secs()
                        ),
                    });
                }
            }
        }
    }
}

fn same_devices(one: &[PciAddress], other: &[PciAddress]) -> bool {
    one.len() == other.len() && one.iter().all(|device| other.contains(device))
}

fn list(devices: &[PciAddress]) -> String {
    devices
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" and ")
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

#[cfg(test)]
mod tests;

#[cfg(test)]
mod program_tests;
