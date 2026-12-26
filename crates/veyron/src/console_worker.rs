//! The connection of one console window.
//!
//! The clients in `veyron-virt` block, so each window has a thread that finds
//! the endpoint, connects, sends input, and reports frames. It only uses the
//! graphical console. Nothing here changes the state of a machine.

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use slint::{Rgba8Pixel, SharedPixelBuffer};
use veyron_core::error::{Error, Result};
use veyron_core::vm::console::missing_console;
use veyron_core::vm::{
    reconnect_delay_ms, ConsoleConnectionState, ConsoleEndpoint, ConsoleInput, GuestCursor,
};
use veyron_virt::{is_temporary_console_error, ConsoleSession};

use crate::session::error_message;

/// Finds the console of the machine, as long as the machine runs.
pub type Lookup = Arc<dyn Fn() -> Result<ConsoleEndpoint> + Send + Sync>;

pub enum Command {
    /// Connect again, with a password if the console asked for one.
    Connect(Option<String>),
    Disconnect,
    Input(ConsoleInput),
    /// The pixels that the window has for the picture.
    Resize(u32, u32),
    Close,
}

/// A window that is being resized reports many sizes. The guest gets the last.
const RESIZE_PAUSE: Duration = Duration::from_millis(250);

/// How long the worker sleeps at most. Anything that happens wakes it.
const IDLE: Duration = Duration::from_millis(250);

/// Sends commands, and wakes the worker while it waits for the server.
pub struct Commands {
    sender: Sender<Command>,
    bell: UnixStream,
}

pub struct CommandReceiver {
    receiver: Receiver<Command>,
    bell: UnixStream,
}

pub fn commands() -> std::io::Result<(Commands, CommandReceiver)> {
    let (sender, receiver) = channel();
    let (near, far) = UnixStream::pair()?;
    near.set_nonblocking(true)?;
    far.set_nonblocking(true)?;
    let receiver = CommandReceiver {
        receiver,
        bell: far,
    };
    Ok((Commands { sender, bell: near }, receiver))
}

impl Commands {
    pub fn send(&self, command: Command) {
        // A worker that has ended has nothing left to do.
        let _ = self.sender.send(command);
        self.wake();
    }

    pub fn wake(&self) {
        // If the buffer is full, the worker is about to wake anyway.
        let _ = (&self.bell).write(&[0]);
    }
}

impl CommandReceiver {
    fn quiet(&self) {
        let mut bytes = [0; 256];
        while (&self.bell).read(&mut bytes).is_ok_and(|read| read > 0) {}
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    pub message: String,
    pub needs_password: bool,
    /// The machine has no graphical console at all.
    pub missing: bool,
}

pub enum Event {
    State(ConsoleConnectionState, Status),
    Frame(SharedPixelBuffer<Rgba8Pixel>),
    /// Whether the guest accepts absolute pointer positions.
    Pointer {
        absolute: bool,
    },
    Cursor(GuestCursor),
    /// Where the guest has its pointer. Only known with some servers, and only
    /// sent while the guest does not accept positions.
    CursorPosition(i32, i32),
}

#[derive(Clone, Copy)]
pub struct Timing {
    /// How long a console may take to become available.
    pub wait: Duration,
    /// The same after a connection was lost.
    pub wait_again: Duration,
    /// A new connection that ends sooner is not worth another attempt.
    pub stable: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            wait: Duration::from_secs(30),
            wait_again: Duration::from_secs(15),
            stable: Duration::from_secs(10),
        }
    }
}

pub struct Worker {
    pub lookup: Lookup,
    pub commands: CommandReceiver,
    pub emit: Box<dyn Fn(Event) + Send>,
    /// Set while the window has not shown the last frame yet.
    pub frame_pending: Arc<AtomicBool>,
    pub timing: Timing,
}

enum Attempt {
    Connected(Box<ConsoleSession>, String),
    /// Stay disconnected until the user asks for a connection.
    Stopped(ConsoleConnectionState, Status),
    Closed,
}

enum End {
    Lost(Error),
    Disconnected,
    Again,
    Closed,
}

impl Worker {
    pub fn run(self) {
        let mut size = None;
        let mut password = None;
        let mut again = false;
        loop {
            let (state, status) = match self.connect(&mut password, &mut size, again) {
                Attempt::Closed => return,
                Attempt::Stopped(state, status) => (state, status),
                Attempt::Connected(session, target) => {
                    let since = Instant::now();
                    self.state(ConsoleConnectionState::Connected, target);
                    match self.relay(*session, &mut password, &mut size) {
                        End::Closed => return,
                        End::Again => {
                            again = false;
                            continue;
                        }
                        End::Lost(error) if again && since.elapsed() < self.timing.stable => (
                            ConsoleConnectionState::Failed,
                            Status {
                                message: format!(
                                    "The console closed the connection again right after reconnecting. Another viewer may be using it. {}",
                                    error_message(&error)
                                ),
                                ..Status::default()
                            },
                        ),
                        End::Lost(_) => {
                            again = true;
                            continue;
                        }
                        End::Disconnected => disconnected(),
                    }
                }
            };
            (self.emit)(Event::State(state, status));
            again = false;
            loop {
                match self.commands.receiver.recv() {
                    Ok(Command::Connect(new)) => {
                        password = new.or(password);
                        break;
                    }
                    Ok(Command::Close) | Err(_) => return,
                    Ok(Command::Resize(width, height)) => size = Some((width, height)),
                    Ok(Command::Disconnect | Command::Input(_)) => {}
                }
            }
        }
    }

