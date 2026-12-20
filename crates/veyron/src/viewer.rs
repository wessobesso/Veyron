use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use veyron_core::error::{Error, Result};
use veyron_core::vm::{ConsoleEndpoint, ConsoleProtocol};

/// Compatible external graphical console viewer discovered on PATH.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleViewer {
    pub name: &'static str,
    pub path: PathBuf,
}

impl ConsoleViewer {
    pub fn discover(protocol: ConsoleProtocol) -> Result<Self> {
        Self::discover_in(protocol, env::var_os("PATH").as_deref().unwrap_or_default())
    }

    pub fn discover_in(protocol: ConsoleProtocol, path: &std::ffi::OsStr) -> Result<Self> {
        for candidate in candidates(protocol) {
            if let Some(found) = find_in_path(candidate, path) {
                return Ok(Self {
                    name: candidate,
                    path: found,
                });
            }
        }
        Err(Error::ConsoleUnavailable(format!(
            "no compatible {} viewer is installed; install virt-viewer or another supported client",
            protocol.label()
        )))
    }

    pub fn launch(&self, endpoint: &ConsoleEndpoint, title: &str) -> Result<()> {
        let uri = endpoint.connection_uri()?;
        let mut command = Command::new(&self.path);
        match self.name {
            "spicy" => {
                command.arg(format!("--uri={uri}"));
                command.arg(format!("--title={title}"));
            }
            "gvncviewer" => {
                let host = endpoint
                    .host
                    .as_deref()
                    .filter(|value| !value.is_empty())
                    .unwrap_or("127.0.0.1");
                let port = endpoint.port.ok_or_else(|| {
                    Error::ConsoleUnavailable("VNC console port is not assigned yet".into())
                })?;
                let display = if port >= 5900 { port - 5900 } else { port };
                command.arg(format!("{host}:{display}"));
            }
            _ => {
                command.arg("--title").arg(title);
                command.arg(&uri);
            }
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| {
                Error::ConsoleUnavailable(format!("could not launch {}: {err}", self.name))
            })?;
        Ok(())
    }
}

fn candidates(protocol: ConsoleProtocol) -> &'static [&'static str] {
    match protocol {
        ConsoleProtocol::Spice => &["remote-viewer", "spicy"],
        ConsoleProtocol::Vnc => &["remote-viewer", "gvncviewer", "vncviewer"],
    }
}

fn find_in_path(binary: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    env::split_paths(path).find_map(|dir| {
        let candidate = dir.join(binary);
        if is_executable(&candidate) {
            Some(candidate)
        } else {
            None
        }
    })
}

fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn spice() -> ConsoleEndpoint {
        ConsoleEndpoint {
            protocol: ConsoleProtocol::Spice,
            host: Some("127.0.0.1".into()),
            port: Some(5900),
            tls_port: None,
            socket: None,
            password_protected: false,
        }
    }

    #[test]
    fn missing_viewer_is_reported() {
        let error = ConsoleViewer::discover_in(ConsoleProtocol::Spice, "".as_ref()).unwrap_err();
        assert!(matches!(error, Error::ConsoleUnavailable(_)));
        assert!(error.to_string().contains("no compatible SPICE viewer"));
    }

    #[test]
    fn discovers_remote_viewer_from_path() {
        let dir = std::env::temp_dir().join(format!("veyron-viewer-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("remote-viewer");
        fs::write(&binary, "#!/bin/sh\nexit 0\n").unwrap();
        let mut permissions = fs::metadata(&binary).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&binary, permissions).unwrap();

        let viewer =
            ConsoleViewer::discover_in(ConsoleProtocol::Vnc, dir.as_os_str()).expect("viewer");
        assert_eq!(viewer.name, "remote-viewer");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn launch_failure_is_reported_without_secrets() {
        let viewer = ConsoleViewer {
            name: "remote-viewer",
            path: PathBuf::from("/definitely/missing/veyron-viewer"),
        };
        let mut endpoint = spice();
        endpoint.password_protected = true;
        let error = viewer.launch(&endpoint, "guest").unwrap_err();
        let message = error.to_string();
        assert!(matches!(error, Error::ConsoleUnavailable(_)));
        assert!(!message.contains("secret"));
        assert!(!message.contains("passwd"));
    }
}
