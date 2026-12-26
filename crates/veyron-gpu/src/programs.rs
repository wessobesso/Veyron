//! Programs started on a GPU with DynamicGPU's `dynamicgpu run`.
//!
//! The launcher puts the mark `DYNAMICGPU_OFFLOAD=<GPU address>` into the
//! program's environment, and every process the program starts inherits it.
//! So the whole family is found by reading `/proc/<pid>/environ`, the
//! environment each process was started with. Nothing is written down: a
//! program that has exited or crashed is simply no longer found, the children
//! of a crashed program still are, and a reused process number carries a new
//! environment.
//!
//! This follows DynamicGPU's own tracking (`shared/programs.rs`), including
//! its handling of zombies and of processes whose first thread has exited, so
//! that Veyron and DynamicGPU always agree on what is running.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;

use veyron_core::gpu::offload::MARKER;

/// Linux's "no such process". Reading `environ` gives it, even as root, when
/// the thread behind `/proc/<pid>` has no memory left: a zombie, or a process
/// whose first thread has exited while others still run.
const ESRCH: i32 = 3;

/// What one process turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Seen {
    /// Its environment was read. The GPU addresses it was marked with, if any.
    Marks(Vec<String>),
    /// Exited, or a zombie: no memory and no open files, so it uses nothing.
    Gone,
    /// Its environment could not be read, so it might be marked.
    Unreadable,
}

/// Look at one process, `/proc/<pid>` in `dir`.
pub(crate) fn inspect(dir: &Path) -> Seen {
    inspect_with(dir, &|path| fs::read(path))
}

