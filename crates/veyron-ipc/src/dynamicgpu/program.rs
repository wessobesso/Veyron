//! The `dynamicgpu` program.
//!
//! Its read-only commands answer in JSON: `discover` (the processor and the
//! GPUs), `check` (the roles, the platform, host GPU, and switching
//! implementations that fit, and everything that blocks switching), and
//! `status` (who has each GPU, and the record of the last switch). Only the
//! fields that Veyron needs are read; an unknown value means an unknown
//! DynamicGPU and is refused.
//!
//! `switch-to-vm` and `switch-to-host` run the switching module of the primary
//! GPU's vendor. Veyron runs them in DynamicGPU's interface for programs:
//! `--json --authorize <command>:<primary GPU address>`. They never ask, and
//! print one `dynamicgpu.switch.v1` object for every outcome.
//!
//! The released program (0.1.0) moves NVIDIA GPUs. Its code for AMD and Intel
//! GPUs has only run in simulation, and only its `--trial` option starts it.
//! Veyron never passes that option: it refuses those GPUs. Builds from before
//! the release, which named themselves "normal build" or "hardware test build",
//! are recognized and only asked for information.

use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use serde::Deserialize;
use veyron_core::error::{Error, Result};
use veyron_core::gpu::device::Vendor;
use veyron_core::gpu::journal::TransferLock;
use veyron_core::ids::PciAddress;
use veyron_core::integration::{
    DynamicGpuSelection, ImplementationMatch, ImplementationPart, ObservedGpuOwner,
    OwnershipReport, PreflightCheck, PreflightResult, RoleGpu, SelectionStatus, TransferDirection,
    TransferEnd, TransferPreflight, TransferRequest, ROLE_SETUP,
};

use super::{clean, is_simulated, list, require_trusted, DynamicGpuProgram, Output, PROGRAM};

/// Starts each review token for the program.
pub(super) const TOKEN: &str = "program:";

/// What builds from before the first release add to their version.
const EARLIER_BUILDS: [&str; 2] = [" (normal build)", " (hardware test build)"];

/// Names the only response format that Veyron reads.
const SCHEMA: &str = "dynamicgpu.switch.v1";

/// Runs as root, with the lock as standard input.
///
/// It runs a private copy of the program, so that the program that runs is the
/// one whose checksum the review showed. The authorization names the primary
/// GPU that the review showed; DynamicGPU compares it with its confirmed
/// primary GPU under its own lock. DynamicGPU never reads standard input in
/// this mode, so it simply inherits the lock and keeps it taken for as long as
/// it runs, also if this shell is ended. `setsid` keeps the terminal of Veyron
/// away from it. Its standard output is the JSON response.
pub(super) const LAUNCHER: &str = r#"
set -u
program=$1 sum=$2 command=$3 gpu=$4
refuse() { echo "VEYRON_REFUSED $*"; exit 98; }
dir=$(mktemp -d) || refuse "no private folder could be made"
trap 'rm -rf -- "$dir"' EXIT
cp -- "$program" "$dir/dynamicgpu" && chmod 700 "$dir/dynamicgpu" \
    || refuse "the dynamicgpu program could not be copied"
[ "$(sha256sum <"$dir/dynamicgpu" | cut -d' ' -f1)" = "$sum" ] \
    || refuse "the dynamicgpu program changed since the review"
set -- "$command" --json --authorize "$command:$gpu"
echo "VEYRON_STARTED"
setsid --wait "$dir/dynamicgpu" "$@"
rc=$?
case $rc in
    126|127) refuse "the dynamicgpu program could not be started (exit code $rc)" ;;
esac
exit "$rc"
"#;

/// A `dynamicgpu` program that answered like DynamicGPU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Program {
    pub(super) path: PathBuf,
    pub(super) version: String,
    /// Has the interface through which another program switches a GPU.
    pub(super) can_switch: bool,
    /// A test program that never touches hardware.
    pub(super) simulated: bool,
    /// Has `dynamicgpu run`, which starts one program on the primary GPU.
    pub(super) can_run: bool,
}

impl Program {
    pub(super) fn describe(&self) -> String {
        format!(
            "{PROGRAM} {}{} at {}",
            self.version,
            if self.can_switch {
                ""
            } else {
                " (a build from before its first release)"
            },
            self.path.display()
        )
    }
}

// The parts of the program's answers that Veyron reads.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum VendorName {
    Intel,
    Amd,
    Nvidia,
    Other,
}