    fn state(&self, state: ConsoleConnectionState, message: String) {
        (self.emit)(Event::State(
            state,
            Status {
                message,
                ..Status::default()
            },
        ));
    }

    /// Try until the console answers, the time is over, or waiting is useless.
    fn connect(
        &self,
        password: &mut Option<String>,
        size: &mut Option<(u32, u32)>,
        again: bool,
    ) -> Attempt {
        let (state, wait, message) = if again {
            (
                ConsoleConnectionState::Reconnecting,
                self.timing.wait_again,
                "The connection was lost. Trying again…",
            )
        } else {
            (
                ConsoleConnectionState::Connecting,
                self.timing.wait,
                "Waiting for the console…",
            )
        };
        self.state(state, message.into());
        let deadline = Instant::now() + wait;
        let mut attempt = 0;
        loop {
            let result = (self.lookup)().and_then(|endpoint| {
                ConsoleSession::connect_with_password(&endpoint, password.as_deref())
                    .map(|session| (session, endpoint.display_target()))
            });
            let error = match result {
                Ok((session, target)) => return Attempt::Connected(Box::new(session), target),
                Err(error) => error,
            };
            if matches!(error, Error::InvalidState(_)) {
                return Attempt::Stopped(
                    ConsoleConnectionState::Disconnected,
                    Status {
                        message: "The virtual machine is not running.".into(),
                        ..Status::default()
                    },
                );
            }
            if Instant::now() >= deadline || !can_wait(&error) {
                return Attempt::Stopped(
                    ConsoleConnectionState::Failed,
                    Status {
                        message: error_message(&error),
                        needs_password: needs_password(&error),
                        missing: error.to_string() == missing_console().to_string(),
                    },
                );
            }
            let retry = Instant::now() + Duration::from_millis(reconnect_delay_ms(attempt));
            attempt += 1;
            loop {
                let left = retry.saturating_duration_since(Instant::now());
                match self.commands.receiver.recv_timeout(left) {
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) | Ok(Command::Close) => {
                        return Attempt::Closed
                    }
                    Ok(Command::Disconnect) => {
                        let (state, status) = disconnected();
                        return Attempt::Stopped(state, status);
                    }
                    Ok(Command::Connect(new)) => *password = new.or(password.take()),
                    Ok(Command::Resize(width, height)) => *size = Some((width, height)),
                    Ok(Command::Input(_)) => {}
                }
            }
        }
    }

    /// Pass input and frames on until the connection ends.
    fn relay(
        &self,
        mut session: ConsoleSession,
        password: &mut Option<String>,
        size: &mut Option<(u32, u32)>,
    ) -> End {
        // A new connection knows nothing about the window yet.
        let mut resize_at = size.map(|_| Instant::now());
        let mut dirty = false;
        // What the window expects from a new connection.
        let mut absolute = true;
        let mut cursor = None;
        let mut position = None;
        loop {
            let pause = resize_at.map_or(IDLE, |at| {
                at.saturating_duration_since(Instant::now()).min(IDLE)
            });
            session.wait(self.commands.bell.as_fd(), pause);
            // Before the commands are read, so that none can be missed.
            self.commands.quiet();
            let mut inputs = Vec::new();
            loop {
                match self.commands.receiver.try_recv() {
                    Ok(Command::Input(input)) => inputs.push(input),
                    Ok(Command::Resize(width, height)) => {
                        if size.replace((width, height)) != Some((width, height)) {
                            resize_at = Some(Instant::now() + RESIZE_PAUSE);
                        }
                    }
                    Ok(Command::Disconnect) => return End::Disconnected,
                    Ok(Command::Connect(new)) => {
                        *password = new.or(password.take());
                        return End::Again;
                    }
                    Ok(Command::Close) | Err(TryRecvError::Disconnected) => return End::Closed,
                    Err(TryRecvError::Empty) => break,
                }
            }
            for input in without_stale_moves(inputs) {
                if let Err(error) = session.send_input(&input) {
                    return End::Lost(error);
                }
            }
            if resize_at.is_some_and(|at| Instant::now() >= at) {
                resize_at = None;
                if let Some((width, height)) = *size {
                    if let Err(error) = session.request_desktop_size(width, height) {
                        return End::Lost(error);
                    }
                }
            }
            match session.poll() {
                Ok(changed) => dirty |= changed,
                Err(error) => return End::Lost(error),
            }
            if absolute != session.absolute_pointer() {
                absolute = !absolute;
                (self.emit)(Event::Pointer { absolute });
            }
            let (number, shape) = session.cursor();
            if cursor != Some(number) {
                cursor = Some(number);
                (self.emit)(Event::Cursor(shape));
            }
            let now = session.cursor_position();
            if let Some((x, y)) = now.filter(|_| now != position) {
                (self.emit)(Event::CursorPosition(x, y));
            }
            position = now;
            // A slow window gets the newest frame later instead of a queue.
            if dirty && !self.frame_pending.swap(true, Ordering::AcqRel) {
                let frame = session.frame();
                (self.emit)(Event::Frame(SharedPixelBuffer::clone_from_slice(
                    &frame.rgba,
                    frame.width,
                    frame.height,
                )));
                dirty = false;
            }
        }
    }
}