fn inspect_with(dir: &Path, read: &dyn Fn(&Path) -> io::Result<Vec<u8>>) -> Seen {
    let marks = |environment: Vec<u8>| {
        let prefix = format!("{MARKER}=");
        Seen::Marks(
            environment
                .split(|&byte| byte == 0)
                .filter_map(|entry| entry.strip_prefix(prefix.as_bytes()))
                .map(|value| String::from_utf8_lossy(value).into_owned())
                .collect(),
        )
    };
    match read(&dir.join("environ")) {
        Ok(environment) => marks(environment),
        Err(error) if error.kind() == ErrorKind::NotFound => Seen::Gone,
        // The first thread has no memory. Any other thread that still runs
        // shares the process's memory, and with it the environment.
        Err(error) if error.raw_os_error() == Some(ESRCH) => {
            let mut threads: Vec<String> = fs::read_dir(dir.join("task"))
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|entry| entry.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            threads.sort();
            for thread in threads {
                match read(&dir.join("task").join(thread).join("environ")) {
                    Ok(environment) => return marks(environment),
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) if error.raw_os_error() == Some(ESRCH) => {}
                    Err(_) => return Seen::Unreadable,
                }
            }
            // No thread with memory is left: a zombie, or it has just exited.
            Seen::Gone
        }
        Err(_) if !dir.exists() => Seen::Gone,
        Err(_) => Seen::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::process::{Child, Command};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    const GPU: &str = "0000:02:00.0";

    /// How long to wait for real processes, which a busy computer slows down.
    const LIMIT: Duration = Duration::from_secs(30);

    /// A process directory with the given threads, in its own folder. The
    /// answers stand for what reading each `environ` gives on the real system.
    fn process(threads: &[u32]) -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "veyron-programs-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        for thread in threads {
            fs::create_dir_all(dir.join(format!("proc/7/task/{thread}"))).unwrap();
        }
        dir
    }

    fn answer(text: &'static str) -> io::Result<Vec<u8>> {
        match text {
            "ESRCH" => Err(io::Error::from_raw_os_error(ESRCH)),
            "EACCES" => Err(io::Error::from(ErrorKind::PermissionDenied)),
            "ENOENT" => Err(io::Error::from(ErrorKind::NotFound)),
            environment => Ok(environment.as_bytes().to_vec()),
        }
    }

    fn seen(threads: &[u32], answers: &[(&str, &'static str)]) -> Seen {
        let root = process(threads);
        let answers: BTreeMap<PathBuf, &'static str> = answers
            .iter()
            .map(|(path, text)| (root.join(path), *text))
            .collect();
        let read = |path: &Path| answer(answers[path]);
        let result = inspect_with(&root.join("proc/7"), &read);
        fs::remove_dir_all(root).unwrap();
        result
    }

    fn marked() -> &'static str {
        Box::leak(format!("LANG=C\0{MARKER}={GPU}\0").into_boxed_str())
    }

    #[test]
    fn the_mark_must_be_a_whole_entry() {
        let environment: &'static str = Box::leak(
            format!("NOTE={MARKER}={GPU}\0{MARKER}={GPU}x\0__NV_PRIME_RENDER_OFFLOAD=1\0")
                .into_boxed_str(),
        );
        // Only an entry that starts with the mark counts; its value is the
        // GPU, which is compared in full by the caller.
        assert_eq!(
            seen(&[7], &[("proc/7/environ", environment)]),
            Seen::Marks(vec![format!("{GPU}x")])
        );
        assert_eq!(
            seen(&[7], &[("proc/7/environ", "__NV_PRIME_RENDER_OFFLOAD=1\0")]),
            Seen::Marks(Vec::new())
        );
    }

    #[test]
    fn a_zombie_uses_nothing() {
        // As found on Linux 7.3: environ gives ESRCH, for root as well.
        let result = seen(
            &[7],
            &[
                ("proc/7/environ", "ESRCH"),
                ("proc/7/task/7/environ", "ESRCH"),
            ],
        );
        assert_eq!(result, Seen::Gone);
    }

    #[test]
    fn threads_that_outlive_the_first_one_are_still_read() {
        let answers = [
            ("proc/7/environ", "ESRCH"),
            ("proc/7/task/7/environ", "ESRCH"),
            ("proc/7/task/8/environ", marked()),
        ];
        assert_eq!(seen(&[7, 8], &answers), Seen::Marks(vec![GPU.to_string()]));
        let unmarked = [
            ("proc/7/environ", "ESRCH"),
            ("proc/7/task/7/environ", "ESRCH"),
            ("proc/7/task/8/environ", "LANG=C\0"),
        ];
        assert_eq!(seen(&[7, 8], &unmarked), Seen::Marks(Vec::new()));
    }

    #[test]
    fn other_errors_still_count_as_unreadable() {
        assert_eq!(
            seen(&[7], &[("proc/7/environ", "EACCES")]),
            Seen::Unreadable
        );
        // A thread that cannot be read might be the marked one.
        let answers = [
            ("proc/7/environ", "ESRCH"),
            ("proc/7/task/7/environ", "ESRCH"),
            ("proc/7/task/8/environ", "EACCES"),
        ];
        assert_eq!(seen(&[7, 8], &answers), Seen::Unreadable);
    }

    #[test]
    fn a_process_that_has_exited_is_gone() {
        assert_eq!(seen(&[7], &[("proc/7/environ", "ENOENT")]), Seen::Gone);
        // The whole directory has gone between the listing and the read.
        let read = |_: &Path| Err(io::Error::from(ErrorKind::PermissionDenied));
        assert_eq!(
            inspect_with(Path::new("/nonexistent/proc/7"), &read),
            Seen::Gone
        );
    }

    // How the running kernel shows real processes. Only processes of this
    // test are read, which needs no root.

    fn state(pid: u32) -> Option<String> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(')')?
            .1
            .split_whitespace()
            .next()
            .map(String::from)
    }

    fn start(script: &str, mark: Option<&str>) -> Child {
        let mut command = Command::new("sh");
        command.args(["-c", script]).env_remove(MARKER);
        if let Some(gpu) = mark {
            command.env(MARKER, gpu);
        }
        command.spawn().unwrap()
    }

    fn live(pid: u32) -> Seen {
        inspect(Path::new(&format!("/proc/{pid}")))
    }

    /// While a program is being started, Linux shows its environment as empty
    /// or unreadable for a moment, so each look may need more than one try.
    fn assert_soon(pid: u32, expected: &Seen) {
        let deadline = Instant::now() + LIMIT;
        let mut now = live(pid);
        while now != *expected && Instant::now() < deadline {
            sleep(Duration::from_millis(10));
            now = live(pid);
        }
        assert_eq!(now, *expected);
    }

    #[test]
    fn a_real_zombie_is_gone_not_unreadable() {
        // Not waited for, so it stays a zombie after it exits.
        let mut child = start("exit 0", Some("0000:99:00.0"));
        let pid = child.id();
        let deadline = Instant::now() + LIMIT;
        while state(pid).as_deref() != Some("Z") {
            assert!(Instant::now() < deadline, "no zombie");
            sleep(Duration::from_millis(10));
        }
        let error = fs::read(format!("/proc/{pid}/environ")).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(ESRCH), "{error}");
        assert_eq!(live(pid), Seen::Gone);
        child.wait().unwrap();
        assert_eq!(live(pid), Seen::Gone);
    }

    #[test]
    fn real_children_inherit_the_mark() {
        let gpu = "0000:98:00.0";
        // The shell starts a child that outlives it, as a crashed launcher
        // would leave behind. The child prints its own process number.
        let output = std::env::temp_dir().join(format!("veyron-child-{}", std::process::id()));
        let mut parent = start(
            &format!("sleep 300 & echo $! >{}; wait", output.display()),
            Some(gpu),
        );
        let mut plain = start("sleep 300", None);
        let deadline = Instant::now() + LIMIT;
        let child: u32 = loop {
            if let Some(pid) = fs::read_to_string(&output)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "the child did not start");
            sleep(Duration::from_millis(10));
        };
        assert_soon(parent.id(), &Seen::Marks(vec![gpu.into()]));
        assert_soon(child, &Seen::Marks(vec![gpu.into()]));
        assert_soon(plain.id(), &Seen::Marks(Vec::new()));
        // The parent ends; its child lives on and is still found.
        parent.kill().unwrap();
        parent.wait().unwrap();
        assert_soon(child, &Seen::Marks(vec![gpu.into()]));
        end(child);
        let deadline = Instant::now() + LIMIT;
        while !matches!(live(child), Seen::Gone) {
            assert!(Instant::now() < deadline, "the child did not end");
            sleep(Duration::from_millis(10));
        }
        plain.kill().unwrap();
        plain.wait().unwrap();
        let _ = fs::remove_file(output);
    }

    /// Ends a process that is not a child of this test.
    fn end(pid: u32) {
        let _ = Command::new("kill").arg(pid.to_string()).status();
    }
}
