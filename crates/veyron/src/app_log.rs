//! The application log, and what happens when Veyron cannot start.
//!
//! Veyron is normally started from the application menu, where nobody sees
//! standard error. Startup failures and crashes are therefore also written to
//! `$XDG_STATE_HOME/veyron/veyron.log` (by default `~/.local/state/veyron`),
//! and a startup failure is shown as a desktop notification, which works even
//! when no window can be opened.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The application id: the name of the desktop entry and of the icon.
pub const APP_ID: &str = "io.github.wessobesso.Veyron";

/// Older lines move to `veyron.log.1` when the log grows past this.
const LIMIT: u64 = 512 * 1024;

/// `$XDG_STATE_HOME/veyron/veyron.log`.
pub fn path() -> Option<PathBuf> {
    let set = |key: &str| std::env::var_os(key).filter(|value| !value.is_empty());
    let state = set("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| Some(PathBuf::from(set("HOME")?).join(".local/state")))?;
    Some(state.join("veyron").join("veyron.log"))
}

/// Start the log for this run, and record crashes in it.
pub fn start() {
    if let Some(path) = path() {
        rotate(&path);
    }
    write(&format!(
        "Veyron {} started (pid {})",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    ));
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        write(&format!(
            "crash in thread {}: {info}",
            thread.name().unwrap_or("unnamed")
        ));
        previous(info);
    }));
}

/// Append one line with the time. Failures to log are ignored: the log must
/// never stop the application.
pub fn write(line: &str) {
    let Some(path) = path() else {
        return;
    };
    if let Some(folder) = path.parent() {
        let _ = fs::create_dir_all(folder);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{} {line}", seconds());
    }
}

fn rotate(path: &Path) {
    if fs::metadata(path).is_ok_and(|metadata| metadata.len() > LIMIT) {
        let _ = fs::rename(path, path.with_extension("log.1"));
    }
}

fn seconds() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    format!("[{}]", crate::diagnostics::utc(now))
}

/// Tell the user that Veyron could not start: on standard error, in the log,
/// and as a desktop notification.
pub fn startup_failed(message: &str) {
    eprintln!("{message}");
    write(message);
    let mut body = message
        .lines()
        .map(|line| line.trim_start_matches("veyron: "))
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(path) = path() {
        body.push_str(&format!("\n\nDetails are in {}.", path.display()));
    }
    if let Err(error) = notify("Veyron could not start", &body) {
        write(&format!("the desktop notification failed too: {error}"));
    }
}

/// A desktop notification through `org.freedesktop.Notifications`.
fn notify(summary: &str, body: &str) -> zbus::Result<()> {
    let connection = zbus::blocking::Connection::session()?;
    let hints: HashMap<&str, zbus::zvariant::Value<'_>> =
        HashMap::from([("desktop-entry", APP_ID.into()), ("urgency", 2u8.into())]);
    connection.call_method(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        Some("org.freedesktop.Notifications"),
        "Notify",
        &(
            "Veyron",
            0u32,
            APP_ID,
            summary,
            body,
            Vec::<&str>::new(),
            hints,
            -1i32,
        ),
    )?;
    Ok(())
}

