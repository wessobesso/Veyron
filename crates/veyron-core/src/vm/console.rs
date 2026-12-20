use crate::error::{Error, Result};
use crate::vm::state::VmPowerState;

/// Graphical console protocol advertised by the hypervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleProtocol {
    Spice,
    Vnc,
}

impl ConsoleProtocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::Spice => "SPICE",
            Self::Vnc => "VNC",
        }
    }

    pub fn uri_scheme(self) -> &'static str {
        match self {
            Self::Spice => "spice",
            Self::Vnc => "vnc",
        }
    }
}

/// Discovered graphical console endpoint. Authentication secrets are never stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleEndpoint {
    pub protocol: ConsoleProtocol,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub tls_port: Option<u16>,
    pub socket: Option<String>,
    pub password_protected: bool,
}

impl ConsoleEndpoint {
    pub fn suitable_state(state: VmPowerState) -> bool {
        matches!(state, VmPowerState::Running | VmPowerState::Paused)
    }

    pub fn require_suitable_state(state: VmPowerState) -> Result<()> {
        if Self::suitable_state(state) {
            Ok(())
        } else {
            Err(Error::InvalidState(
                "a graphical console is available only while the virtual machine is running or paused"
                    .into(),
            ))
        }
    }

    /// Connection target shown to the user. Secrets are omitted.
    pub fn display_target(&self) -> String {
        if let Some(socket) = self.socket.as_deref().filter(|value| !value.is_empty()) {
            return format!("{} unix socket {socket}", self.protocol.label());
        }
        let host = self
            .host
            .as_deref()
            .filter(|value| !value.is_empty())
            .unwrap_or("127.0.0.1");
        if let Some(tls_port) = self.tls_port {
            return format!("{} {host} TLS port {tls_port}", self.protocol.label());
        }
        if let Some(port) = self.port {
            return format!("{} {host}:{port}", self.protocol.label());
        }
        format!("{} console", self.protocol.label())
    }

    /// Viewer URI built from discovered host, port, TLS port, or socket.
    ///
    /// Local sockets and TLS ports are preferred over plain TCP.
    pub fn connection_uri(&self) -> Result<String> {
        if let Some(socket) = self.socket.as_deref().filter(|value| !value.is_empty()) {
            return Ok(format!("{}+unix://{socket}", self.protocol.uri_scheme()));
        }

        let host = connect_host(self.host.as_deref());
        match self.protocol {
            ConsoleProtocol::Spice => {
                if let Some(tls_port) = self.tls_port.filter(|port| *port > 0) {
                    if let Some(port) = self.port.filter(|port| *port > 0) {
                        return Ok(format!("spice://{host}?port={port}&tls-port={tls_port}"));
                    }
                    return Ok(format!("spice://{host}?tls-port={tls_port}"));
                }
                let port = require_port(self.port, "SPICE")?;
                Ok(format!("spice://{host}:{port}"))
            }
            ConsoleProtocol::Vnc => {
                let port = require_port(self.port, "VNC")?;
                Ok(format!("vnc://{host}:{port}"))
            }
        }
    }
}

fn connect_host(host: Option<&str>) -> String {
    match host.map(str::trim).filter(|value| !value.is_empty()) {
        Some("0.0.0.0") | Some("::") | Some("[::]") => "127.0.0.1".into(),
        Some(value) => value.to_string(),
        None => "127.0.0.1".into(),
    }
}

fn require_port(port: Option<u16>, protocol: &str) -> Result<u16> {
    match port {
        Some(port) if port > 0 => Ok(port),
        _ => Err(Error::ConsoleUnavailable(format!(
            "{protocol} console port is not assigned yet"
        ))),
    }
}

pub fn missing_console() -> Error {
    Error::ConsoleUnavailable(
        "no SPICE or VNC graphical console is configured for this virtual machine".into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn socket_is_preferred_over_tcp() {
        let mut endpoint = spice();
        endpoint.socket = Some("/tmp/spice.sock".into());
        endpoint.tls_port = Some(5901);
        assert_eq!(
            endpoint.connection_uri().unwrap(),
            "spice+unix:///tmp/spice.sock"
        );
        assert!(endpoint.display_target().contains("/tmp/spice.sock"));
    }

    #[test]
    fn tls_port_is_preferred_over_plain_spice() {
        let mut endpoint = spice();
        endpoint.tls_port = Some(5901);
        assert_eq!(
            endpoint.connection_uri().unwrap(),
            "spice://127.0.0.1?port=5900&tls-port=5901"
        );
    }

    #[test]
    fn wildcard_listen_address_connects_locally() {
        let mut endpoint = spice();
        endpoint.host = Some("0.0.0.0".into());
        assert_eq!(endpoint.connection_uri().unwrap(), "spice://127.0.0.1:5900");
    }

    #[test]
    fn vnc_uri_uses_discovered_port() {
        let endpoint = ConsoleEndpoint {
            protocol: ConsoleProtocol::Vnc,
            host: Some("127.0.0.1".into()),
            port: Some(5902),
            tls_port: None,
            socket: None,
            password_protected: true,
        };
        assert_eq!(endpoint.connection_uri().unwrap(), "vnc://127.0.0.1:5902");
        assert!(!endpoint.display_target().contains("password"));
    }

    #[test]
    fn console_requires_running_or_paused_state() {
        assert!(ConsoleEndpoint::suitable_state(VmPowerState::Running));
        assert!(ConsoleEndpoint::suitable_state(VmPowerState::Paused));
        assert!(!ConsoleEndpoint::suitable_state(VmPowerState::ShutOff));
        assert!(matches!(
            ConsoleEndpoint::require_suitable_state(VmPowerState::ShutOff),
            Err(Error::InvalidState(_))
        ));
    }
}
