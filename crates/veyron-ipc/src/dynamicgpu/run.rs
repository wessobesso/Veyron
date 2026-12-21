//! Programs on the primary GPU: `dynamicgpu run -- <program>`.
//!
//! DynamicGPU's `run` refuses as root, takes DynamicGPU's lock shared, checks
//! that Linux has its primary GPU on a driver it knows, removes the desktop's
//! limits to the host GPU from the program's environment, adds the vendor's
//! settings and the mark `DYNAMICGPU_OFFLOAD=<GPU address>`, and then becomes
//! the program. Veyron runs it as the desktop user and adds nothing to the
//! environment: the settings are DynamicGPU's, so they cannot drift apart.
//!
//! Because `run` becomes the program, the process that Veyron started is the
//! program. Veyron knows that it started on the GPU when the mark appears in
//! the environment of that process, which happens only at that moment. If
//! `run` ends first, its exit code says why: 125 for a refusal, 126 if the
//! program could not run, 127 if it was not found, each with one line on
//! standard error that begins with "dynamicgpu run:".

use std::fs::{self, File};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use veyron_core::error::{Error, Result};
use veyron_core::gpu::offload::MARKER;
use veyron_core::integration::{OffloadAvailability, OffloadEnd, OffloadRequest, OffloadStarted};

use super::program::Program;
use super::{clean, DynamicGpuProgram, State, PROGRAM};

/// The exit codes of `env`, which `run` uses for its own failures.
const REFUSED: i32 = 125;
const CANNOT_RUN: i32 = 126;
const NOT_FOUND: i32 = 127;
/// Starts every line that `run` itself writes.
const PREFIX: &str = "dynamicgpu run: ";

/// Whether `run` can be used with what the last probe found.
pub(super) fn availability(state: &State) -> OffloadAvailability {
    let unavailable = |reason: String| OffloadAvailability::Unavailable { reason };
    match (&state.program, &state.scripts) {
        (Some(program), _) if program.can_run => OffloadAvailability::Available {
            program: program.describe(),
            simulated: program.simulated,
        },
        (Some(program), _) => unavailable(format!(
            "{} has no run command, which starts programs on the GPU. Update DynamicGPU to a version that has dynamicgpu run.",
            program.describe()
        )),
        (None, Some(_)) => unavailable(
            "Only DynamicGPU's transfer scripts were found. Starting programs on the GPU needs its dynamicgpu program, in any build: build or install it, or choose its folder in Preferences > GPU.".into(),
        ),
        (None, None) => unavailable(format!(
            "Starting programs on the GPU needs DynamicGPU's {PROGRAM} program. {}",
            state.availability.describe()
        )),
    }
}

/// Where a program runs from: the folder of a program given by its path, so
/// that it finds the files next to it, or the home folder.
fn working_folder(program: &str, home: Option<PathBuf>) -> Result<PathBuf> {
    if !program.contains('/') {
        return Ok(home.unwrap_or_else(|| PathBuf::from("/")));
    }
    let path = Path::new(program);
    if !path.is_absolute() {
        return Err(Error::OffloadRefused(format!(
            "{program} is not a full path; give a path that starts with / or ~/, or a program name from PATH"
        )));
    }
    Ok(path
        .parent()
        .filter(|folder| folder.is_dir())
        .unwrap_or(Path::new("/"))
        .to_path_buf())
}

/// "vkcube" for "/usr/bin/vkcube".
fn short_name(program: &str) -> String {
    let name = program.rsplit('/').next().unwrap_or(program);
    clean(if name.is_empty() { program } else { name })
}

/// Whether the environment of process `pid` carries the mark for `gpu`. The
/// process is Veyron's own child, so reading it needs no permission.
fn marked(pid: u32, gpu: &str) -> bool {
    let wanted = format!("{MARKER}={gpu}");
    fs::read(format!("/proc/{pid}/environ")).is_ok_and(|environment| {
        environment
            .split(|&byte| byte == 0)
            .any(|entry| entry == wanted.as_bytes())
    })
}

fn end_of(status: ExitStatus) -> OffloadEnd {
    match (status.code(), status.signal()) {
        (Some(code), _) => OffloadEnd::Exited(code),
        (None, Some(signal)) => OffloadEnd::Signalled(signal),
        (None, None) => OffloadEnd::Unknown(status.to_string()),
    }
}

/// The line that `run` wrote about its own failure, if it wrote one. Read
/// from the start, wherever the program left the shared position.
fn own_message(output: &File) -> Option<String> {
    let mut text = vec![0; 64 * 1024];
    let count = output.read_at(&mut text, 0).ok()?;
    String::from_utf8_lossy(&text[..count])
        .lines()
        .find_map(|line| line.strip_prefix(PREFIX))
        .map(clean)
}