impl From<VendorName> for Vendor {
    fn from(name: VendorName) -> Self {
        match name {
            VendorName::Intel => Self::Intel,
            VendorName::Amd => Self::Amd,
            VendorName::Nvidia => Self::Nvidia,
            VendorName::Other => Self::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StatusName {
    Unsupported,
    RolesUnclear,
    NotImplemented,
    ActionNeeded,
    RolesUnconfirmed,
    Experimental,
    RevalidationRequired,
    Unverified,
    Verified,
}

impl From<StatusName> for SelectionStatus {
    fn from(name: StatusName) -> Self {
        match name {
            StatusName::Unsupported => Self::Unsupported,
            StatusName::RolesUnclear => Self::RolesUnclear,
            StatusName::NotImplemented => Self::NotImplemented,
            StatusName::ActionNeeded => Self::ActionNeeded,
            StatusName::RolesUnconfirmed => Self::RolesUnconfirmed,
            StatusName::Experimental => Self::Experimental,
            StatusName::RevalidationRequired => Self::RevalidationRequired,
            StatusName::Unverified => Self::Unverified,
            StatusName::Verified => Self::Verified,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PartName {
    Platform,
    Host,
    Switching,
}

/// `check --json`
#[derive(Debug, Deserialize)]
struct Check {
    status: StatusName,
    host: Option<String>,
    primary: Option<String>,
    roles_confirmed: bool,
    matches: Vec<Match>,
    reasons: Vec<String>,
    changes: Vec<Change>,
    verified_with_scripts: bool,
}

#[derive(Debug, Deserialize)]
struct Match {
    part: PartName,
    implementation: Option<VendorName>,
    available: bool,
    simulated: bool,
}

#[derive(Debug, Deserialize)]
struct Change {
    item: String,
    verified: String,
    current: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Position {
    Host,
    Moving,
    Vm,
    NeedsAttention,
    RebootRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    Host,
    Primary,
    Unconfirmed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Owner {
    Linux,
    /// Reserved for a VM, and nothing uses it.
    Vfio,
    /// A program, normally a VM, has it open through VFIO.
    Vm,
    Mixed,
    Nobody,
}

/// `status --json`
#[derive(Debug, Clone, Deserialize)]
pub(super) struct Status {
    gpus: Vec<GpuStatus>,
    switching_now: bool,
    pub(super) recorded: Option<Position>,
    advice: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct GpuStatus {
    address: String,
    name: String,
    role: Role,
    owner: Owner,
    /// Address, kind, and driver of every part of the card.
    drivers: Vec<(String, String, Option<String>)>,
    #[serde(default)]
    users: Vec<User>,
}

/// A process that has the GPU open.
#[derive(Debug, Clone, Deserialize)]
struct User {
    pid: u32,
    /// Why, in DynamicGPU's words. Text, so that a new word is no error.
    #[serde(default)]
    holder: String,
}

impl Status {
    fn primary(&self) -> Option<&GpuStatus> {
        self.gpus.iter().find(|gpu| gpu.role == Role::Primary)
    }

    fn gpu(&self, address: &str) -> Option<&GpuStatus> {
        self.gpus.iter().find(|gpu| gpu.address == address)
    }

    /// The processes that DynamicGPU's switch makes let go of this GPU: the
    /// sound server that only watches the GPU's audio, and services of the
    /// driver. Anything else, also what this Veyron does not know, stays.
    pub(super) fn releases(&self, devices: &[PciAddress]) -> Vec<u32> {
        self.primary()
            .filter(|gpu| devices.iter().all(|device| gpu.devices().contains(device)))
            .map(|gpu| {
                gpu.users
                    .iter()
                    .filter(|user| matches!(user.holder.as_str(), "sound" | "service"))
                    .map(|user| user.pid)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Why no switch may start now, if something is unfinished.
    fn unfinished(&self) -> Option<String> {
        let what = match self.recorded {
            _ if self.switching_now => "A DynamicGPU switch is running right now",
            Some(Position::Moving) => "DynamicGPU's last switch was interrupted",
            Some(Position::NeedsAttention) => "DynamicGPU's last switch did not finish cleanly",
            Some(Position::RebootRequired) => "A GPU driver got stuck in DynamicGPU's last switch",
            _ => return None,
        };
        Some(self.with_advice(what.into()))
    }

    /// Whether Linux has every part of the card that these devices belong to.
    pub(super) fn is_with_linux(&self, devices: &[PciAddress]) -> bool {
        self.gpus.iter().any(|gpu| {
            gpu.owner == Owner::Linux
                && !devices.is_empty()
                && devices.iter().all(|device| gpu.devices().contains(device))
        })
    }

    fn with_advice(&self, text: String) -> String {
        let advice: Vec<String> = self.advice.iter().map(|line| clean(line)).collect();
        if advice.is_empty() {
            format!("{text}.")
        } else {
            format!("{text}. {}.", advice.join(". "))
        }
    }
}

impl GpuStatus {
    fn devices(&self) -> Vec<PciAddress> {
        self.drivers
            .iter()
            .filter_map(|(address, _, _)| PciAddress::parse(address).ok())
            .collect()
    }
}

/// `discover --json`
#[derive(Debug, Deserialize)]
struct Discovery {
    cpu: Cpu,
    gpus: Vec<DiscoveredGpu>,
}

#[derive(Debug, Deserialize)]
struct Cpu {
    vendor: VendorName,
}

#[derive(Debug, Deserialize)]
struct DiscoveredGpu {
    pci: DiscoveredPci,
    vendor: VendorName,
}

#[derive(Debug, Deserialize)]
struct DiscoveredPci {
    address: String,
}

/// A real program, not its menu launcher, which is a script that builds.
fn is_executable_file(path: &Path) -> bool {
    let mut magic = [0; 4];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_ok()
        && magic == *b"\x7fELF"
}

impl DynamicGpuProgram {
    /// The `dynamicgpu` program in the places, preferring a build that can
    /// switch. A test copy is never paired with real scripts, or the reverse.
    pub(super) fn find_program(
        &self,
        places: &[PathBuf],
        scripts_simulated: Option<bool>,
    ) -> std::result::Result<Option<Program>, String> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        for place in places {
            let path = if place.is_dir() {
                place.join("target/release").join(PROGRAM)
            } else {
                place.clone()
            };
            if path.is_file() && !candidates.contains(&path) {
                candidates.push(path);
            }
        }
        let mut problem = None;
        let mut found = Vec::new();
        for path in candidates {
            let simulated = is_simulated(&path);
            if scripts_simulated.is_some_and(|scripts| scripts != simulated) {
                continue;
            }
            match self.recognize(&path, simulated) {
                Ok(program) => found.push(program),
                Err(reason) => problem = problem.or(Some(reason)),
            }
        }
        let chosen = found
            .iter()
            .position(|program| program.can_switch)
            .unwrap_or(0);
        match (found.into_iter().nth(chosen), problem) {
            (Some(program), _) => Ok(Some(program)),
            (None, Some(problem)) => Err(problem),
            (None, None) => Ok(None),
        }
    }

    fn recognize(&self, path: &Path, simulated: bool) -> std::result::Result<Program, String> {
        let shown = path.display();
        require_trusted(path)?;
        if !simulated && !is_executable_file(path) {
            return Err(format!(
                "{shown} is not the {PROGRAM} program. Choose the DynamicGPU folder, which contains target/release/{PROGRAM} once it is built"
            ));
        }
        let (status, text) = self
            .read(path, &["--version"])
            .map_err(|error| error.to_string())?;
        let answer = text.trim();
        let version = answer
            .strip_prefix(&format!("{PROGRAM} "))
            .filter(|_| status.success());
        let Some(version) = version.filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        else {
            return Err(format!(
                "{shown} answers \"{}\" when asked for its version. This Veyron does not know it",
                clean(answer)
            ));
        };
        let earlier = EARLIER_BUILDS
            .iter()
            .find_map(|build| version.strip_suffix(build));
        // Ask for the interface instead of trusting a version number.
        let can_switch = earlier.is_none()
            && self
                .read(path, &["switch-to-vm", "--help"])
                .is_ok_and(|(status, text)| status.success() && text.contains("--authorize"));
        let version = earlier.unwrap_or(version);
        // An older DynamicGPU answers an unknown command with an error.
        let can_run = self
            .read(path, &["run", "--help"])
            .is_ok_and(|(status, _)| status.success());
        Ok(Program {
            path: path.to_path_buf(),
            version: clean(version),
            can_switch,
            simulated,
            can_run,
        })
    }

    pub(super) fn status(&self, program: &Program) -> std::result::Result<Status, String> {
        self.ask(&program.path, &["status", "--json"])
            .map_err(|error| error.to_string())
    }

    /// Detect, select, and check: what DynamicGPU says about this computer.
    pub(super) fn select(&self, program: &Program) -> Result<DynamicGpuSelection> {
        Ok(self.assess(program)?.0)
    }

    fn assess(&self, program: &Program) -> Result<(DynamicGpuSelection, Status)> {
        let check: Check = self.ask(&program.path, &["check", "--json"])?;
        let status: Status = self.ask(&program.path, &["status", "--json"])?;
        let found: Discovery = self.ask(&program.path, &["discover", "--json"])?;
        let role = |address: &Option<String>| -> Result<Option<RoleGpu>> {
            let Some(address) = address else {
                return Ok(None);
            };
            let vendor = found
                .gpus
                .iter()
                .find(|gpu| gpu.pci.address == *address)
                .map_or(Vendor::Other, |gpu| gpu.vendor.into());
            Ok(Some(RoleGpu {
                address: PciAddress::parse(address)?,
                name: status
                    .gpu(address)
                    .map_or_else(|| format!("{} GPU", vendor.label()), |gpu| clean(&gpu.name)),
                vendor,
            }))
        };
        let selection = DynamicGpuSelection {
            cpu: found.cpu.vendor.into(),
            host: role(&check.host)?,
            primary: role(&check.primary)?,
            roles_confirmed: check.roles_confirmed,
            implementations: check
                .matches
                .iter()
                .map(|item| ImplementationMatch {
                    part: match item.part {
                        PartName::Platform => ImplementationPart::Platform,
                        PartName::Host => ImplementationPart::HostGpu,
                        PartName::Switching => ImplementationPart::Switching,
                    },
                    vendor: item.implementation.map(Vendor::from),
                    available: item.available,
                    simulated: item.simulated,
                })
                .collect(),
            status: check.status.into(),
            reasons: check.reasons.iter().map(|reason| clean(reason)).collect(),
            changes: check
                .changes
                .iter()
                .map(|change| {
                    format!(
                        "{}: {} → {}",
                        clean(&change.item),
                        clean(&change.verified),
                        change
                            .current
                            .as_deref()
                            .map_or_else(|| "cannot be read".into(), clean)
                    )
                })
                .collect(),
            verified_with_scripts: check.verified_with_scripts,
            primary_devices: check
                .primary
                .as_deref()
                .and_then(|address| status.gpu(address))
                .map(GpuStatus::devices)
                .unwrap_or_default(),
            can_switch: program.can_switch,
        };
        Ok((selection, status))
    }

    /// The scripts run without the program, but its record of an unfinished
    /// switch still counts, and so do changes since the scripts were verified.
    pub(super) fn add_program_state(&self, program: &Program, preflight: &mut TransferPreflight) {
        let mut add = |title: &str, result, detail: String| {
            preflight.checks.push(PreflightCheck {
                title: title.into(),
                result,
                detail,
            });
        };
        match self.assess(program) {
            Err(error) => add(
                "DynamicGPU state",
                PreflightResult::Warning,
                format!("{} could not be asked: {error}", program.describe()),
            ),
            Ok((selection, status)) => {
                if let Some(problem) = status.unfinished() {
                    add("DynamicGPU state", PreflightResult::Failed, problem);
                }
                if selection.verified_with_scripts && !selection.changes.is_empty() {
                    add(
                        "Changes since verification",
                        PreflightResult::Warning,
                        format!(
                            "DynamicGPU verified these scripts with other versions: {}. It asks for the hardware to be verified again after such a change.",
                            selection.changes.join("; ")
                        ),
                    );
                }
            }
        }
        if preflight
            .checks
            .iter()
            .any(|check| check.result == PreflightResult::Failed)
        {
            preflight.token = None;
        }
    }

    /// The checks that can be made without root. DynamicGPU repeats all of
    /// them, and many more, as root before it changes anything.
    pub(super) fn preflight_program(
        &self,
        program: &Program,
        request: &TransferRequest,
    ) -> Result<TransferPreflight> {
        let (selection, status) = self.assess(program)?;
        let to_guest = request.direction == TransferDirection::ToGuest;
        let mut checks = Vec::new();
        let mut add = |title: &str, passed: bool, detail: String| {
            checks.push(PreflightCheck {
                title: title.into(),
                result: if passed {
                    PreflightResult::Passed
                } else {
                    PreflightResult::Failed
                },
                detail,
            });
        };
        add(
            "Program",
            program.can_switch,
            format!(
                "{} runs as root, after you authorize it.",
                program.describe()
            ),
        );
        let missing: Vec<String> = selection
            .implementations
            .iter()
            .filter(|item| !item.available)
            .map(|item| format!("{}: {}", item.part.label(), item.describe()))
            .collect();
        add(
            "Implementations",
            missing.is_empty() && selection.implementations.len() == 3,
            if missing.is_empty() {
                format!(
                    "Platform, host GPU, and switching: {}. Each is chosen by its own vendor.",
                    selection.combination()
                )
            } else {
                format!("Not usable here: {}.", missing.join("; "))
            },
        );
        add(
            "GPU roles",
            selection.roles_confirmed,
            match (&selection.host, &selection.primary) {
                (Some(host), Some(primary)) if selection.roles_confirmed => format!(
                    "The host keeps {} at {}. {} at {} moves.",
                    host.name, host.address, primary.name, primary.address
                ),
                _ => format!("DynamicGPU's GPU roles are not confirmed. {ROLE_SETUP}"),
            },
        );
        let primary = selection
            .primary
            .as_ref()
            .filter(|_| selection.roles_confirmed)
            .map(|primary| primary.address.clone());
        let moves = &selection.primary_devices;
        add(
            "Devices",
            !moves.is_empty() && request.devices.iter().all(|device| moves.contains(device)),
            if moves.is_empty() {
                "DynamicGPU has no primary GPU to move.".into()
            } else {
                format!("DynamicGPU moves {}.", list(moves))
            },
        );
        match status.unfinished() {
            Some(problem) => add("Last switch", false, problem),
            None => {
                let recorded = status.recorded;
                let owner = status.primary().map(|gpu| gpu.owner);
                match (to_guest, recorded, owner) {
                    (true, Some(Position::Vm), _) => add(
                        "Last switch",
                        false,
                        "DynamicGPU has already moved the GPU to the virtual machine side.".into(),
                    ),
                    (false, Some(Position::Vm), Some(Owner::Vm)) => add(
                        "Last switch",
                        false,
                        "A program, normally a virtual machine, still has the GPU open through VFIO.".into(),
                    ),
                    (false, Some(Position::Vm), _) => add(
                        "Last switch",
                        true,
                        "DynamicGPU moved the GPU and returns it.".into(),
                    ),
                    (false, ..) => add(
                        "Last switch",
                        false,
                        "DynamicGPU did not move this GPU since the computer started.".into(),
                    ),
                    (true, ..) => add("Last switch", true, "Nothing is unfinished.".into()),
                }
            }
        }
        if let Some(primary) = &primary {
            checks.push(PreflightCheck {
                title: "Authorization".into(),
                result: PreflightResult::Passed,
                detail: format!(
                    "Confirming this review authorizes DynamicGPU to run {} for {primary} only. DynamicGPU compares that GPU with its confirmed primary GPU again before it changes anything.",
                    command(request.direction)
                ),
            });
        }
        // A version change must not strand the GPU, so the return needs no
        // verification; DynamicGPU decides the same.
        if to_guest {
            let reasons = selection.reasons.join(" ");
            checks.push(PreflightCheck {
                title: "Verification".into(),
                result: if selection.status == SelectionStatus::Verified {
                    PreflightResult::Passed
                } else if selection.status.may_switch() {
                    PreflightResult::Warning
                } else {
                    PreflightResult::Failed
                },
                detail: match selection.status {
                    SelectionStatus::Verified => "DynamicGPU verified this hardware.".into(),
                    SelectionStatus::Experimental => format!(
                        "Moving this GPU is not supported: {reasons} Veyron does not start DynamicGPU's trial of untested code."
                    ),
                    status if status.may_switch() => format!(
                        "DynamicGPU supports this GPU, but this computer is {}: {reasons} Every check still applies. If a switch fails here for the first time, a restart may be needed to get the GPU back, so save your work first.{}",
                        selection.status.label(),
                        if selection.changes.is_empty() {
                            String::new()
                        } else {
                            format!(" Changed since verification: {}.", selection.changes.join("; "))
                        }
                    ),
                    _ => format!("DynamicGPU does not switch here: {reasons}"),
                },
            });
        }
        checks.push(PreflightCheck {
            title: "Desktop, sound, and programs".into(),
            result: PreflightResult::Warning,
            detail: "DynamicGPU checks them as root after you authorize it, and stops before any change if one fails. It also stops while any virtual machine runs, and keeps the computer from sleeping until the GPU is back.".into(),
        });
        let allowed = checks
            .iter()
            .all(|check| check.result != PreflightResult::Failed);
        let token = match (allowed, primary) {
            (true, Some(primary)) => {
                Some(format!("{TOKEN}{}:{primary}", self.hash(&program.path)?,))
            }
            _ => None,
        };
        Ok(TransferPreflight { checks, token })
    }

    pub(super) fn transfer_program(
        &self,
        program: &Program,
        request: &TransferRequest,
        token: &str,
        lock: &TransferLock,
        progress: &mut dyn FnMut(String),
    ) -> TransferEnd {
        // The checksum and the primary GPU that the review showed.
        let Some((sum, gpu)) = token.split_once(':') else {
            return TransferEnd::NotStarted {
                detail: "the review is not valid".into(),
            };
        };
        let Ok(gpu) = PciAddress::parse(gpu) else {
            return TransferEnd::NotStarted {
                detail: "the review is not valid".into(),
            };
        };
        // The authorization is only for the GPU of this transfer.
        if !request.devices.contains(&gpu) {
            return TransferEnd::NotStarted {
                detail: format!("the review authorized {gpu}, not this transfer's GPU"),
            };
        }
        let arguments: Vec<OsString> = vec![
            program.path.clone().into(),
            sum.into(),
            command(request.direction).into(),
            gpu.to_string().into(),
        ];
        let mut report = Report::default();
        match self.launch(
            program.simulated,
            LAUNCHER,
            &arguments,
            lock,
            &mut report,
            progress,
        ) {
            Err(end) => end,
            Ok(exit) => {
                progress("DynamicGPU confirms the result".into());
                report.judge(exit, request.direction, &gpu, || self.status(program))
            }
        }
    }
}

fn command(direction: TransferDirection) -> &'static str {
    match direction {
        TransferDirection::ToGuest => "switch-to-vm",
        TransferDirection::ToHost => "switch-to-host",
    }
}

/// Who has the GPU, from `status`.
pub(super) fn ownership(status: &Status, devices: &[PciAddress]) -> Result<OwnershipReport> {
    let gpu = status
        .gpus
        .iter()
        .find(|gpu| gpu.devices().iter().any(|device| devices.contains(device)))
        .ok_or_else(|| Error::NotFound("DynamicGPU does not list this GPU".into()))?;
    let (owner, state) = match gpu.owner {
        _ if status.switching_now && gpu.role == Role::Primary => {
            (ObservedGpuOwner::Transitioning, "a switch is running")
        }
        Owner::Linux => (ObservedGpuOwner::Host, "with Linux"),
        Owner::Vfio => (ObservedGpuOwner::Guest, "on VFIO, ready for a VM"),
        Owner::Vm => (ObservedGpuOwner::Guest, "in use by a VM"),
        Owner::Mixed => (ObservedGpuOwner::Unknown, "split between Linux and VFIO"),
        Owner::Nobody => (ObservedGpuOwner::Unknown, "without a usable driver"),
    };
    let role = match gpu.role {
        Role::Host => "host GPU",
        Role::Primary => "primary GPU",
        Role::Unconfirmed => "role not confirmed",
    };
    let drivers = gpu
        .drivers
        .iter()
        .map(|(address, _, driver)| {
            format!(
                "{} {}",
                clean(address),
                clean(driver.as_deref().unwrap_or("none"))
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    Ok(OwnershipReport {
        owner,
        detail: format!("{role}, {state}; {drivers}"),
        unsettled: status.unfinished().or_else(|| {
            (gpu.owner == Owner::Linux && status.recorded == Some(Position::Vm)).then(|| {
                "DynamicGPU's record says that the GPU is on the VM side, but Linux drivers are bound.".into()
            })
        }),
    })
}

// The response of `switch-to-vm --json` and `switch-to-host --json`. Every
// value that Veyron does not know makes the whole response unusable.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Ready,
    Completed,
    Refused,
    Unauthorized,
    Usage,
    RolledBack,
    NeedsAttention,
    RebootRequired,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AuthorizationState {
    Accepted,
    NotRequired,
    Missing,
    Invalid,
    Mismatch,
    NotChecked,
}

#[derive(Debug, Deserialize)]
struct Authorization {
    state: AuthorizationState,
    accepted: bool,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Problem {
    code: String,
    message: String,
    details: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Verification {
    performed: bool,
    passed: Option<bool>,
    problems: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Rollback {
    attempted: bool,
    succeeded: Option<bool>,
    problems: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Assignment {
    gpu: Option<String>,
    owner: Option<Owner>,
}

#[derive(Debug, Deserialize)]
struct Record {
    position: Option<Position>,
}

/// `dynamicgpu.switch.v1`, as far as Veyron reads it.
#[derive(Debug, Deserialize)]
pub(super) struct Response {
    schema: String,
    operation: String,
    authorization: Authorization,
    result: Outcome,
    started: bool,
    succeeded: bool,
    exit_code: i32,
    error: Option<Problem>,
    verification: Verification,
    rollback: Rollback,
    assignment: Option<Assignment>,
    record: Option<Record>,
    advice: Vec<String>,
}

impl Response {
    /// The response, if it is one that this Veyron knows, for this command.
    pub(super) fn read(
        text: &str,
        direction: TransferDirection,
        exit: Option<i32>,
    ) -> std::result::Result<Self, String> {
        // The format is checked first, so a newer one is named as such.
        let value: serde_json::Value = serde_json::from_str(text)
            .map_err(|error| format!("its answer is not valid JSON ({error})"))?;
        match value.get("schema").and_then(|schema| schema.as_str()) {
            Some(SCHEMA) => {}
            Some(other) => {
                return Err(format!(
                    "it answered in the format \"{}\", which this Veyron does not know",
                    clean(other)
                ))
            }
            None => return Err("its answer names no format".into()),
        }
        let response: Self = serde_json::from_value(value)
            .map_err(|error| format!("its answer does not match {SCHEMA} ({error})"))?;
        if response.schema != SCHEMA || response.operation != command(direction) {
            return Err(format!(
                "it answered for \"{}\" instead of {}",
                clean(&response.operation),
                command(direction)
            ));
        }
        if exit != Some(response.exit_code) {
            return Err(format!(
                "its answer says exit code {}, but it ended with {}",
                response.exit_code,
                exit.map_or_else(|| "a signal".to_string(), |code| code.to_string())
            ));
        }
        Ok(response)
    }

    /// Everything DynamicGPU said about why, for people.
    fn explain(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(error) = &self.error {
            parts.push(clean(&error.message));
            parts.extend(
                error
                    .details
                    .iter()
                    .map(|line| clean(line))
                    .filter(|line| *line != clean(&error.message)),
            );
        }
        if let (false, Some(message)) = (self.authorization.accepted, &self.authorization.message) {
            let message = clean(message);
            if !parts.contains(&message) {
                parts.push(message);
            }
        }
        parts.extend(self.verification.problems.iter().map(|line| clean(line)));
        parts.extend(
            self.rollback
                .problems
                .iter()
                .map(|line| format!("Rollback: {}", clean(line))),
        );
        let mut text = parts.join(". ");
        if let Some(error) = &self.error {
            text = format!("{text} (DynamicGPU: {})", clean(&error.code));
        }
        let advice: Vec<String> = self.advice.iter().map(|line| clean(line)).collect();
        if !advice.is_empty() {
            text = format!("{text}. {}", advice.join(". "));
        }
        text
    }

    fn position(&self) -> Option<Position> {
        self.record.as_ref().and_then(|record| record.position)
    }

    fn owner(&self) -> Option<Owner> {
        self.assignment
            .as_ref()
            .and_then(|assignment| assignment.owner)
    }

    fn assigned(&self) -> Option<&str> {
        self.assignment
            .as_ref()
            .and_then(|assignment| assignment.gpu.as_deref())
    }

    /// The decision, from the fields of the response only. `gpu` is the
    /// primary GPU that the review showed and the authorization named.
    fn judge(&self, direction: TransferDirection, gpu: &PciAddress) -> TransferEnd {
        let why = self.explain();
        let unknown = |what: &str| TransferEnd::Unknown {
            detail: if why.is_empty() {
                what.to_string()
            } else {
                format!("{what}: {why}")
            },
        };
        let (wanted, owners): (Position, &[Owner]) = match direction {
            TransferDirection::ToGuest => (Position::Vm, &[Owner::Vfio, Owner::Vm]),
            TransferDirection::ToHost => (Position::Host, &[Owner::Linux]),
        };
        match self.result {
            Outcome::Completed => {
                let verified = self.verification.performed && self.verification.passed == Some(true);
                let recorded = self.position() == Some(wanted);
                let owned = self.owner().is_some_and(|owner| owners.contains(&owner))
                    && self.assigned().and_then(|address| PciAddress::parse(address).ok())
                        == Some(gpu.clone());
                let authorized = self.authorization.accepted
                    && self.authorization.state == AuthorizationState::Accepted;
                match (self.succeeded, verified, recorded, owned) {
                    (true, true, true, true) if authorized && self.error.is_none() => TransferEnd::Completed {
                        detail: format!(
                            "DynamicGPU verified the result, and its record shows the GPU {}",
                            match direction {
                                TransferDirection::ToGuest => "on the virtual machine side",
                                TransferDirection::ToHost => "back on Linux",
                            }
                        ),
                    },
                    (false, ..) => unknown("DynamicGPU moved the GPU, but its saved record does not agree"),
                    (_, false, ..) => unknown("DynamicGPU reports success without a passed verification"),
                    _ => unknown("DynamicGPU reports success, but its record or the GPU's owner disagrees"),
                }
            }
            Outcome::Unauthorized if !self.started => TransferEnd::NotStarted {
                detail: match self.authorization.state {
                    AuthorizationState::Mismatch => format!(
                        "DynamicGPU's confirmed primary GPU is no longer {gpu}, the GPU you reviewed. Review the transfer again: {why}"
                    ),
                    _ => format!("DynamicGPU did not accept Veyron's authorization: {why}"),
                },
            },
            // Nothing was changed, as long as DynamicGPU agrees that it did not start.
            Outcome::Refused | Outcome::Usage if !self.started => {
                TransferEnd::NotStarted { detail: why }
            }
            Outcome::RolledBack => {
                let back = self.rollback.attempted
                    && self.rollback.succeeded == Some(true)
                    && self.position() == Some(Position::Host)
                    && self.owner() == Some(Owner::Linux);
                match back {
                    true => TransferEnd::RolledBack { detail: why },
                    false => unknown("DynamicGPU reports a rollback that its record does not confirm"),
                }
            }
            Outcome::NeedsAttention => unknown("The switch failed and the GPU needs attention"),
            Outcome::RebootRequired => {
                unknown("A GPU driver is stuck. Restart the computer; do not try again")
            }
            Outcome::Interrupted => unknown("DynamicGPU stopped part-way"),
            Outcome::Refused | Outcome::Unauthorized | Outcome::Usage | Outcome::Ready => {
                unknown("DynamicGPU gave an answer that does not fit a switch")
            }
        }
    }
}

/// What the launcher and DynamicGPU printed during a switch.
#[derive(Debug, Default)]
pub(super) struct Report {
    started: bool,
    refused: Option<String>,
    /// Everything DynamicGPU printed, which should be one JSON object.
    output: Vec<String>,
}

impl Output for Report {
    fn line(&mut self, line: &str, progress: &mut dyn FnMut(String)) {
        if !self.started && line == "VEYRON_STARTED" {
            self.started = true;
            progress("DynamicGPU is switching the GPU".into());
        } else if let Some(reason) = line.strip_prefix("VEYRON_REFUSED ") {
            self.refused = Some(clean(reason));
        } else if self.started {
            self.output.push(line.to_string());
        }
    }

    fn started(&self) -> bool {
        self.started
    }
}

impl Report {
    /// The JSON object, from its first `{` to its last `}`, or to the end if
    /// it was cut off; and the other text printed around it, which DynamicGPU
    /// should not print in this mode.
    fn split(&self) -> (Option<String>, Vec<String>) {
        let text = self.output.join("\n");
        let Some(first) = text.find('{') else {
            return (None, stray(&text));
        };
        let last = text.rfind('}').filter(|last| *last > first);
        let end = last.map_or(text.len(), |last| last + 1);
        let around = format!("{}\n{}", &text[..first], &text[end..]);
        (Some(text[first..end].to_string()), stray(&around))
    }

    /// The response decides. Without a usable one, DynamicGPU's saved record
    /// is read, and only an unchanged GPU counts as not started.
    pub(super) fn judge(
        &self,
        exit: ExitStatus,
        direction: TransferDirection,
        gpu: &PciAddress,
        status: impl FnOnce() -> std::result::Result<Status, String>,
    ) -> TransferEnd {
        if let Some(reason) = &self.refused {
            return TransferEnd::NotStarted {
                detail: reason.clone(),
            };
        }
        if !self.started {
            return match exit.code() {
                Some(126) => TransferEnd::NotStarted {
                    detail: "the authorization was cancelled".into(),
                },
                Some(127) => TransferEnd::NotStarted {
                    detail: "the authorization was not given".into(),
                },
                Some(_) => TransferEnd::NotStarted {
                    detail: format!("DynamicGPU was not started ({exit})"),
                },
                None => TransferEnd::Unknown {
                    detail: format!("the authorization ended unexpectedly ({exit})"),
                },
            };
        }
        let (answer, stray) = self.split();
        let problem = match answer {
            None => format!("DynamicGPU ended without an answer ({exit})"),
            Some(text) => match Response::read(&text, direction, exit.code()) {
                Ok(response) => return response.judge(direction, gpu),
                Err(problem) => format!("DynamicGPU's answer cannot be used: {problem}"),
            },
        };
        let problem = match stray.is_empty() {
            true => problem,
            false => format!("{problem}. It printed: {}", stray.join(" / ")),
        };
        judge_by_record(problem, direction, status())
    }
}

/// Up to five lines of text that is not part of the answer, for people.
fn stray(text: &str) -> Vec<String> {
    text.lines()
        .map(clean)
        .filter(|line| !line.trim().is_empty())
        .take(5)
        .collect()
}

/// Without an answer, the saved record shows how far DynamicGPU got. It is
/// never taken as a success: only the answer carries the verification.
fn judge_by_record(
    problem: String,
    direction: TransferDirection,
    after: std::result::Result<Status, String>,
) -> TransferEnd {
    let after = match after {
        Ok(after) => after,
        Err(error) => {
            return TransferEnd::Unknown {
                detail: format!("{problem}. Its state could not be read either: {error}"),
            }
        }
    };
    if let Some(unfinished) = after.unfinished() {
        return TransferEnd::Unknown {
            detail: format!("{problem}. {unfinished}"),
        };
    }
    let owner = after.primary().map(|gpu| gpu.owner);
    let unchanged = match direction {
        TransferDirection::ToGuest => {
            matches!(after.recorded, None | Some(Position::Host)) && owner == Some(Owner::Linux)
        }
        TransferDirection::ToHost => {
            after.recorded == Some(Position::Vm) && owner == Some(Owner::Vfio)
        }
    };
    match unchanged {
        true => TransferEnd::NotStarted {
            detail: format!(
                "{problem}. Its record and the drivers show that the GPU was not changed"
            ),
        },
        false => TransferEnd::Unknown {
            detail: after.with_advice(format!(
                "{problem}. Its record shows {}, which is not confirmed",
                match after.recorded {
                    None => "no switch".to_string(),
                    Some(position) => format!("{position:?}").to_lowercase(),
                }
            )),
        },
    }
}
