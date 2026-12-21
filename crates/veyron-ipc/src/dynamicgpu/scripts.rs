//! The transfer scripts of DynamicGPU.
//!
//! The scripts in `reports/r0` move the GPU between the host and `vfio-pci`.
//! They contain every check, the recovery, and the verification, and they are
//! the only way of switching that has moved a real GPU. They are made for one
//! computer: an Intel laptop with an NVIDIA GPU. Veyron runs them unchanged and
//! as root, and reads the milestones that they print.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use veyron_core::error::Result;
use veyron_core::gpu::journal::TransferLock;
use veyron_core::ids::PciAddress;
use veyron_core::integration::{
    PreflightCheck, PreflightResult, TransferDirection, TransferEnd, TransferPreflight,
    TransferRequest,
};

use super::{clean, list, require_trusted, same_devices, DynamicGpuProgram, Output, SIMULATED};

/// Starts each review token for the scripts.
pub(super) const TOKEN: &str = "scripts:";
/// The virtual machine of DynamicGPU talks to this service when it starts.
pub(super) const PROXY_UNIT: &str = "nvpcf-proxy.service";
/// Written by the service once a virtual machine can connect. Only root sees it.
const PROXY_READY: &str = "/run/dynamicgpu/nvpcf.sock.ready";

/// Finds the programs started on a GPU with `dynamicgpu run`, as DynamicGPU's
/// own switch does before it changes anything (its `shared/programs.rs`): by
/// the whole entry `DYNAMICGPU_OFFLOAD=<GPU>` in `/proc/<pid>/environ`. A
/// zombie, or a process whose first thread has exited, cannot show its
/// environment; then a thread that still runs is read, and a process without
/// one uses nothing. Any other failure means the process could not be
/// inspected. Sets `started` and `hidden` to "name (PID n), …".
macro_rules! offload_scan {
    () => {
        r#"
thread_state() {
    local stat
    stat=$(cat -- "$1/stat" 2>/dev/null) || return 0
    stat=${stat##*) }
    printf %s "${stat%% *}"
}
# 0: marked, 1: not marked or gone, 2: cannot be inspected
environ_mark() {
    local r t
    grep -qzxF -- "$2" "$1/environ" 2>/dev/null
    r=$?
    [ "$r" -le 1 ] && return "$r"
    [ -d "$1" ] || return 1
    for t in "$1"/task/*; do
        grep -qzxF -- "$2" "$t/environ" 2>/dev/null
        r=$?
        [ "$r" -le 1 ] && return "$r"
        [ -d "$t" ] || continue
        case $(thread_state "$t") in Z|X|x|"") continue ;; esac
        return 2
    done
    return 1
}
offloaded() {
    started= hidden=
    local dir pid name r
    for dir in /proc/[0-9]*; do
        pid=${dir#/proc/}
        [ "$pid" = "$$" ] && continue
        environ_mark "$dir" "DYNAMICGPU_OFFLOAD=$1"
        r=$?
        [ "$r" = 1 ] && continue
        name=$(cat -- "$dir/comm" 2>/dev/null) || name=unknown
        case $r in
            0) started="${started:+$started, }$name (PID $pid)" ;;
            2) hidden="${hidden:+$hidden, }$name (PID $pid)" ;;
        esac
    done
}
"#
    };
}
#[cfg(test)]
pub(super) use offload_scan;

/// Runs as root, with the lock as standard input.
///
/// It runs exactly the reviewed script. The scripts refuse to run twice until
/// somebody moved the files of the last run away, so this archives them.
///
/// The script has to stay a child of this shell. `pkexec` lets the kernel end
/// this shell when the calling thread of Veyron ends, but not its children.
/// Its own session keeps the terminal of Veyron away from it: the script calls
/// `sudo`, which would otherwise run as a background job of that terminal.
///
/// The scripts know nothing of `dynamicgpu run`, so this takes DynamicGPU's
/// lock exclusively, as DynamicGPU's own switch does: `run` holds it shared
/// from before its checks until its program has started. The script inherits
/// the lock and keeps it until it ends. Before a transfer to the machine, this
/// then refuses while programs started on the GPU run.
pub(super) const LAUNCHER: &str = concat!(
    offload_scan!(),
    r#"
set -u
script=$1 script_sum=$2 status=$3 status_sum=$4 unit=$5 ready=$6
dgstate=${7:-} gpu=${8:-}
refuse() { echo "VEYRON_REFUSED $*"; exit 98; }
code=$(cat -- "$script" && printf x) || refuse "the transfer script could not be read"
code=${code%x}
[ "$(printf %s "$code" | sha256sum | cut -d' ' -f1)" = "$script_sum" ] \
    || refuse "the transfer script changed since the review"
sum=none
[ -e "$status" ] && sum=$(sha256sum <"$status" | cut -d' ' -f1)
[ "$sum" = "$status_sum" ] || refuse "DynamicGPU ran again since the review"
if [ -n "$dgstate" ] && [ -d "$dgstate" ]; then
    [ -e "$dgstate/lock" ] || (umask 022 && : >>"$dgstate/lock") \
        || refuse "DynamicGPU's lock could not be created"
    exec 9<"$dgstate/lock" || refuse "DynamicGPU's lock could not be opened"
    flock -n -x 9 \
        || refuse "DynamicGPU is busy right now, with a switch or while dynamicgpu run starts a program. Try again in a moment"
fi
if [ -n "$gpu" ]; then
    offloaded "$gpu"
    [ -z "$started" ] \
        || refuse "Programs started on the GPU with dynamicgpu run are still running: $started. Close them first"
    # Only root sees every process. A test copy runs as the user.
    if [ -n "$hidden" ] && [ "$(id -u)" = 0 ]; then
        refuse "Some processes could not be inspected ($hidden), so programs started on the GPU with dynamicgpu run may still be running"
    fi
fi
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
"#
);

/// What is known about one direction of the transfer.
pub(super) struct Contract {
    pub(super) file: &'static str,
    /// Nothing was changed before this milestone.
    first_change: &'static str,
    /// Printed only after the script verified its result.
    passed: &'static str,
}

pub(super) const fn contract(direction: TransferDirection) -> Contract {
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
pub(super) struct Script {
    pub(super) path: PathBuf,
    devices: Vec<PciAddress>,
    /// Written by the script. Its presence stops the next run.
    pub(super) status: PathBuf,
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

/// Both transfer scripts of one copy of DynamicGPU.
#[derive(Debug, Clone)]
pub(super) struct Scripts {
    pub(super) to_guest: Script,
    pub(super) to_host: Script,
    pub(super) simulated: bool,
    /// The DynamicGPU folder that contains them.
    pub(super) root: PathBuf,
    pub(super) version: String,
}

impl Scripts {
    pub(super) fn of(&self, direction: TransferDirection) -> &Script {
        match direction {
            TransferDirection::ToGuest => &self.to_guest,
            TransferDirection::ToHost => &self.to_host,
        }
    }

    /// The functions of the one GPU that they move.
    pub(super) fn devices(&self) -> Vec<PciAddress> {
        self.to_guest.devices.clone()
    }
}

/// The first complete pair of scripts in the places, or why none could be used.
pub(super) fn find(places: &[PathBuf]) -> (Option<Scripts>, Option<String>) {
    let script = contract(TransferDirection::ToGuest).file;
    let mut problem = None;
    // The place may be the folder, or the program somewhere below it.
    for root in places.iter().filter_map(|place| {
        place
            .ancestors()
            .find(|folder| folder.join(script).is_file())
    }) {
        match read(root) {
            Ok(scripts) => return (Some(scripts), None),
            // Another copy may be complete.
            Err(reason) => problem = problem.or(Some(reason)),
        }
    }
    (None, problem)
}

fn read(root: &Path) -> std::result::Result<Scripts, String> {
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
        root: root.to_path_buf(),
        version: version(root),
    })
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

impl DynamicGpuProgram {
    /// Identifies the reviewed script and the state of its last run.
    pub(super) fn token(&self, script: &Script) -> Result<String> {
        let last = if script.status.exists() {
            self.hash(&script.status)?
        } else {
            "none".into()
        };
        Ok(format!("{}-{last}", self.hash(&script.path)?))
    }

    /// Most checks of the scripts need root and run at the start of the
    /// transfer. This reports what can be known before that.
    pub(super) fn preflight_scripts(
        &self,
        scripts: &Scripts,
        request: &TransferRequest,
    ) -> Result<TransferPreflight> {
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
                    "{} runs unchanged and as root, after you authorize it. These scripts are DynamicGPU's physically verified way of switching, made for one computer with an Intel and an NVIDIA GPU.",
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
            Some(format!("{TOKEN}{}", self.token(script)?))
        } else {
            None
        };
        Ok(TransferPreflight { checks, token })
    }

    pub(super) fn transfer_scripts(
        &self,
        scripts: &Scripts,
        request: &TransferRequest,
        token: &str,
        lock: &TransferLock,
        progress: &mut dyn FnMut(String),
    ) -> TransferEnd {
        let not_started = |detail: String| TransferEnd::NotStarted { detail };
        let script = scripts.of(request.direction);
        if !same_devices(&script.devices, &request.devices) {
            return not_started("the script is made for another GPU".into());
        }
        let Some((script_sum, status_sum)) = token.split_once('-') else {
            return not_started("the review is not valid".into());
        };
        let unit = match request.direction {
            TransferDirection::ToGuest if !scripts.simulated => PROXY_UNIT,
            _ => "",
        };
        // A test copy keeps DynamicGPU's state in its own folder, as the
        // simulated program does with SIMULATION_STATE.
        let state = if scripts.simulated {
            scripts.root.join("state")
        } else {
            self.state_folder.clone()
        };
        let scan = match request.direction {
            TransferDirection::ToGuest => script.devices[0].to_string(),
            TransferDirection::ToHost => String::new(),
        };
        let arguments: Vec<OsString> = vec![
            script.path.clone().into(),
            script_sum.into(),
            script.status.clone().into(),
            status_sum.into(),
            unit.into(),
            PROXY_READY.into(),
            state.into(),
            scan.into(),
        ];
        let mut report = Report::default();
        match self.launch(
            scripts.simulated,
            LAUNCHER,
            &arguments,
            lock,
            &mut report,
            progress,
        ) {
            Ok(status) => report.judge(status, request.direction),
            Err(end) => end,
        }
    }
}

/// What a transfer script printed so far.
#[derive(Debug, Default)]
pub(super) struct Report {
    milestones: Vec<String>,
    /// The reason that DynamicGPU or the launcher gives for stopping.
    stopped: Option<String>,
    refused: bool,
    passed: Vec<String>,
    audio_returned: bool,
    proxy_failed: bool,
}

impl Output for Report {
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

    fn started(&self) -> bool {
        !self.milestones.is_empty()
    }
}

impl Report {
    /// Only a verified and complete run counts as a success.
    pub(super) fn judge(&self, status: ExitStatus, direction: TransferDirection) -> TransferEnd {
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
