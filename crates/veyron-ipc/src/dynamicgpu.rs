//! Client for DynamicGPU.
//!
//! The scripts in `reports/r0` of DynamicGPU move the GPU between the host and
//! `vfio-pci`. They contain every check, the recovery, and the verification.
//! Veyron runs them unchanged and as root, and reads the milestones that they
//! print. The `dynamicgpu` program itself only inspects the hardware.

use std::ffi::OsString;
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

const PROGRAM: &str = "dynamicgpu";
/// The name of its source folder.
const FOLDER: &str = "DynamicGPU";
/// Ends every message about a DynamicGPU that cannot be used.
const FIX: &str = "To fix this, open Preferences > GPU and choose the DynamicGPU folder, or let Veyron search for it";
/// Marks the test scripts. They run without root and never touch hardware.
const SIMULATED: &str = "SIMULATED";
/// The virtual machine of DynamicGPU talks to this service when it starts.
const PROXY_UNIT: &str = "nvpcf-proxy.service";
/// Written by the service once a virtual machine can connect. Only root sees it.
const PROXY_READY: &str = "/run/dynamicgpu/nvpcf.sock.ready";
/// More than any valid answer. Protects against a program that never stops.
const OUTPUT_LIMIT: u64 = 4 * 1024 * 1024;

/// Runs as root, with the lock as standard input.
///
/// It runs exactly the reviewed script. The scripts refuse to run twice until
/// somebody moved the files of the last run away, so this archives them.
///
/// The script has to stay a child of this shell. `pkexec` lets the kernel end
/// this shell when the calling thread of Veyron ends, but not its children.
/// Its own session keeps the terminal of Veyron away from it: the script calls
/// `sudo`, which would otherwise run as a background job of that terminal.
const LAUNCHER: &str = r#"
set -u
script=$1 script_sum=$2 status=$3 status_sum=$4 unit=$5 ready=$6
refuse() { echo "VEYRON_REFUSED $*"; exit 98; }
code=$(cat -- "$script" && printf x) || refuse "the transfer script could not be read"
code=${code%x}
[ "$(printf %s "$code" | sha256sum | cut -d' ' -f1)" = "$script_sum" ] \
    || refuse "the transfer script changed since the review"
sum=none
[ -e "$status" ] && sum=$(sha256sum <"$status" | cut -d' ' -f1)
[ "$sum" = "$status_sum" ] || refuse "DynamicGPU ran again since the review"
if [ "$sum" != none ]; then
    archive=$(mktemp -d "${status%/*}/archive-veyron-$(date +%Y%m%dT%H%M%S)-XXXX") \
        && chmod 755 "$archive" && mv -- "$status" "$archive/" \
        || refuse "the files of the last run could not be archived"
    [ ! -e "${status%.status}.log" ] || mv -- "${status%.status}.log" "$archive/"
fi
HOST_USER=$(id -nu "${PKEXEC_UID:-$(id -u)}") || refuse "the desktop user is not known"
export HOST_USER
setsid --wait bash -c "$code" "$script"
rc=$?
if [ "$rc" -eq 0 ] && [ -n "$unit" ] && systemctl cat "$unit" >/dev/null 2>&1; then
    # systemd reports this service as started before it listens.
    proxy=failed
    if systemctl start "$unit"; then
        for _ in {1..25}; do
            if [ -e "$ready" ] && systemctl is-active --quiet "$unit"; then
                proxy=ready
                break
            fi
            sleep 0.2
        done
    fi
    [ "$proxy" = ready ] || echo "VEYRON_PROXY_FAILED"
fi
exit "$rc"
"#;

/// What is known about one direction of the transfer.
struct Contract {
    file: &'static str,
    /// Nothing was changed before this milestone.
    first_change: &'static str,
    /// Printed only after the script verified its result.
    passed: &'static str,
}

const fn contract(direction: TransferDirection) -> Contract {
    match direction {
        TransferDirection::ToGuest => Contract {
            file: "reports/r0/_run_nvidia_to_vfio_once.sh",
            first_change: "PHASE=OVERRIDES_VFIO",
            passed: "TO_VFIO_PASS",
        },
        TransferDirection::ToHost => Contract {
            file: "reports/r0/_run_vfio_to_nvidia_once.sh",
            first_change: "PHASE=RESTORE_PRE_OK",
            passed: "RESTORE_PASS",
        },
    }
}

/// A transfer script and the values that it contains.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Script {
    path: PathBuf,
    devices: Vec<PciAddress>,
    /// Written by the script. Its presence stops the next run.
    status: PathBuf,
}

