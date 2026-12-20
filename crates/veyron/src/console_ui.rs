//! Console windows: one for each machine, opened by hand or after a start.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use slint::{ComponentHandle, Image};
use veyron_core::error::{Error, Result};
use veyron_core::ids::VmId;
use veyron_core::vm::{
    host_key_matches, map_console_key, map_pointer_to_guest, scale_framebuffer,
    ConsoleConnectionState, ConsoleEndpoint, ConsoleHostKey, ConsoleInput, DisplayScaleMode,
    LifecycleOp,
};
use veyron_core::AppRuntime;

use crate::activity::{Activity, Operation};
use crate::console_worker::{Command, Event, Lookup, Status, Timing, Worker};
use crate::session::error_message;
use crate::state_lock::StateGuard;
use crate::viewer::ConsoleViewer;
use crate::{ConsoleView, ConsoleWindow};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    pub uri: String,
    pub id: String,
    pub name: String,
}

impl Machine {
    fn is(&self, other: &Self) -> bool {
        self.uri == other.uri && self.id == other.id
    }

    /// This machine, if the operation started it. A resumed machine was
    /// running before, and a failed start has no console.
    pub fn started_by<T, E>(
        self,
        operation: LifecycleOp,
        result: &std::result::Result<T, E>,
    ) -> Option<Self> {
        (operation == LifecycleOp::Start && result.is_ok()).then_some(self)
    }
}

/// Preferences that matter here, read when they are needed.
pub struct Context {
    pub theme: i32,
    pub host_key: ConsoleHostKey,
    pub open_after_start: bool,
}

type Endpoint = Arc<dyn Fn(&Machine) -> Result<ConsoleEndpoint> + Send + Sync>;
type Job = Box<dyn FnOnce() + Send>;

/// What Slint reports for one step of a mouse wheel.
const WHEEL_STEP: f32 = 60.0;

struct Entry {
    /// Tells events of a closed window from those of its successor.
    serial: u64,
    machine: Machine,
    window: slint::Weak<ConsoleWindow>,
    commands: Sender<Command>,
    state: ConsoleConnectionState,
    /// Opened by a start instead of the user.
    automatic: bool,
    /// Recorded until the console is connected or has failed.
    operation: Option<Operation>,
    frame_pending: Arc<AtomicBool>,
    frame_size: (u32, u32),
    keys: Vec<(u32, u32)>,
    pointer: (u16, u16, u8),
    /// Scrolling that is not a whole step of a wheel yet.
    scrolled: f32,
}

impl Entry {
    fn send(&self, command: Command) {
        // A worker that has ended has nothing left to do.
        let _ = self.commands.send(command);
    }

    fn release_keys(&mut self) {
        for (scancode, keysym) in std::mem::take(&mut self.keys).into_iter().rev() {
            self.send(Command::Input(ConsoleInput::Key {
                keysym,
                scancode,
                pressed: false,
            }));
        }
    }

    /// Letters change with Shift, so a release repeats the key that was pressed.
    fn key(&mut self, name: &str, text: &str, pressed: bool) {
        // Slint reports other special keys as characters without a meaning.
        let special = |ch: char| ch.is_control() || ('\u{e000}'..='\u{f8ff}').contains(&ch);
        if name.is_empty() && text.chars().any(special) {
            return;
        }
        let Some((keysym, scancode)) = map_console_key(name, text) else {
            return;
        };
        let held = self.keys.iter().position(|(code, sym)| {
            if scancode == 0 {
                *sym == keysym
            } else {
                *code == scancode
            }
        });
        let keysym = match (held, pressed) {
            (Some(index), true) => self.keys[index].1,
            (Some(index), false) => self.keys.remove(index).1,
            (None, true) => {
                self.keys.push((scancode, keysym));
                keysym
            }
            (None, false) => return,
        };
        self.send(Command::Input(ConsoleInput::Key {
            keysym,
            scancode,
            pressed,
        }));
    }

    /// Touchpads report many small movements, a wheel one for each step.
    fn scroll(&mut self, delta: f32) {
        self.scrolled += delta;
        let (x, y, buttons) = self.pointer;
        while self.scrolled.abs() >= WHEEL_STEP {
            let wheel = if self.scrolled > 0.0 { 8 } else { 16 };
            self.scrolled -= WHEEL_STEP.copysign(self.scrolled);
            self.point(x, y, buttons | wheel);
            self.point(x, y, buttons);
        }
    }

    fn point(&mut self, x: u16, y: u16, buttons: u8) {
        self.pointer = (x, y, buttons);
        self.send(Command::Input(ConsoleInput::Pointer { x, y, buttons }));
    }
}

/// Opens and updates the console windows. Cheap to clone. Methods that touch a
/// window run on the UI thread.
#[derive(Clone)]
pub struct Consoles {
    entries: Arc<Mutex<Vec<Entry>>>,
    endpoint: Endpoint,
    activity: Activity,
    context: Arc<dyn Fn() -> Context + Send + Sync>,
    /// Runs a job on the UI thread.
    post: Arc<dyn Fn(Job) + Send + Sync>,
    timing: Timing,
}

