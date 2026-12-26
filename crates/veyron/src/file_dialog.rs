//! File and folder pickers.
//!
//! The desktop portal comes first: it is the native dialog on KDE, GNOME, and
//! others, and needs no extra program. `kdialog` and `zenity` are fallbacks.

use std::collections::HashMap;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

/// What to choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Folder,
    ImportSource,
    Iso,
    DriverIso,
}

impl Pick {
    fn title(self) -> &'static str {
        match self {
            Self::Folder => "Choose a folder",
            Self::ImportSource => "Choose an import source",
            Self::Iso => "Choose installation media",
            Self::DriverIso => "Choose the disc with VirtIO drivers",
        }
    }

    fn filter(self) -> Option<(&'static str, &'static [&'static str])> {
        match self {
            Self::Folder => None,
            Self::ImportSource => Some((
                "Packed exports, definitions, and disk images",
                &[
                    "*.tar.gz",
                    "*.tgz",
                    "*.tar.zst",
                    "*.tar.xz",
                    "*.tar",
                    "*.xml",
                    "*.qcow2",
                    "*.img",
                    "*.raw",
                    "*.vmdk",
                ],
            )),
            Self::Iso | Self::DriverIso => Some(("ISO images", &["*.iso", "*.ISO"])),
        }
    }
}

/// `Ok(None)` means that the dialog was closed without a choice.
pub type Picked = Result<Option<String>, String>;

/// Show a picker without blocking the event loop. Only one is open at a time.
pub fn browse(pick: Pick, done: impl FnOnce(Picked) + Send + 'static) {
    static OPEN: AtomicBool = AtomicBool::new(false);
    if OPEN.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        let picked = choose(pick);
        OPEN.store(false, Ordering::SeqCst);
        let _ = slint::invoke_from_event_loop(move || done(picked));
    });
}

/// Open a web page in the browser. `done` gets the reason if that failed.
pub fn open_page(url: &'static str, done: impl FnOnce(String) + Send + 'static) {
    std::thread::spawn(move || {
        let portal = || -> zbus::Result<()> {
            let connection = Connection::session()?;
            let opener = Proxy::new(
                &connection,
                "org.freedesktop.portal.Desktop",
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.OpenURI",
            )?;
            let options: HashMap<&str, Value<'_>> = HashMap::new();
            let _: OwnedObjectPath = opener.call("OpenURI", &("", url, options))?;
            Ok(())
        };
        let opened = portal().is_ok()
            || Command::new("xdg-open")
                .arg(url)
                .status()
                .is_ok_and(|status| status.success());
        if !opened {
            let _ = slint::invoke_from_event_loop(move || {
                done(format!("No browser could be opened. The page is {url}"))
            });
        }
    });
}

fn choose(pick: Pick) -> Picked {
    let portal = match portal(pick) {
        Ok(picked) => return picked,
        Err(error) => error,
    };
    for command in [kdialog(pick), zenity(pick)] {
        if let Some(picked) = run(command) {
            return Ok(picked);
        }
    }
    Err(format!(
        "No file dialog is available ({portal}). Type the path instead, or install xdg-desktop-portal, kdialog, or zenity."
    ))
}

/// The outer error means that the portal could not show a dialog at all.
fn portal(pick: Pick) -> zbus::Result<Picked> {
    let connection = Connection::session()?;
    let chooser = Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser",
    )?;

    // The answer can arrive before the call returns, so listen first. The path
    // of the request follows from the token and the name of this connection.
    let token = format!("veyron_{}", uuid_like());
    let sender = connection
        .unique_name()
        .map(|name| name.trim_start_matches(':').replace('.', "_"))
        .unwrap_or_default();
    let request = Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        format!("/org/freedesktop/portal/desktop/request/{sender}/{token}"),
        "org.freedesktop.portal.Request",
    )?;
    let mut responses = request.receive_signal("Response")?;

    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", token.as_str().into());
    options.insert("modal", true.into());
    if pick == Pick::Folder {
        options.insert("directory", true.into());
    }
    if let Some((label, patterns)) = pick.filter() {
        let patterns: Vec<(u32, &str)> = patterns.iter().map(|pattern| (0, *pattern)).collect();
        options.insert(
            "filters",
            vec![(label, patterns), ("All files", vec![(0, "*")])].into(),
        );
    }
    let _: OwnedObjectPath = chooser.call("OpenFile", &("", pick.title(), options))?;

    let Some(message) = responses.next() else {
        return Ok(Err("The file dialog closed without an answer.".into()));
    };
    let body = message.body();
    let (code, results): (u32, HashMap<String, OwnedValue>) = body.deserialize()?;
    Ok(match code {
        0 => results
            .get("uris")
            .and_then(|uris| Vec::<String>::try_from(uris.clone()).ok())
            .and_then(|uris| uris.first().and_then(|uri| path_from_uri(uri)))
            .map(Some)
            .ok_or_else(|| "Only files on this computer can be used.".into()),
        1 => Ok(None),
        _ => Err("The file dialog was closed by the desktop.".into()),
    })
}

fn uuid_like() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    format!("{}_{nanos}", std::process::id())
}

/// Local path of a `file://` URI.
fn path_from_uri(uri: &str) -> Option<String> {
    let path = uri.strip_prefix("file://")?;
    let path = &path[path.find('/')?..];
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            let hex = std::str::from_utf8(tail.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}

fn kdialog(pick: Pick) -> Command {
    let mut command = Command::new("kdialog");
    command.args(["--title", pick.title()]);
    match pick.filter() {
        None => command.args(["--getexistingdirectory", "."]),
        Some((label, patterns)) => command.args([
            "--getopenfilename",
            ".",
            &format!("{}|{label}", patterns.join(" ")),
        ]),
    };
    command
}

fn zenity(pick: Pick) -> Command {
    let mut command = Command::new("zenity");
    command.args(["--file-selection", "--title", pick.title()]);
    match pick.filter() {
        None => command.arg("--directory"),
        Some((label, patterns)) => {
            command.arg(format!("--file-filter={label} | {}", patterns.join(" ")))
        }
    };
    command
}

/// `None` when the program is not installed.
fn run(mut command: Command) -> Option<Option<String>> {
    let output = command.output().ok()?;
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Some((output.status.success() && !path.is_empty()).then_some(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_uris_become_local_paths() {
        assert_eq!(
            path_from_uri("file:///home/a%20b/%C3%A9.iso").as_deref(),
            Some("/home/a b/é.iso")
        );
        assert_eq!(
            path_from_uri("file://localhost/tmp/x").as_deref(),
            Some("/tmp/x")
        );
        assert_eq!(path_from_uri("smb://server/x"), None);
        assert_eq!(path_from_uri("file:///bad%zz"), None);
    }
}