impl Script {
    fn read(root: &Path, direction: TransferDirection) -> std::result::Result<Self, String> {
        let contract = contract(direction);
        let path = root.join(contract.file);
        let shown = path.display();
        require_trusted(&path)?;
        let text = fs::read_to_string(&path).map_err(|error| format!("{shown}: {error}"))?;
        let value = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
                .map(|value| value.trim().trim_matches(['\'', '"']))
                .filter(|value| !value.is_empty() && !value.contains(['$', '`', ' ']))
                .ok_or_else(|| format!("{shown} has no fixed {name}. This Veyron does not know it"))
        };
        for mark in [contract.first_change, contract.passed] {
            if !text.contains(mark) {
                return Err(format!(
                    "{shown} has no {mark}. This Veyron does not know it"
                ));
            }
        }
        let devices = ["GPU", "AUD"]
            .into_iter()
            .map(|name| PciAddress::parse(value(name)?).map_err(|error| error.to_string()))
            .collect::<std::result::Result<Vec<_>, String>>()?;
        let folder = Path::new(value("LOG_DIR")?);
        let run = value("RUN_ID")?;
        if !folder.is_absolute() || run.contains('/') {
            return Err(format!("{shown} has an unexpected log folder"));
        }
        let status = folder.join(format!("{run}.status"));
        Ok(Self {
            devices,
            status,
            path,
        })
    }

    /// Whether the files of the last run may be archived, and what it was.
    fn last_run(&self, direction: TransferDirection) -> std::result::Result<String, String> {
        let text = match fs::read_to_string(&self.status) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok("The script has no earlier run.".into())
            }
            Err(error) => return Err(format!("{}: {error}", self.status.display())),
        };
        let exit = text.lines().find_map(|line| line.strip_prefix("EXIT="));
        let changed = text
            .lines()
            .any(|line| line.trim() == contract(direction).first_change);
        match exit {
            Some("0") => Ok("The last run succeeded. Its files will be archived.".into()),
            Some(_) if !changed => {
                Ok("The last run stopped before any change. Its files will be archived.".into())
            }
            _ => Err(format!(
                "The last run did not finish correctly ({}). Review it, then move {} and its log away as root.",
                exit.map_or("no exit code".into(), |code| format!("exit code {}", clean(code))),
                self.status.display()
            )),
        }
    }

    /// Refuse while a driver change of this script may still be pending. The
    /// lock does not show that: the script ends without its blocked writer,
    /// and it may have been started without Veyron.
    fn require_ended(&self) -> std::result::Result<String, String> {
        let status = self.status.display();
        let text = match fs::read_to_string(&self.status) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::from("EXIT=0"),
            Err(error) => return Err(format!("{status}: {error}")),
        };
        match text.lines().find_map(|line| line.strip_prefix("EXIT=")) {
            Some("2") => Err(format!(
                "A driver change hangs ({status}). Save your work and restart the computer; another attempt cannot help."
            )),
            None => Err(format!(
                "The transfer to the machine still runs or was interrupted ({status}). If it does not run any more, review it, then move that file and its log away as root."
            )),
            Some(_) => Ok(String::new()),
        }
    }
}

#[derive(Debug, Clone)]
struct Scripts {
    to_guest: Script,
    to_host: Script,
    simulated: bool,
}

impl Scripts {
    fn of(&self, direction: TransferDirection) -> &Script {
        match direction {
            TransferDirection::ToGuest => &self.to_guest,
            TransferDirection::ToHost => &self.to_host,
        }
    }
}

#[derive(Debug)]
struct State {
    availability: DynamicGpuAvailability,
    scripts: Option<Scripts>,
    /// The program that inspects the hardware.
    inspector: Option<PathBuf>,
}