impl Consoles {
    pub fn new(
        runtime: Arc<AppRuntime>,
        activity: Activity,
        context: Arc<dyn Fn() -> Context + Send + Sync>,
    ) -> Self {
        Self {
            entries: Arc::default(),
            endpoint: Arc::new(move |machine| find_endpoint(&runtime, machine)),
            activity,
            context,
            post: Arc::new(|job| {
                let _ = slint::invoke_from_event_loop(job);
            }),
            timing: Timing::default(),
        }
    }

    #[track_caller]
    fn entries(&self) -> StateGuard<'_, Vec<Entry>> {
        crate::state_lock::lock(&self.entries)
    }

    /// Open the console if the preferences ask for it. The start itself has
    /// already succeeded and is never reported as failed from here.
    pub fn after_start(&self, machine: Machine) {
        if (self.context)().open_after_start {
            self.show(machine, true);
        }
    }

    /// Open the console, or return to the window that this machine has.
    pub fn open(&self, machine: Machine) {
        self.show(machine, false);
    }

    fn show(&self, machine: Machine, automatic: bool) {
        let shown = self
            .entries()
            .iter()
            .find(|entry| entry.machine.is(&machine))
            .and_then(|entry| Some((entry.window.upgrade()?, entry.serial, entry.state)));
        if let Some((window, serial, state)) = shown {
            window.window().set_minimized(false);
            let _ = window.show();
            if matches!(
                state,
                ConsoleConnectionState::Disconnected | ConsoleConnectionState::Failed
            ) {
                self.connect(serial, None);
            }
            return;
        }
        let window = match ConsoleWindow::new() {
            Ok(window) => window,
            Err(error) => {
                self.activity.fail("Console", &error.to_string());
                return;
            }
        };
        let context = (self.context)();
        window.set_theme_index(context.theme);
        window.set_machine_name(machine.name.as_str().into());
        window.set_release_hint(
            format!(" · {} releases the keyboard", context.host_key.label()).into(),
        );
        let serial = self.add(&window, machine, automatic);
        self.bind(&window, serial);
        self.apply(
            serial,
            ConsoleConnectionState::Connecting,
            &Status::default(),
        );
        if let Err(error) = window.show() {
            self.close(serial);
            self.activity.fail("Console", &error.to_string());
        }
    }

    /// Register the window and start its worker.
    fn add(&self, window: &ConsoleWindow, machine: Machine, automatic: bool) -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let (commands, receiver) = channel();
        let frame_pending = Arc::new(AtomicBool::new(false));
        let lookup: Lookup = {
            let endpoint = Arc::clone(&self.endpoint);
            let machine = machine.clone();
            Arc::new(move || endpoint(&machine))
        };
        let consoles = self.clone();
        let post = Arc::clone(&self.post);
        let worker = Worker {
            lookup,
            commands: receiver,
            emit: Box::new(move |event| {
                let consoles = consoles.clone();
                post(Box::new(move || consoles.receive(serial, event)));
            }),
            frame_pending: Arc::clone(&frame_pending),
            timing: self.timing,
        };
        let operation = self.activity.begin("Console", &machine.name);
        self.entries().push(Entry {
            serial,
            machine,
            window: window.as_weak(),
            commands,
            state: ConsoleConnectionState::Connecting,
            automatic,
            operation: Some(operation),
            frame_pending,
            frame_size: (0, 0),
            keys: Vec::new(),
            pointer: (0, 0, 0),
            scrolled: 0.0,
        });
        std::thread::spawn(move || worker.run());
        serial
    }

    fn bind(&self, window: &ConsoleWindow, serial: u64) {
        window.on_view(|width, height, guest_width, guest_height| {
            let view = view(width, height, guest_width as u32, guest_height as u32);
            ConsoleView {
                x: view.offset_x,
                y: view.offset_y,
                width: view.width,
                height: view.height,
            }
        });
        window.on_key_event({
            let consoles = self.clone();
            let window = window.as_weak();
            move |text, modifiers, pressed| {
                let name = key_name(&text);
                let host_key = (consoles.context)().host_key;
                let release = pressed
                    && host_key_matches(
                        host_key,
                        name,
                        modifiers.control,
                        modifiers.alt,
                        modifiers.shift,
                    );
                if release {
                    consoles.with(serial, Entry::release_keys);
                    if let Some(window) = window.upgrade() {
                        window.invoke_release_keyboard();
                    }
                } else {
                    consoles.with(serial, |entry| entry.key(name, &text, pressed));
                }
                true
            }
        });
        window.on_keys_released({
            let consoles = self.clone();
            move || consoles.with(serial, Entry::release_keys)
        });
        window.on_pointer_event({
            let consoles = self.clone();
            move |x, y, width, height, pressed, released| {
                consoles.with(serial, |entry| {
                    let (guest_width, guest_height) = entry.frame_size;
                    let view = view(width, height, guest_width, guest_height);
                    let (x, y) = map_pointer_to_guest(x, y, view, guest_width, guest_height);
                    let buttons = (entry.pointer.2 | pressed as u8) & !(released as u8);
                    // Slint also repeats the position after other events.
                    if entry.pointer != (x, y, buttons) {
                        entry.point(x, y, buttons);
                    }
                });
            }
        });
        window.on_wheel({
            let consoles = self.clone();
            move |delta| consoles.with(serial, |entry| entry.scroll(delta))
        });
        window.on_send_ctrl_alt_del({
            let consoles = self.clone();
            move || {
                consoles.with(serial, |entry| {
                    entry.release_keys();
                    for name in ["ControlLeft", "AltLeft", "Delete"] {
                        entry.key(name, "", true);
                    }
                    entry.release_keys();
                });
            }
        });
        window.on_disconnect_requested({
            let consoles = self.clone();
            move || consoles.with(serial, |entry| entry.send(Command::Disconnect))
        });
        window.on_reconnect_requested({
            let consoles = self.clone();
            move |password| {
                let password = (!password.is_empty()).then(|| password.to_string());
                consoles.connect(serial, password);
            }
        });
        window.on_external_requested({
            let consoles = self.clone();
            move || consoles.open_external(serial)
        });
        window.window().on_close_requested({
            let consoles = self.clone();
            move || {
                consoles.close(serial);
                slint::CloseRequestResponse::HideWindow
            }
        });
    }

    fn with(&self, serial: u64, change: impl FnOnce(&mut Entry)) {
        if let Some(entry) = self
            .entries()
            .iter_mut()
            .find(|entry| entry.serial == serial)
        {
            change(entry);
        }
    }

    fn connect(&self, serial: u64, password: Option<String>) {
        self.with(serial, |entry| {
            entry.automatic = false;
            if entry.operation.is_none() {
                entry.operation = Some(self.activity.begin("Console", &entry.machine.name));
            }
            entry.send(Command::Connect(password));
        });
    }

    /// Forget the window. Only the connection ends; the machine keeps running.
    fn close(&self, serial: u64) {
        let entry = {
            let mut entries = self.entries();
            entries
                .iter()
                .position(|entry| entry.serial == serial)
                .map(|index| entries.remove(index))
        };
        if let Some(mut entry) = entry {
            entry.release_keys();
            entry.send(Command::Close);
            if let Some(operation) = entry.operation.take() {
                operation.warn(&format!(
                    "The console of {} was closed before it was connected.",
                    entry.machine.name
                ));
            }
        }
    }

    fn receive(&self, serial: u64, event: Event) {
        match event {
            Event::Frame(pixels) => {
                let mut window = None;
                self.with(serial, |entry| {
                    entry.frame_pending.store(false, Ordering::Release);
                    entry.frame_size = (pixels.width(), pixels.height());
                    window = entry.window.upgrade();
                });
                if let Some(window) = window {
                    window.set_frame(Image::from_rgba8(pixels));
                }
            }
            Event::State(state, status) => {
                if state == ConsoleConnectionState::Failed && self.drop_missing(serial, &status) {
                    return;
                }
                self.apply(serial, state, &status);
            }
        }
    }

    /// A machine without any console, such as one with its own GPU, needs no
    /// window after a start. Returns whether it was closed.
    fn drop_missing(&self, serial: u64, status: &Status) -> bool {
        let mut window = None;
        self.with(serial, |entry| {
            if entry.automatic && status.missing {
                window = entry.window.upgrade();
                if let Some(operation) = entry.operation.take() {
                    operation.warn(&format!(
                        "{} was started. It has no SPICE or VNC console to open.",
                        entry.machine.name
                    ));
                }
            }
        });
        let Some(window) = window else {
            return false;
        };
        self.close(serial);
        let _ = window.hide();
        true
    }

    /// Show a state, and record when an attempt ended.
    fn apply(&self, serial: u64, state: ConsoleConnectionState, status: &Status) {
        let mut window = None;
        self.with(serial, |entry| {
            if state != ConsoleConnectionState::Connected {
                // Nothing can be released on a connection that is gone.
                entry.keys.clear();
                entry.pointer.2 = 0;
            }
            entry.state = state;
            window = entry.window.upgrade();
            let name = &entry.machine.name;
            match state {
                ConsoleConnectionState::Connecting | ConsoleConnectionState::Reconnecting => {}
                ConsoleConnectionState::Connected => {
                    if let Some(operation) = entry.operation.take() {
                        operation.succeed(&format!(
                            "Opened the console of {name} ({}).",
                            status.message
                        ));
                    }
                }
                ConsoleConnectionState::Disconnected => {
                    if let Some(operation) = entry.operation.take() {
                        operation.warn(&format!("Console of {name}: {}", status.message));
                    }
                }
                ConsoleConnectionState::Failed => {
                    let operation = entry
                        .operation
                        .take()
                        .unwrap_or_else(|| self.activity.begin("Console", name));
                    operation.fail(&if entry.automatic {
                        format!(
                            "{name} was started, but its console could not be opened: {}",
                            status.message
                        )
                    } else {
                        format!(
                            "The console of {name} could not be opened: {}",
                            status.message
                        )
                    });
                }
            }
        });
        let Some(window) = window else {
            return;
        };
        let connected = state == ConsoleConnectionState::Connected;
        let was_connected = window.get_connected();
        window.set_status_label(state.label().into());
        window.set_status_message(status.message.as_str().into());
        window.set_password_needed(status.needs_password);
        window.set_connected(connected);
        window.set_waiting(matches!(
            state,
            ConsoleConnectionState::Connecting | ConsoleConnectionState::Reconnecting
        ));
        if connected && !was_connected {
            window.invoke_focus_screen();
        }
    }

    /// Hand the console to another program. Most servers allow one viewer, so
    /// this connection ends first.
    fn open_external(&self, serial: u64) {
        let mut machine = None;
        self.with(serial, |entry| {
            entry.send(Command::Disconnect);
            machine = Some(entry.machine.clone());
        });
        let Some(machine) = machine else {
            return;
        };
        let endpoint = Arc::clone(&self.endpoint);
        let operation = self.activity.begin("External viewer", &machine.name);
        std::thread::spawn(move || {
            let result = endpoint(&machine)
                .and_then(|endpoint| {
                    let viewer = ConsoleViewer::discover(endpoint.protocol)?;
                    viewer.launch(&endpoint, &format!("Veyron: {}", machine.name))?;
                    Ok(format!(
                        "Opened {} with {} ({}).",
                        machine.name,
                        viewer.name,
                        endpoint.display_target()
                    ))
                })
                .map_err(|error| error_message(&error));
            operation.record(&result);
        });
    }

    pub fn set_theme(&self, theme: i32) {
        let windows: Vec<_> = self
            .entries()
            .iter()
            .filter_map(|entry| entry.window.upgrade())
            .collect();
        for window in windows {
            window.set_theme_index(theme);
        }
    }
}