fn disconnected() -> (ConsoleConnectionState, Status) {
    (
        ConsoleConnectionState::Disconnected,
        Status {
            message: "Disconnected. The virtual machine keeps running.".into(),
            ..Status::default()
        },
    )
}

fn pointer_buttons(input: &ConsoleInput) -> Option<u8> {
    match input {
        ConsoleInput::Pointer { buttons, .. } | ConsoleInput::Motion { buttons, .. } => {
            Some(*buttons)
        }
        _ => None,
    }
}

/// Only the last of several positions with the same buttons matters. Relative
/// movements are added up.
fn without_stale_moves(inputs: Vec<ConsoleInput>) -> Vec<ConsoleInput> {
    let mut kept: Vec<ConsoleInput> = Vec::with_capacity(inputs.len());
    for input in inputs {
        let buttons = pointer_buttons(&input);
        // The first event with other buttons is the click itself.
        let older = kept.len().checked_sub(2).map(|index| &kept[index]);
        if buttons.is_some() && older.is_some_and(|older| pointer_buttons(older) == buttons) {
            match (kept.last_mut(), &input) {
                (
                    Some(ConsoleInput::Motion { dx, dy, buttons }),
                    ConsoleInput::Motion {
                        dx: more_x,
                        dy: more_y,
                        buttons: now,
                    },
                ) if buttons == now => {
                    *dx += more_x;
                    *dy += more_y;
                    continue;
                }
                (
                    Some(ConsoleInput::Pointer { buttons, .. }),
                    ConsoleInput::Pointer { buttons: now, .. },
                ) if buttons == now => {
                    kept.pop();
                }
                _ => {}
            }
        }
        kept.push(input);
    }
    kept
}

fn needs_password(error: &Error) -> bool {
    let text = error.to_string();
    text.contains("requires a password") || text.contains("authentication failed")
}

/// Whether the console may become available without any change by the user.
fn can_wait(error: &Error) -> bool {
    let text = error.to_string();
    is_temporary_console_error(error)
        && !needs_password(error)
        && !text.contains("TLS")
        && !text.contains("no supported security type")
        && text != missing_console().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_movements_are_added_up() {
        let by = |dx, buttons| ConsoleInput::Motion { dx, dy: 1, buttons };
        let sum = |dx, dy, buttons| ConsoleInput::Motion { dx, dy, buttons };
        assert_eq!(
            without_stale_moves(vec![by(1, 0), by(2, 0), by(3, 0), by(0, 1), by(4, 1)]),
            vec![by(1, 0), sum(5, 2, 0), by(0, 1), by(4, 1)]
        );
    }

    #[test]
    fn moves_are_merged_but_clicks_keep_their_place() {
        let at = |x, buttons| ConsoleInput::Pointer { x, y: 0, buttons };
        let key = ConsoleInput::Key {
            keysym: 97,
            scancode: 0x1e,
            pressed: true,
        };
        assert_eq!(
            without_stale_moves(vec![
                at(1, 0),
                at(2, 0),
                at(3, 0),
                at(3, 1),
                at(4, 1),
                at(5, 1),
                at(5, 0),
                key.clone(),
                at(6, 0),
            ]),
            vec![
                at(1, 0),
                at(3, 0),
                at(3, 1),
                at(5, 1),
                at(5, 0),
                key,
                at(6, 0)
            ]
        );
    }

    #[test]
    fn waiting_ends_when_it_cannot_help() {
        let unavailable = |text: &str| Error::ConsoleUnavailable(text.into());
        assert!(can_wait(&unavailable(
            "VNC console port is not assigned yet"
        )));
        assert!(can_wait(&unavailable(
            "could not connect to 127.0.0.1:5900"
        )));
        assert!(!can_wait(&missing_console()));
        assert!(!can_wait(&unavailable(
            "this VNC console requires a password; enter it to connect"
        )));
        assert!(!can_wait(&unavailable(
            "this console is TLS-only; open the external viewer fallback"
        )));
        assert!(needs_password(&unavailable("VNC authentication failed")));
    }
}
