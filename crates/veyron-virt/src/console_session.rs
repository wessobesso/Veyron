//! Embedded graphical console session over a discovered SPICE or VNC endpoint.

use veyron_core::error::{Error, Result};
use veyron_core::vm::console::{ConsoleEndpoint, ConsoleProtocol};
use veyron_core::vm::display::{ConsoleFrame, ConsoleInput};

use crate::spice::SpiceClient;
use crate::vnc::VncClient;

/// Protocol-neutral embedded console session.
pub enum ConsoleSession {
    Spice(SpiceClient),
    Vnc(VncClient),
}

impl ConsoleSession {
    /// Open an embedded console using Phase 7 endpoint discovery details.
    pub fn connect(endpoint: &ConsoleEndpoint) -> Result<Self> {
        Self::connect_with_password(endpoint, None)
    }

    pub fn connect_with_password(
        endpoint: &ConsoleEndpoint,
        password: Option<&str>,
    ) -> Result<Self> {
        match endpoint.protocol {
            ConsoleProtocol::Spice => Ok(Self::Spice(SpiceClient::connect(endpoint, password)?)),
            ConsoleProtocol::Vnc => Ok(Self::Vnc(VncClient::connect(endpoint, password)?)),
        }
    }

    pub fn frame(&self) -> &ConsoleFrame {
        match self {
            Self::Spice(client) => client.frame(),
            Self::Vnc(client) => client.frame(),
        }
    }

    pub fn poll(&mut self) -> Result<bool> {
        match self {
            Self::Spice(client) => client.poll(),
            Self::Vnc(client) => client.poll(),
        }
    }

    pub fn send_input(&mut self, input: &ConsoleInput) -> Result<()> {
        match self {
            Self::Spice(client) => client.send_input(input),
            Self::Vnc(client) => client.send_input(input),
        }
    }

    /// False while the guest only understands relative movement.
    pub fn absolute_pointer(&self) -> bool {
        match self {
            Self::Spice(client) => client.absolute_pointer(),
            Self::Vnc(client) => client.absolute_pointer(),
        }
    }

    pub fn take_clipboard(&mut self) -> Option<String> {
        match self {
            Self::Spice(client) => client.take_clipboard(),
            Self::Vnc(client) => client.take_clipboard(),
        }
    }

    pub fn request_desktop_size(&mut self, width: u32, height: u32) -> Result<()> {
        match self {
            Self::Spice(client) => client.request_desktop_size(width, height),
            Self::Vnc(client) => client.request_desktop_size(width, height),
        }
    }
}

/// True when a console error is a temporary disconnect that can be retried.
pub fn is_temporary_console_error(error: &Error) -> bool {
    matches!(
        error,
        Error::Interrupted(_) | Error::ConsoleUnavailable(_) | Error::ConnectionFailed(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_console_errors_are_retryable() {
        assert!(is_temporary_console_error(&Error::ConsoleUnavailable(
            "closed".into()
        )));
        assert!(is_temporary_console_error(&Error::Interrupted(
            "timeout".into()
        )));
    }
}