/// What `veyron --help` prints.
pub fn help() -> String {
    format!(
        "Veyron {version} — desktop virtualization manager for QEMU/KVM and libvirt

Usage: veyron [--help | --version | --system-check]

Start Veyron from the application menu, or run `veyron` without options.
--system-check prints the System Check (what is installed, what is missing,
and how to fix it) without opening a window. It changes nothing.

Files:
  Preferences, templates   $XDG_CONFIG_HOME/veyron   (~/.config/veyron)
  GPU transfer records, log $XDG_STATE_HOME/veyron   (~/.local/state/veyron)
  Disks for qemu:///session $XDG_DATA_HOME/veyron    (~/.local/share/veyron)

Help > System Check in Veyron shows what is installed and what is missing.",
        version = env!("CARGO_PKG_VERSION")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_follows_the_state_directory() {
        let path = path().unwrap();
        assert!(path.ends_with("veyron/veyron.log"), "{}", path.display());
        assert!(path.is_absolute());
    }

    #[test]
    fn the_log_is_rotated_when_it_is_large() {
        let folder = std::env::temp_dir().join(format!("veyron-log-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let log = folder.join("veyron.log");
        fs::write(&log, vec![b'x'; LIMIT as usize + 1]).unwrap();
        rotate(&log);
        assert!(!log.exists());
        assert!(folder.join("veyron.log.1").exists());
        fs::remove_dir_all(&folder).unwrap();
    }

    /// The source release leaves the PKGBUILD out, because the PKGBUILD contains
    /// its checksum. A checkout must have it.
    fn pkgbuild(root: &Path) -> Option<String> {
        let text = fs::read_to_string(root.join("packaging/arch/PKGBUILD")).ok();
        assert!(
            text.is_some() || !root.join(".git").exists(),
            "no PKGBUILD in this checkout"
        );
        text
    }

    /// The desktop entry, metainfo, icon, and PKGBUILD must agree with the
    /// code, or the menu, the window icon, or the release notes go wrong.
    #[test]
    fn release_files_agree_with_the_code() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |path: &str| fs::read_to_string(root.join(path)).unwrap();
        let desktop = read(&format!("data/{APP_ID}.desktop"));
        assert!(desktop.contains(&format!("Icon={APP_ID}\n")));
        assert!(desktop.contains(&format!("StartupWMClass={APP_ID}\n")));
        assert!(desktop.contains("Exec=veyron\n"));
        assert!(root
            .join(format!("data/icons/hicolor/scalable/apps/{APP_ID}.svg"))
            .is_file());
        let metainfo = read(&format!("data/{APP_ID}.metainfo.xml"));
        assert!(metainfo.contains(&format!("<id>{APP_ID}</id>")));
        let newest = metainfo
            .split("<release version=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .unwrap();
        assert_eq!(
            newest,
            env!("CARGO_PKG_VERSION"),
            "newest release in the metainfo"
        );
        assert!(read("CHANGELOG.md").contains(&format!("## {}", env!("CARGO_PKG_VERSION"))));
        let Some(pkgbuild) = pkgbuild(&root) else {
            return;
        };
        assert!(pkgbuild.contains(&format!("\npkgver={}\n", env!("CARGO_PKG_VERSION"))));
        assert!(pkgbuild.contains(&format!("local id={APP_ID}\n")));
    }

    /// The package contains DynamicGPU's release where DynamicGPU's own
    /// package puts it, replaces that package instead of adding a second
    /// copy, and carries its license.
    #[test]
    fn the_package_contains_dynamicgpu() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
        let Some(pkgbuild) = pkgbuild(&root) else {
            return;
        };
        let value = |name: &str| {
            pkgbuild
                .lines()
                .find_map(|line| line.strip_prefix(&format!("{name}=")))
                .unwrap_or_else(|| panic!("{name} in the PKGBUILD"))
                .to_string()
        };
        let tag = value("_dynamicgpu_tag");
        for line in [
            "install -Dm755 target/release/dynamicgpu \"$pkgdir/usr/bin/dynamicgpu\"",
            "provides=(\"dynamicgpu=$_dynamicgpu_version\")",
            "conflicts=('dynamicgpu')",
            "install -Dm644 LICENSE \"$pkgdir/usr/share/licenses/$pkgname/DynamicGPU-LICENSE\"",
            "https://github.com/wessobesso/Dynamic_GPU/releases/download/v$_dynamicgpu_tag/dynamicgpu-$_dynamicgpu_tag.tar.gz",
            "license=('GPL-3.0-or-later' 'MIT' 'BSD-2-Clause-Patent')",
            "$pkgdir/usr/share/licenses/$pkgname/secure-boot-certificates-LICENSE",
        ] {
            assert!(pkgbuild.contains(line), "{line}");
        }
        // DynamicGPU stays able to stop a removal while a VM has the GPU.
        assert!(pkgbuild.contains("s/^Target = dynamicgpu$/Target = $pkgname/"));
        assert!(read("packaging/arch/veyron.install").contains("dynamicgpu setup remove"));
        // Built as released, and never with the one-laptop scripts.
        assert!(!pkgbuild.contains("--features"));
        assert!(!pkgbuild.contains("reports/r0/_run"));
        // Both sources are pinned, with real checksums.
        let sums = pkgbuild.split("sha256sums=(").nth(1).unwrap();
        for n in [1, 3] {
            let sum = sums.split('\'').nth(n).unwrap();
            let hex = sum.len() == 64 && sum.chars().all(|c| c.is_ascii_hexdigit());
            assert!(hex && sum.chars().any(|c| c != '0'), "checksum: {sum}");
        }
        // The documentation names the DynamicGPU release that is packaged.
        for document in [
            "README.md",
            "docs/INSTALL.md",
            "docs/DYNAMICGPU_INTEGRATION.md",
            "CHANGELOG.md",
        ] {
            assert!(
                read(document).contains(&format!("DynamicGPU {tag}")),
                "{document}"
            );
        }
    }

    #[test]
    fn help_names_the_data_folders() {
        let text = help();
        assert!(text.contains(env!("CARGO_PKG_VERSION")));
        assert!(text.contains("~/.config/veyron"));
        assert!(text.contains("System Check"));
    }
}