/// A file that nobody else can find, for when there is no output folder.
/// DynamicGPU's refusals must still be read.
fn hidden_file() -> Option<File> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let path = std::env::temp_dir().join(format!(
        "veyron-run-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .ok()?;
    let _ = fs::remove_file(&path);
    Some(file)
}

impl DynamicGpuProgram {
    /// A file for the program's output, emptied for each start of a program
    /// with the same name. Without an output folder, a hidden one.
    fn output_file(&self, name: &str) -> (Option<PathBuf>, Option<File>) {
        match self.named_output_file(name) {
            Some((path, file)) => (Some(path), Some(file)),
            None => (None, hidden_file()),
        }
    }

    fn named_output_file(&self, name: &str) -> Option<(PathBuf, File)> {
        let folder = self.output_folder.as_ref()?;
        fs::create_dir_all(folder).ok()?;
        let safe: String = name
            .chars()
            .map(|letter| {
                if letter.is_alphanumeric() || "-_.".contains(letter) {
                    letter
                } else {
                    '_'
                }
            })
            .collect();
        let path = folder.join(format!("{}.log", safe.trim_start_matches('.')));
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .ok()?;
        Some((path, file))
    }

    pub(super) fn run_program(
        &self,
        program: &Program,
        request: &OffloadRequest,
        ended: Box<dyn FnOnce(OffloadEnd) + Send>,
    ) -> Result<OffloadStarted> {
        let first = request
            .command
            .first()
            .filter(|first| !first.is_empty())
            .ok_or_else(|| Error::OffloadRefused("no program was given".into()))?;
        let folder = working_folder(first, std::env::var_os("HOME").map(PathBuf::from))?;
        let name = short_name(first);
        let (output, file) = self.output_file(&name);
        let (stdout, stderr) = match &file {
            Some(file) => match (file.try_clone(), file.try_clone()) {
                (Ok(out), Ok(err)) => (Stdio::from(out), Stdio::from(err)),
                _ => (Stdio::null(), Stdio::null()),
            },
            None => (Stdio::null(), Stdio::null()),
        };
        let mut command = std::process::Command::new(&program.path);
        command
            .arg("run")
            .arg("--")
            .args(&request.command)
            .current_dir(&folder)
            .envs(self.environment.iter().map(|(key, value)| (key, value)))
            // Set again by DynamicGPU. Without it here, a Veyron that was
            // itself started with dynamicgpu run cannot mistake the launcher
            // for the started program.
            .env_remove(MARKER)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            // Not ended with Veyron, and not by Ctrl+C in Veyron's terminal.
            .process_group(0);
        let mut child = command.spawn().map_err(|error| {
            Error::OffloadRefused(format!("{} could not be run: {error}", program.describe()))
        })?;
        let pid = child.id();
        let gpu = request.gpu.to_string();
        let started = |ended_early: Option<i32>, confirmed: bool| OffloadStarted {
            pid,
            name: name.clone(),
            output: output.clone(),
            ended_early,
            confirmed,
        };
        let deadline = Instant::now() + self.run_timeout;
        loop {
            // Ask first, so that a mark set just before the end is not missed.
            let status = child.try_wait();
            if marked(pid, &gpu) {
                watch(child, ended);
                return Ok(started(None, true));
            }
            match status {
                Ok(Some(status)) => {
                    let failed = matches!(status.code(), Some(REFUSED | CANNOT_RUN | NOT_FOUND));
                    let message = file.as_ref().and_then(own_message);
                    if let (true, Some(message)) = (failed, message) {
                        return Err(Error::OffloadRefused(format!(
                            "DynamicGPU did not start {name}: {message}"
                        )));
                    }
                    // The program ran and has already ended. It may print why.
                    let end = end_of(status);
                    let code = match end {
                        OffloadEnd::Exited(code) => code,
                        _ => -1,
                    };
                    ended(end);
                    return Ok(started(Some(code), false));
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Ok(None) => {
                    // Still checking, or a program that replaced its own
                    // environment. Either way it keeps running.
                    watch(child, ended);
                    return Ok(started(None, false));
                }
                Err(error) => {
                    watch(child, ended);
                    return Err(Error::OffloadRefused(format!(
                        "{name} was started, but Veyron cannot follow it: {error}"
                    )));
                }
            }
        }
    }
}

/// Collect the program when it ends, so that it does not stay a zombie, and
/// say how it ended.
fn watch(mut child: Child, ended: Box<dyn FnOnce(OffloadEnd) + Send>) {
    std::thread::spawn(move || {
        let end = match child.wait() {
            Ok(status) => end_of(status),
            Err(error) => OffloadEnd::Unknown(error.to_string()),
        };
        ended(end);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_run_next_to_their_files() {
        let home = Some(PathBuf::from("/home/someone"));
        assert_eq!(
            working_folder("vkcube", home.clone()).unwrap(),
            Path::new("/home/someone")
        );
        assert_eq!(working_folder("vkcube", None).unwrap(), Path::new("/"));
        assert_eq!(
            working_folder("/usr/bin/env", home.clone()).unwrap(),
            Path::new("/usr/bin")
        );
        // A folder that does not exist is not used.
        assert_eq!(
            working_folder("/nonexistent/furmark", home.clone()).unwrap(),
            Path::new("/")
        );
        let error = working_folder("./furmark", home).unwrap_err().to_string();
        assert!(error.contains("not a full path"), "{error}");
    }

    #[test]
    fn names_are_short_and_safe() {
        assert_eq!(
            short_name("/opt/GravityMark/GravityMark.x64"),
            "GravityMark.x64"
        );
        assert_eq!(short_name("vkcube"), "vkcube");
        assert_eq!(short_name("/usr/bin/"), "/usr/bin/");
    }
}
