use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use veyron_core::error::{Error, Result};
use veyron_core::vm::console::ConsoleEndpoint;

/// Blocking console transport used by the embedded SPICE and VNC clients.
pub enum ConsoleStream {
    Tcp(TcpStream),
    Unix(UnixStream),
}

impl ConsoleStream {
    pub fn connect(endpoint: &ConsoleEndpoint) -> Result<Self> {
        if let Some(socket) = endpoint.socket.as_deref().filter(|value| !value.is_empty()) {
            let stream = UnixStream::connect(socket).map_err(|err| {
                Error::ConsoleUnavailable(format!("could not open console socket {socket}: {err}"))
            })?;
            stream
                .set_read_timeout(Some(Duration::from_millis(250)))
                .ok();
            stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
            return Ok(Self::Unix(stream));
        }
        if endpoint.port.filter(|port| *port > 0).is_none()
            && endpoint.tls_port.filter(|port| *port > 0).is_some()
        {
            return Err(Error::ConsoleUnavailable(
                "this console is TLS-only; open the external viewer fallback".into(),
            ));
        }
        let host = match endpoint.host.as_deref().map(str::trim) {
            Some("0.0.0.0") | Some("::") | Some("[::]") | None | Some("") => "127.0.0.1",
            Some(value) => value,
        };
        let port = endpoint
            .port
            .filter(|port| *port > 0)
            .ok_or_else(|| Error::ConsoleUnavailable("console port is not assigned yet".into()))?;
        let address = format!("{host}:{port}");
        let mut last_error = None;
        for candidate in address.to_socket_addrs().map_err(|err| {
            Error::ConsoleUnavailable(format!("could not resolve {address}: {err}"))
        })? {
            match TcpStream::connect_timeout(&candidate, Duration::from_secs(3)) {
                Ok(stream) => {
                    stream.set_nodelay(true).ok();
                    stream
                        .set_read_timeout(Some(Duration::from_millis(250)))
                        .ok();
                    stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
                    return Ok(Self::Tcp(stream));
                }
                Err(err) => last_error = Some(err),
            }
        }
        Err(Error::ConsoleUnavailable(format!(
            "could not connect to {address}: {}",
            last_error
                .map(|err| err.to_string())
                .unwrap_or_else(|| "no address".into())
        )))
    }

    pub fn set_nonblocking_poll(&self) {
        let timeout = Some(Duration::from_millis(20));
        match self {
            Self::Tcp(stream) => {
                stream.set_read_timeout(timeout).ok();
            }
            Self::Unix(stream) => {
                stream.set_read_timeout(timeout).ok();
            }
        }
    }
}

impl Read for ConsoleStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.read(buf),
            Self::Unix(stream) => stream.read(buf),
        }
    }
}

impl Write for ConsoleStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.write(buf),
            Self::Unix(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.flush(),
            Self::Unix(stream) => stream.flush(),
        }
    }
}

pub fn set_timeouts(stream: &ConsoleStream, read: Duration, write: Duration) {
    match stream {
        ConsoleStream::Tcp(stream) => {
            stream.set_read_timeout(Some(read)).ok();
            stream.set_write_timeout(Some(write)).ok();
        }
        ConsoleStream::Unix(stream) => {
            stream.set_read_timeout(Some(read)).ok();
            stream.set_write_timeout(Some(write)).ok();
        }
    }
}

pub fn read_exact(stream: &mut ConsoleStream, buf: &mut [u8]) -> Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        match stream.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(Error::ConsoleUnavailable(
                    "the graphical console closed the connection".into(),
                ));
            }
            Ok(count) => filled += count,
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::TimedOut =>
            {
                if filled == 0 {
                    return Err(Error::Interrupted("console read timed out".into()));
                }
            }
            Err(err) => {
                return Err(Error::ConsoleUnavailable(format!(
                    "console read failed: {err}"
                )));
            }
        }
    }
    Ok(())
}

pub fn read_exact_timeout(
    stream: &mut ConsoleStream,
    buf: &mut [u8],
    timeout: Duration,
) -> Result<bool> {
    match stream {
        ConsoleStream::Tcp(stream) => {
            stream.set_read_timeout(Some(timeout)).ok();
        }
        ConsoleStream::Unix(stream) => {
            stream.set_read_timeout(Some(timeout)).ok();
        }
    }
    let result = read_exact(stream, buf);
    stream.set_nonblocking_poll();
    match result {
        Ok(()) => Ok(true),
        Err(Error::Interrupted(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Keep retrying short poll timeouts until the buffer is filled or the deadline expires.
pub fn read_exact_deadline(
    stream: &mut ConsoleStream,
    buf: &mut [u8],
    timeout: Duration,
) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    let mut filled = 0;
    while filled < buf.len() {
        match stream.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(Error::ConsoleUnavailable(
                    "the graphical console closed the connection".into(),
                ));
            }
            Ok(count) => filled += count,
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::TimedOut =>
            {
                if std::time::Instant::now() >= deadline {
                    return Err(Error::Interrupted("console read timed out".into()));
                }
            }
            Err(err) => {
                return Err(Error::ConsoleUnavailable(format!(
                    "console read failed: {err}"
                )));
            }
        }
    }
    Ok(())
}

pub fn write_all(stream: &mut ConsoleStream, buf: &[u8]) -> Result<()> {
    stream
        .write_all(buf)
        .map_err(|err| Error::ConsoleUnavailable(format!("console write failed: {err}")))?;
    stream.flush().ok();
    Ok(())
}

pub fn read_u8(stream: &mut ConsoleStream) -> Result<u8> {
    let mut buf = [0; 1];
    read_exact(stream, &mut buf)?;
    Ok(buf[0])
}

pub fn read_u16_be(stream: &mut ConsoleStream) -> Result<u16> {
    let mut buf = [0; 2];
    read_exact(stream, &mut buf)?;
    Ok(u16::from_be_bytes(buf))
}

pub fn read_u32_be(stream: &mut ConsoleStream) -> Result<u32> {
    let mut buf = [0; 4];
    read_exact(stream, &mut buf)?;
    Ok(u32::from_be_bytes(buf))
}

pub fn read_u16_le(stream: &mut ConsoleStream) -> Result<u16> {
    let mut buf = [0; 2];
    read_exact(stream, &mut buf)?;
    Ok(u16::from_le_bytes(buf))
}

pub fn read_u32_le(stream: &mut ConsoleStream) -> Result<u32> {
    let mut buf = [0; 4];
    read_exact(stream, &mut buf)?;
    Ok(u32::from_le_bytes(buf))
}