/// Ask libvirt for the console. Never switches the connection of the main
/// window back, which another machine may be using by now.
fn find_endpoint(runtime: &AppRuntime, machine: &Machine) -> Result<ConsoleEndpoint> {
    if let Some(current) = runtime.hypervisor_uri().filter(|uri| *uri != machine.uri) {
        return Err(Error::ConnectionFailed(format!(
            "Veyron is connected to {current} now. Select {} in the main window to open this console",
            machine.uri
        )));
    }
    runtime.connect_hypervisor(&machine.uri)?;
    runtime.console_endpoint(&VmId::new(&machine.id))
}

fn view(
    width: f32,
    height: f32,
    guest_width: u32,
    guest_height: u32,
) -> veyron_core::vm::ScaledView {
    scale_framebuffer(
        guest_width,
        guest_height,
        width,
        height,
        DisplayScaleMode::FitToWindow,
        1.0,
    )
}

/// The name of a key that Slint reports as a control or private character.
fn key_name(text: &str) -> &'static str {
    use slint::platform::Key;
    const NAMES: [(Key, &str); 41] = [
        (Key::Backspace, "Backspace"),
        (Key::Tab, "Tab"),
        (Key::Backtab, "Tab"),
        (Key::Return, "Return"),
        (Key::Escape, "Escape"),
        (Key::Delete, "Delete"),
        (Key::Space, "Space"),
        (Key::Shift, "ShiftLeft"),
        (Key::ShiftR, "ShiftRight"),
        (Key::Control, "ControlLeft"),
        (Key::ControlR, "ControlRight"),
        (Key::Alt, "AltLeft"),
        (Key::AltGr, "AltRight"),
        (Key::Meta, "SuperLeft"),
        (Key::MetaR, "SuperRight"),
        (Key::CapsLock, "CapsLock"),
        (Key::UpArrow, "Up"),
        (Key::DownArrow, "Down"),
        (Key::LeftArrow, "Left"),
        (Key::RightArrow, "Right"),
        (Key::F1, "F1"),
        (Key::F2, "F2"),
        (Key::F3, "F3"),
        (Key::F4, "F4"),
        (Key::F5, "F5"),
        (Key::F6, "F6"),
        (Key::F7, "F7"),
        (Key::F8, "F8"),
        (Key::F9, "F9"),
        (Key::F10, "F10"),
        (Key::F11, "F11"),
        (Key::F12, "F12"),
        (Key::Insert, "Insert"),
        (Key::Home, "Home"),
        (Key::End, "End"),
        (Key::PageUp, "PageUp"),
        (Key::PageDown, "PageDown"),
        (Key::ScrollLock, "ScrollLock"),
        (Key::Pause, "Pause"),
        (Key::SysReq, "PrintScreen"),
        (Key::Menu, "Menu"),
    ];
    let Some(first) = text.chars().next() else {
        return "";
    };
    NAMES
        .iter()
        .find(|(key, _)| char::from(*key) == first)
        .map_or("", |(_, name)| name)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::Receiver;
    use std::time::{Duration, Instant};

    use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    use slint::{LogicalPosition, LogicalSize, SharedString};
    use veyron_core::vm::console::missing_console;
    use veyron_core::vm::ConsoleProtocol;

    use super::*;
    use crate::{AppWindow, NoticeWindow, OperationsWindow};

    #[derive(Debug, PartialEq)]
    enum Received {
        Key(u32, bool),
        Pointer(u16, u16, u8),
    }

    /// A VNC server with a red 200x100 screen.
    struct Server {
        port: u16,
        /// Connections accepted so far.
        connections: Arc<AtomicUsize>,
        open: Arc<Mutex<Option<TcpStream>>>,
        received: Receiver<Received>,
    }

    impl Server {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let connections = Arc::new(AtomicUsize::new(0));
            let open = Arc::new(Mutex::new(None));
            let (sender, received) = channel();
            std::thread::spawn({
                let (connections, open) = (Arc::clone(&connections), Arc::clone(&open));
                move || {
                    for stream in listener.incoming() {
                        let stream = stream.unwrap();
                        *open.lock().unwrap() = Some(stream.try_clone().unwrap());
                        connections.fetch_add(1, Ordering::SeqCst);
                        let _ = Self::serve(stream, &sender);
                    }
                }
            });
            Self {
                port,
                connections,
                open,
                received,
            }
        }

        fn serve(mut stream: TcpStream, sender: &Sender<Received>) -> std::io::Result<()> {
            let skip = |stream: &mut TcpStream, count: usize| {
                let mut bytes = vec![0; count];
                stream.read_exact(&mut bytes).map(|()| bytes)
            };
            stream.write_all(b"RFB 003.008\n")?;
            skip(&mut stream, 12)?;
            stream.write_all(&[1, 1])?;
            skip(&mut stream, 1)?;
            stream.write_all(&[0; 4])?;
            skip(&mut stream, 1)?;
            let mut init = [0; 24];
            (init[1], init[3]) = (200, 100);
            stream.write_all(&init)?;
            loop {
                match skip(&mut stream, 1)?[0] {
                    0 => drop(skip(&mut stream, 19)?),
                    2 => {
                        let count = skip(&mut stream, 3)?[2];
                        skip(&mut stream, usize::from(count) * 4)?;
                    }
                    3 => {
                        if skip(&mut stream, 9)?[0] == 0 {
                            let mut update = vec![0, 0, 0, 1, 0, 0, 0, 0, 0, 200, 0, 100];
                            update.extend([0; 4]);
                            update.extend([0, 0, 255, 0].repeat(200 * 100));
                            stream.write_all(&update)?;
                        }
                    }
                    4 => {
                        let body = skip(&mut stream, 7)?;
                        let keysym = u32::from_be_bytes(body[3..7].try_into().unwrap());
                        let _ = sender.send(Received::Key(keysym, body[0] == 1));
                    }
                    5 => {
                        let body = skip(&mut stream, 5)?;
                        let _ = sender.send(Received::Pointer(
                            u16::from_be_bytes([body[1], body[2]]),
                            u16::from_be_bytes([body[3], body[4]]),
                            body[0],
                        ));
                    }
                    other => panic!("unexpected message {other}"),
                }
            }
        }

        fn connections(&self) -> usize {
            self.connections.load(Ordering::SeqCst)
        }

        fn drop_connection(&self) {
            if let Some(stream) = self.open.lock().unwrap().take() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }

        fn endpoint(&self) -> ConsoleEndpoint {
            ConsoleEndpoint {
                protocol: ConsoleProtocol::Vnc,
                host: Some("127.0.0.1".into()),
                port: Some(self.port),
                tls_port: None,
                socket: None,
                password_protected: false,
            }
        }

        fn next(&self) -> Received {
            self.received.recv_timeout(Duration::from_secs(5)).unwrap()
        }
    }

    type Answer = Arc<Mutex<Box<dyn FnMut() -> Result<ConsoleEndpoint> + Send>>>;

    struct Test {
        consoles: Consoles,
        answer: Answer,
        jobs: Receiver<Job>,
        open_after_start: Arc<AtomicBool>,
        main: AppWindow,
        operations: OperationsWindow,
        _notice: NoticeWindow,
    }

    impl Test {
        /// The real windows in memory, and libvirt answering with `answer`.
        fn new(answer: impl FnMut() -> Result<ConsoleEndpoint> + Send + 'static) -> Self {
            i_slint_backend_testing::init_no_event_loop();
            let main = AppWindow::new().unwrap();
            let operations = OperationsWindow::new().unwrap();
            let notice = NoticeWindow::new().unwrap();
            let answer: Answer = Arc::new(Mutex::new(Box::new(answer)));
            let open_after_start = Arc::new(AtomicBool::new(true));
            let (post, jobs) = channel::<Job>();
            let consoles = Consoles {
                entries: Arc::default(),
                endpoint: Arc::new({
                    let answer = Arc::clone(&answer);
                    move |_| answer.lock().unwrap()()
                }),
                activity: Activity::new(&main, &operations, &notice),
                context: Arc::new({
                    let open_after_start = Arc::clone(&open_after_start);
                    move || Context {
                        theme: 0,
                        host_key: ConsoleHostKey::RightControl,
                        open_after_start: open_after_start.load(Ordering::SeqCst),
                    }
                }),
                post: Arc::new(move |job| {
                    let _ = post.send(job);
                }),
                timing: Timing {
                    wait: Duration::from_secs(5),
                    wait_again: Duration::from_secs(5),
                    stable: Duration::ZERO,
                },
            };
            Self {
                consoles,
                answer,
                jobs,
                open_after_start,
                main,
                operations,
                _notice: notice,
            }
        }

        fn serving(server: &Server) -> Self {
            let endpoint = server.endpoint();
            Self::new(move || Ok(endpoint.clone()))
        }

        fn answer(&self, answer: impl FnMut() -> Result<ConsoleEndpoint> + Send + 'static) {
            *self.answer.lock().unwrap() = Box::new(answer);
        }

        /// Do the work of the event loop until something happened.
        fn until(&self, what: &str, done: impl Fn() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < deadline, "timeout: {what}");
                if let Ok(job) = self.jobs.recv_timeout(Duration::from_millis(20)) {
                    job();
                }
            }
        }

        fn window(&self) -> ConsoleWindow {
            let entries = self.consoles.entries();
            assert_eq!(entries.len(), 1);
            entries[0].window.upgrade().unwrap()
        }

        fn connected(&self) -> ConsoleWindow {
            let window = self.window();
            self.until("connection and picture", || {
                window.get_connected() && window.get_frame().size().width == 200
            });
            window
        }

        /// The newest entry of the history: kind and text.
        fn last_operation(&self) -> (String, String) {
            self.consoles.activity.show_now();
            let entry = slint::Model::row_data(&self.operations.get_entries(), 0).unwrap();
            (entry.kind.into(), entry.detail.into())
        }
    }

    fn guest() -> Machine {
        Machine {
            uri: "test:///default".into(),
            id: "1".into(),
            name: "guest".into(),
        }
    }

    fn click(window: &impl i_slint_backend_testing::ElementRoot, label: &str) {
        button(window, label).invoke_accessible_default_action();
    }

    fn button(window: &impl i_slint_backend_testing::ElementRoot, label: &str) -> ElementHandle {
        ElementQuery::from_root(window)
            .match_accessible_role(AccessibleRole::Button)
            .match_accessible_label(label)
            .find_first()
            .unwrap_or_else(|| panic!("no button {label}"))
    }

    #[test]
    fn a_start_opens_the_console_when_it_becomes_available() {
        let server = Server::start();
        let endpoint = server.endpoint();
        let mut asked = 0;
        let test = Test::new(move || {
            asked += 1;
            let mut endpoint = endpoint.clone();
            // libvirt assigns the port a moment after the start.
            if asked < 3 {
                endpoint.port = None;
            }
            Ok(endpoint)
        });
        let started = guest().started_by(LifecycleOp::Start, &Ok::<_, ()>(()));
        test.consoles.after_start(started.unwrap());
        let window = test.window();
        assert!(window.window().is_visible());
        assert!(window.get_waiting());
        assert_eq!(window.get_status_label(), "Connecting");

        test.connected();
        assert_eq!(window.get_status_label(), "Connected");
        let pixels = window.get_frame().to_rgba8().unwrap();
        assert_eq!(pixels.as_bytes()[..4], [255, 0, 0, 255]);
        let (kind, text) = test.last_operation();
        assert_eq!(kind, "success");
        assert!(text.contains("Opened the console of guest"), "{text}");
    }

    #[test]
    fn only_a_successful_start_opens_a_console() {
        assert!(guest()
            .started_by(LifecycleOp::Start, &Err::<(), _>("no memory"))
            .is_none());
        for operation in [LifecycleOp::Resume, LifecycleOp::Shutdown] {
            assert!(guest().started_by(operation, &Ok::<_, ()>(())).is_none());
        }
    }

    #[test]
    fn the_preference_only_affects_automatic_opening() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.open_after_start.store(false, Ordering::SeqCst);
        test.consoles.after_start(guest());
        assert!(test.consoles.entries().is_empty());
        assert_eq!(server.connections(), 0);

        // A machine that already runs.
        test.consoles.open(guest());
        test.connected();
    }

    #[test]
    fn a_machine_has_one_console() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.consoles.after_start(guest());
        test.consoles.open(guest());
        test.connected();
        test.consoles.open(guest());
        test.consoles.after_start(guest());
        test.connected();
        assert_eq!(server.connections(), 1);

        // Another machine, or the same identifier elsewhere, is not this one.
        let mut other = guest();
        other.uri = "test:///other".into();
        test.consoles.open(other);
        assert_eq!(test.consoles.entries().len(), 2);
    }

    #[test]
    fn a_console_that_cannot_connect_says_why() {
        let test = Test::new(|| {
            Err(Error::ConsoleUnavailable(
                "this console is TLS-only; open the external viewer fallback".into(),
            ))
        });
        test.consoles.after_start(guest());
        let window = test.window();
        test.until("failure", || !window.get_waiting());
        assert_eq!(window.get_status_label(), "Connection failed");
        assert!(window.get_status_message().contains("TLS-only"));
        button(&window, "Open in external viewer");
        // The machine itself was started.
        let (kind, text) = test.last_operation();
        assert_eq!(kind, "failure");
        assert!(
            text.starts_with("guest was started, but its console"),
            "{text}"
        );
        assert!(text.contains("TLS-only"), "{text}");
    }

    #[test]
    fn a_console_that_never_answers_fails_after_a_while() {
        let closed = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut test = Test::new(move || {
            Ok(ConsoleEndpoint {
                protocol: ConsoleProtocol::Vnc,
                host: None,
                port: Some(closed.port()),
                tls_port: None,
                socket: None,
                password_protected: false,
            })
        });
        test.consoles.timing.wait = Duration::from_millis(300);
        test.consoles.open(guest());
        let window = test.window();
        assert!(window.get_waiting());
        test.until("failure", || !window.get_waiting());
        assert!(window.get_status_message().contains("could not connect"));
    }

    #[test]
    fn a_machine_without_a_console_gets_no_window_after_its_start() {
        let test = Test::new(|| Err(missing_console()));
        test.consoles.after_start(guest());
        let window = test.window();
        test.until("closed window", || test.consoles.entries().is_empty());
        assert!(!window.window().is_visible());
        assert_eq!(test.last_operation().0, "warning");

        // The user asked for this one, so it explains itself.
        test.consoles.open(guest());
        let window = test.window();
        test.until("failure", || !window.get_waiting());
        assert!(window.window().is_visible());
        assert!(window.get_status_message().contains("no SPICE or VNC"));
    }

    #[test]
    fn the_user_can_disconnect_and_connect_again() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.consoles.open(guest());
        let window = test.connected();
        click(&window, "Disconnect");
        test.until("disconnection", || !window.get_connected());
        assert!(window.get_status_message().contains("keeps running"));
        assert_eq!(server.connections(), 1);

        click(&window, "Reconnect");
        test.connected();
        assert_eq!(server.connections(), 2);

        // Open Console does the same for a window that is disconnected.
        click(&window, "Disconnect");
        test.until("disconnection", || !window.get_connected());
        test.consoles.open(guest());
        test.connected();
        assert_eq!(server.connections(), 3);
    }

    #[test]
    fn a_lost_connection_is_restored_until_the_machine_stops() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.consoles.open(guest());
        let window = test.connected();
        server.drop_connection();
        test.until("second connection", || {
            server.connections() == 2 && window.get_connected()
        });

        test.answer(|| Err(Error::InvalidState("powered off".into())));
        server.drop_connection();
        test.until("end", || !window.get_connected() && !window.get_waiting());
        assert_eq!(window.get_status_label(), "Disconnected");
        assert!(window.get_status_message().contains("not running"));
    }

    #[test]
    fn two_viewers_do_not_take_the_console_from_each_other_forever() {
        let server = Server::start();
        let mut test = Test::serving(&server);
        test.consoles.timing.stable = Duration::from_secs(60);
        test.consoles.open(guest());
        let window = test.connected();
        server.drop_connection();
        test.until("second connection", || {
            server.connections() == 2 && window.get_connected()
        });
        server.drop_connection();
        test.until("end", || window.get_status_label() == "Connection failed");
        assert!(window.get_status_message().contains("Another viewer"));
        assert_eq!(server.connections(), 2);
    }

    #[test]
    fn a_password_is_asked_for_and_not_kept_in_the_window() {
        let server = Server::start();
        let mut endpoint = server.endpoint();
        endpoint.password_protected = true;
        let test = Test::new(move || Ok(endpoint.clone()));
        test.consoles.open(guest());
        let window = test.window();
        test.until("question", || window.get_password_needed());
        window.set_password("secret".into());
        click(&window, "Connect");
        assert_eq!(window.get_password(), "");
        test.connected();
        assert!(!test.last_operation().1.contains("secret"));
    }

    #[test]
    fn closing_the_window_only_ends_the_connection() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.consoles.open(guest());
        let window = test.connected();
        window.window().dispatch_event(WindowEvent::CloseRequested);
        assert!(!window.window().is_visible());
        assert!(test.consoles.entries().is_empty());
        // Nothing else was sent, and the console can be opened again.
        test.consoles.open(guest());
        test.connected();
        assert_eq!(server.connections(), 2);
        assert!(server.received.try_recv().is_err());
    }

    #[test]
    fn keyboard_and_mouse_reach_the_machine() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.consoles.open(guest());
        let window = test.connected();
        let slint = window.window();
        slint.set_size(LogicalSize::new(800.0, 644.0));
        slint.dispatch_event(WindowEvent::WindowActiveChanged(true));
        let press = |text: SharedString| slint.dispatch_event(WindowEvent::KeyPressed { text });
        let release = |text: SharedString| slint.dispatch_event(WindowEvent::KeyReleased { text });

        // Shift is released first, and the letter is still the same key.
        press(Key::Shift.into());
        press("A".into());
        release(Key::Shift.into());
        release("a".into());
        for expected in [(0xffe1, true), (0x41, true), (0xffe1, false), (0x41, false)] {
            assert_eq!(server.next(), Received::Key(expected.0, expected.1));
        }
        // Tab belongs to the machine, not to the buttons of the window.
        press(Key::Tab.into());
        release(Key::Tab.into());
        assert_eq!(server.next(), Received::Key(0xff09, true));
        assert_eq!(server.next(), Received::Key(0xff09, false));

        // 200x100 fills the width: four times larger, with bars above and below.
        let position = LogicalPosition::new(400.0, 344.0);
        let button = PointerEventButton::Left;
        slint.dispatch_event(WindowEvent::PointerMoved { position });
        slint.dispatch_event(WindowEvent::PointerPressed { position, button });
        slint.dispatch_event(WindowEvent::PointerReleased { position, button });
        let mut seen = Vec::new();
        while seen.last() != Some(&Received::Pointer(100, 50, 0)) || seen.len() < 2 {
            seen.push(server.next());
        }
        assert!(seen.contains(&Received::Pointer(100, 50, 1)), "{seen:?}");
        // Two halves are one step.
        for _ in 0..2 {
            slint.dispatch_event(WindowEvent::PointerScrolled {
                position,
                delta_x: 0.0,
                delta_y: -WHEEL_STEP / 2.0,
            });
        }
        while server.next() != Received::Pointer(100, 50, 16) {}
        assert_eq!(server.next(), Received::Pointer(100, 50, 0));
        assert!(server.received.try_recv().is_err());

        click(&window, "Ctrl+Alt+Del");
        for (keysym, pressed) in [
            (0xffe3, true),
            (0xffe9, true),
            (0xffff, true),
            (0xffff, false),
            (0xffe9, false),
            (0xffe3, false),
        ] {
            assert_eq!(server.next(), Received::Key(keysym, pressed));
        }

        // The host key releases held keys and gives the keyboard back.
        press("x".into());
        press(Key::ControlR.into());
        assert_eq!(server.next(), Received::Key(0x78, true));
        assert_eq!(server.next(), Received::Key(0x78, false));
        press("y".into());
        std::thread::sleep(Duration::from_millis(200));
        assert!(server.received.try_recv().is_err());
    }

    #[test]
    fn the_console_fits_windows_of_every_size() {
        let server = Server::start();
        let test = Test::new(|| Err(missing_console()));
        test.consoles.open(guest());
        let window = test.window();
        test.until("failure", || !window.get_waiting());
        for (width, height) in [(480.0, 320.0), (1040.0, 820.0), (2560.0, 1400.0)] {
            window.window().set_size(LogicalSize::new(width, height));
            for label in [
                "Ctrl+Alt+Del",
                "Reconnect",
                "Connect",
                "Open in external viewer",
            ] {
                let element = button(&window, label);
                let (at, size) = (element.absolute_position(), element.size());
                assert!(at.x >= 0.0 && at.x + size.width <= width + 0.5, "{label}");
                assert!(at.y >= 0.0 && at.y + size.height <= height + 0.5, "{label}");
            }
        }
        drop(server);
    }

    #[test]
    fn open_console_is_in_the_toolbar_the_details_and_the_list() {
        let test = Test::new(|| Err(missing_console()));
        let main = &test.main;
        let opened = std::rc::Rc::new(std::cell::Cell::new(0));
        main.on_console_requested({
            let opened = opened.clone();
            move || opened.set(opened.get() + 1)
        });
        main.set_has_selection(true);
        main.set_selected_name("guest".into());
        main.show().unwrap();
        for label in ["Open Console", "Open the console of guest"] {
            main.set_console_enabled(false);
            assert_eq!(button(main, label).accessible_enabled(), Some(false));
            main.set_console_enabled(true);
            click(main, label);
        }
        assert_eq!(opened.get(), 2);

        // A right click selects the machine that the menu is about.
        main.set_vms(slint::ModelRc::new(slint::VecModel::from(vec![
            crate::VmListItem {
                id: "1".into(),
                name: "guest".into(),
                state_label: "Running".into(),
                state_kind: "running".into(),
            },
        ])));
        let selected = std::rc::Rc::new(std::cell::Cell::new(-1));
        main.on_vm_selected({
            let selected = selected.clone();
            move |index| selected.set(index)
        });
        let row = button(main, "guest, Running");
        let (at, size) = (row.absolute_position(), row.size());
        main.window().dispatch_event(WindowEvent::PointerPressed {
            position: LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0),
            button: PointerEventButton::Right,
        });
        assert_eq!(selected.get(), 0);
    }
}