/// Runs DynamicGPU as a separate program.
#[derive(Debug)]
pub struct DynamicGpuProgram {
    /// Chosen by the user. Without it Veyron searches.
    location: Mutex<Option<PathBuf>>,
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
            location: Mutex::default(),
            environment: Vec::new(),
            read_timeout: Duration::from_secs(20),
            transfer_timeout: Duration::from_secs(240),
            state: Mutex::new(State {
                availability: DynamicGpuAvailability::Unchecked,
                scripts: None,
                inspector: None,
            }),
        }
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

    /// Run a command that answers with one JSON object.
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

    fn scripts(&self) -> Result<Scripts> {
        let state = self.state();
        state
            .scripts
            .clone()
            .ok_or_else(|| Error::DynamicGpuUnavailable(state.availability.describe()))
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

    /// Identifies the reviewed script and the state of its last run.
    fn token(&self, script: &Script) -> Result<String> {
        let last = if script.status.exists() {
            self.hash(&script.status)?
        } else {
            "none".into()
        };
        Ok(format!("{}-{last}", self.hash(&script.path)?))
    }

    fn look(&self) -> State {
        let configured = self.location().clone();
        let places = match &configured {
            Some(place) => match place.canonicalize() {
                _ if !place.is_absolute() => {
                    return unusable(format!(
                        "The configured DynamicGPU folder \"{}\" is not an absolute path. {FIX}",
                        place.display()
                    ))
                }
                Ok(place) => vec![place],
                Err(error) => {
                    return unusable(format!(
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
        let mut problem = None;
        let script = contract(TransferDirection::ToGuest).file;
        // The place may be the folder, or the program somewhere below it.
        for root in places.iter().filter_map(|place| {
            place
                .ancestors()
                .find(|folder| folder.join(script).is_file())
        }) {
            match read_scripts(root) {
                Ok(scripts) => {
                    return State {
                        availability: DynamicGpuAvailability::Connected(DynamicGpuInfo {
                            version: version(root),
                            program: root.display().to_string(),
                            devices: scripts.to_guest.devices.clone(),
                            simulated: scripts.simulated,
                        }),
                        scripts: Some(scripts),
                        inspector: inspector(&places, Some(root)),
                    }
                }
                // Another copy may be complete.
                Err(reason) => problem = problem.or(Some(format!("{reason}. {FIX}"))),
            }
        }
        let inspector = inspector(&places, None);
        let availability = match (problem, &configured, &inspector) {
            (Some(reason), _, _) => DynamicGpuAvailability::PresentUnconnected { reason },
            (None, Some(place), _) => DynamicGpuAvailability::PresentUnconnected {
                reason: format!(
                    "{} does not contain DynamicGPU: {script} is missing. {FIX}",
                    place.display()
                ),
            },
            (None, None, Some(program)) => DynamicGpuAvailability::PresentUnconnected {
                reason: format!(
                    "{} can inspect GPUs, but its transfer scripts ({script}) were not found. {FIX}",
                    program.display()
                ),
            },
            (None, None, None) => DynamicGpuAvailability::Absent {
                reason: format!(
                    "DynamicGPU was not found, so no GPU can be moved while the computer runs. Virtual machines without a switched GPU work as usual. {FIX}"
                ),
            },
        };
        State {
            availability,
            scripts: None,
            inspector,
        }
    }
}

fn unusable(reason: String) -> State {
    State {
        availability: DynamicGpuAvailability::PresentUnconnected { reason },
        scripts: None,
        inspector: None,
    }
}

fn read_scripts(root: &Path) -> std::result::Result<Scripts, String> {
    let simulated = root.join(SIMULATED).is_file();
    let to_guest = Script::read(root, TransferDirection::ToGuest)?;
    let to_host = Script::read(root, TransferDirection::ToHost)?;
    if to_host.devices != to_guest.devices {
        return Err("The two transfer scripts of DynamicGPU are for different GPUs".into());
    }
    if !simulated && !Path::new("/usr/bin/pkexec").exists() {
        return Err("The transfer scripts need root, and pkexec is not installed".into());
    }
    Ok(Scripts {
        to_guest,
        to_host,
        simulated,
    })
}

/// The program that shows the owner of the GPU. Transfers work without it.
fn inspector(places: &[PathBuf], root: Option<&Path>) -> Option<PathBuf> {
    root.map(|root| root.join("target/release").join(PROGRAM))
        .into_iter()
        .chain(places.iter().cloned())
        .find(|path| path.is_file() && require_trusted(path).is_ok())
}

/// Where DynamicGPU usually is: its program in `PATH`, a checkout next to a
/// folder that contains Veyron, the home folder, or a system folder.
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

fn version(root: &Path) -> String {
    let read = |name: &str| fs::read_to_string(root.join(name)).ok();
    read(SIMULATED)
        .or_else(|| {
            read("Cargo.toml")?
                .lines()
                .find_map(|line| line.trim().strip_prefix("version = "))
                .map(|value| value.trim_matches('"').to_string())
        })
        .map_or_else(|| "unknown".into(), |text| clean(&text))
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

    fn ownership(&self, devices: &[PciAddress]) -> Result<OwnershipReport> {
        let program = self.state().inspector.clone().ok_or_else(|| {
            Error::DynamicGpuUnavailable("the dynamicgpu program was not built".into())
        })?;
        let report: Diagnostics = self.ask(
            &program,
            &["diagnostics".into(), "--format".into(), "json".into()],
        )?;
        let target = report
            .gpu_targets
            .into_iter()
            .find(|target| {
                PciAddress::parse(&target.address).is_ok_and(|address| devices.contains(&address))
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

    /// Most checks of DynamicGPU need root and run at the start of the
    /// transfer. This reports what can be known before that.
    fn preflight(&self, request: &TransferRequest) -> Result<TransferPreflight> {
        let scripts = self.scripts()?;
        let script = scripts.of(request.direction);
        let check = |title: &str, result, detail: String| PreflightCheck {
            title: title.into(),
            result,
            detail,
        };
        let same = same_devices(&script.devices, &request.devices);
        let last = script.last_run(request.direction).and_then(|detail| {
            match request.direction {
                // A GPU that cannot come back must not leave.
                TransferDirection::ToGuest => scripts.to_host.last_run(TransferDirection::ToHost),
                TransferDirection::ToHost => scripts.to_guest.require_ended(),
            }
            .map(|_| detail)
        });
        let allowed = same && last.is_ok();
        let checks = vec![
            check(
                "Script",
                PreflightResult::Passed,
                format!(
                    "{} runs unchanged and as root, after you authorize it.",
                    script.path.display()
                ),
            ),
            check(
                "Devices",
                if same {
                    PreflightResult::Passed
                } else {
                    PreflightResult::Failed
                },
                format!("The script is made for {}.", list(&script.devices)),
            ),
            match last {
                Ok(detail) => check("Last run", PreflightResult::Passed, detail),
                Err(detail) => check("Last run", PreflightResult::Failed, detail),
            },
            check(
                "Desktop, sound, and programs",
                PreflightResult::Warning,
                "DynamicGPU checks them after you authorize it. If one check fails, it stops before it changes anything. It also stops while any virtual machine runs.".into(),
            ),
        ];
        let token = if allowed {
            Some(self.token(script)?)
        } else {
            None
        };
        Ok(TransferPreflight { checks, token })
    }

    fn transfer(
        &self,
        request: &TransferRequest,
        token: &str,
        lock: &TransferLock,
        progress: &mut dyn FnMut(String),
    ) -> TransferEnd {
        let not_started = |detail: String| TransferEnd::NotStarted { detail };
        let scripts = match self.scripts() {
            Ok(scripts) => scripts,
            Err(error) => return not_started(error.to_string()),
        };
        let script = scripts.of(request.direction);
        let simulated = scripts.simulated;
        if !same_devices(&script.devices, &request.devices) {
            return not_started("the script is made for another GPU".into());
        }
        let Some((script_sum, status_sum)) = token.split_once('-') else {
            return not_started("the review is not valid".into());
        };
        // Files, not pipes: DynamicGPU must be able to finish without Veyron.
        // Standard input carries the lock, so it stays taken until then.
        let files = || -> std::io::Result<(File, File, File, File)> {
            let output = File::create(lock.output_path())?;
            let errors = output.try_clone()?;
            let reader = File::open(lock.output_path())?;
            Ok((lock.share()?, output, errors, reader))
        };
        let (held, output, errors, mut reader) = match files() {
            Ok(files) => files,
            Err(error) => return not_started(format!("the output file failed: {error}")),
        };
        let mut command = if simulated {
            self.command(Path::new("/usr/bin/bash"))
        } else {
            let mut command = self.command(Path::new("/usr/bin/pkexec"));
            command.args(["--disable-internal-agent", "/usr/bin/bash"]);
            command
        };
        let unit = match request.direction {
            TransferDirection::ToGuest if !simulated => PROXY_UNIT,
            _ => "",
        };
        command
            .args(["-c", LAUNCHER, "veyron-transfer"])
            .arg(&script.path)
            .arg(script_sum)
            .arg(&script.status)
            .args([status_sum, unit, PROXY_READY])
            .stdin(Stdio::from(held))
            .stdout(Stdio::from(output))
            .stderr(Stdio::from(errors));
        if !simulated {
            progress("Waiting for your authorization".into());
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return not_started(format!("DynamicGPU could not be run: {error}")),
        };
        let mut report = Report::default();
        // The time for the password does not count.
        let mut deadline = None;
        let status = loop {
            // Ask first, so that output written before the end is not missed.
            let status = child.try_wait();
            report.read(&mut reader, progress);
            if deadline.is_none() && !report.milestones.is_empty() {
                deadline = Some(Instant::now() + self.transfer_timeout);
            }
            match status {
                Ok(Some(status)) => break status,
                Ok(None) if deadline.is_none_or(|deadline| Instant::now() < deadline) => {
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
        report.judge(status, request.direction)
    }
}

/// What a transfer script printed so far.
#[derive(Debug, Default)]
struct Report {
    position: u64,
    pending: Vec<u8>,
    milestones: Vec<String>,
    /// The reason that DynamicGPU or the launcher gives for stopping.
    stopped: Option<String>,
    refused: bool,
    passed: Vec<String>,
    audio_returned: bool,
    proxy_failed: bool,
}

impl Report {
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
            self.line(String::from_utf8_lossy(&line).trim_end(), progress);
        }
    }

    fn line(&mut self, line: &str, progress: &mut dyn FnMut(String)) {
        if let Some(rest) = line.strip_prefix("MILESTONE ") {
            // "MILESTONE <time> PHASE=NAME details"
            if let Some(phase) = rest.split_whitespace().nth(1) {
                self.milestones.push(phase.to_string());
                if let Some(step) = step(phase) {
                    progress(step.into());
                }
            }
        } else if let Some(rest) = line.strip_prefix("FATAL rc=") {
            let reason = rest.split_once(": ").map_or(rest, |(_, reason)| reason);
            self.stopped = Some(clean(reason));
        } else if let Some(reason) = line
            .strip_prefix("VEYRON_REFUSED ")
            .or_else(|| line.strip_prefix("REFUSE: "))
        {
            self.refused = true;
            self.stopped = Some(clean(reason));
        } else if line == "VEYRON_PROXY_FAILED" {
            self.proxy_failed = true;
        } else if line == "RECOVERY: audio restore attempted; driver=snd_hda_intel" {
            self.audio_returned = true;
        } else if let Some(word) = line
            .split([' ', ':'])
            .next()
            .filter(|word| word.ends_with("_PASS"))
        {
            self.passed.push(word.to_string());
        }
    }

    /// Only a verified and complete run counts as a success.
    fn judge(&self, status: ExitStatus, direction: TransferDirection) -> TransferEnd {
        let contract = contract(direction);
        let reached = |phase: &str| self.milestones.iter().any(|item| item == phase);
        let reason = self
            .stopped
            .clone()
            .unwrap_or_else(|| format!("DynamicGPU ended without a result ({status})"));
        if status.success() {
            return if self.passed.iter().any(|word| word == contract.passed) {
                TransferEnd::Completed {
                    detail: if self.proxy_failed {
                        format!("DynamicGPU verified the GPU and the desktop, but {PROXY_UNIT} is not ready")
                    } else {
                        "DynamicGPU verified the GPU and the desktop".into()
                    },
                }
            } else {
                TransferEnd::Unknown { detail: reason }
            };
        }
        if self.milestones.is_empty() {
            let detail = match status.code() {
                _ if self.refused => reason,
                Some(126) => "the authorization was cancelled".into(),
                Some(127) => "the authorization was not given".into(),
                Some(_) => reason,
                None => return TransferEnd::Unknown { detail: reason },
            };
            return TransferEnd::NotStarted { detail };
        }
        if self.stopped.is_some() && !reached(contract.first_change) {
            return TransferEnd::NotStarted { detail: reason };
        }
        if direction == TransferDirection::ToGuest
            && self.audio_returned
            && !reached("PHASE=GPU_TO_VFIO")
        {
            return TransferEnd::RolledBack { detail: reason };
        }
        // The scripts use this code only for a driver change that hangs.
        if status.code() == Some(2) {
            return TransferEnd::Unknown {
                detail: format!("{reason}. Save your work and restart the computer; another attempt cannot help"),
            };
        }
        TransferEnd::Unknown { detail: reason }
    }
}

fn step(phase: &str) -> Option<&'static str> {
    Some(match phase {
        "PHASE=PRECHECKS" | "PHASE=RESTORE_START" => {
            "DynamicGPU checks the desktop, sound, and programs"
        }
        "PHASE=VFIO_MODULES" => "Loading the passthrough driver",
        "PHASE=AUD_TO_VFIO" => "Moving the audio function of the GPU",
        "PHASE=GPU_TO_VFIO" => "Moving the GPU",
        "PHASE=MID_VFIO_VERIFY" | "PHASE=AUD_HOST_OK" => "DynamicGPU verifies the result",
        "PHASE=RESTORE_PRE_OK" => "Returning the GPU to its host driver",
        "PHASE=GPU_HOST_OK" => "Returning the audio function of the GPU",
        _ => return None,
    })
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
#[path = "tests.rs"]
mod tests;
