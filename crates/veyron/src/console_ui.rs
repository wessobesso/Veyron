//! Console windows: one for each machine, opened by hand or after a start.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use slint::{ComponentHandle, Image, SharedPixelBuffer};
use veyron_core::error::{Error, Result};
use veyron_core::ids::VmId;
use veyron_core::prefs;
use veyron_core::vm::{
    map_console_key, map_pointer_to_guest, scale_framebuffer, ConsoleCapture,
    ConsoleConnectionState, ConsoleEndpoint, ConsoleHostKey, ConsoleInput, DisplayScaleMode,
    GuestCursor, LifecycleOp,
};
use veyron_core::AppRuntime;

use crate::activity::{Activity, Operation};
use crate::console_host::{Area, Confinement, Desktop, Host, HostEvent, HostKey, ShortcutGrab};
use crate::console_worker::{commands, Command, Commands, Event, Lookup, Status, Timing, Worker};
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
/// How often the answer of the desktop about its shortcuts is read.
const GRAB_CHECK: std::time::Duration = std::time::Duration::from_millis(50);

struct Entry {
    /// Tells events of a closed window from those of its successor.
    serial: u64,
    machine: Machine,
    window: slint::Weak<ConsoleWindow>,
    commands: Commands,
    state: ConsoleConnectionState,
    /// Opened by a start instead of the user.
    automatic: bool,
    /// Recorded until the console is connected or has failed.
    operation: Option<Operation>,
    frame_pending: Arc<AtomicBool>,
    frame_size: (u32, u32),
    keys: Vec<(u32, u32)>,
    pointer: (u16, u16, u8),
    /// The guest has its pointer there. Not true for a new connection, size,
    /// or kind of pointing device.
    pointer_sent: bool,
    /// Scrolling that is not a whole step of a wheel yet.
    scrolled: f32,
    /// The window reports physical keys, so typed characters are not needed.
    physical_keys: bool,
    /// Keys held on this computer, for the capture shortcut.
    held: Vec<u32>,
    /// Pressed, but not sent yet: these may begin the capture shortcut.
    withheld: Vec<HostKey>,
    /// Keys of the capture shortcut, which the guest never gets.
    swallowed: Vec<u32>,
    /// The last key, if it was one like "Brightness down". Explained while
    /// captured, because it looks as if F1 to F12 did not work.
    symbol: Option<&'static str>,
    /// Keyboard and mouse belong to the machine.
    captured: bool,
    /// Capture as soon as the console is connected and has the focus.
    capture_next: bool,
    shortcuts: Option<Box<dyn ShortcutGrab>>,
    /// Counts the grabs, so that only the newest one is watched.
    grabs: u32,
    shortcuts_active: Option<bool>,
    /// The guest accepts absolute positions.
    absolute: bool,
    /// The pointer is held in place, and only its movement counts.
    locked: bool,
    /// What gives keyboard and mouse back.
    mode: ConsoleCapture,
    /// The pointer cannot leave the picture of the machine.
    confinement: Option<Box<dyn Confinement>>,
    /// Where the picture was in the window when the mouse was last captured.
    area: Area,
    /// Where the pointer is in the window, unless it is outside.
    pointer_at: Option<(f64, f64)>,
    /// Movement that is less than a whole step.
    moved: (f64, f64),
    cursor: GuestCursor,
    cursor_position: Option<(i32, i32)>,
}

impl Entry {
    fn send(&self, command: Command) {
        self.commands.send(command);
    }

    fn release_keys(&mut self) {
        self.withheld.clear();
        for (scancode, keysym) in std::mem::take(&mut self.keys).into_iter().rev() {
            self.send(Command::Input(ConsoleInput::Key {
                keysym,
                scancode,
                pressed: false,
            }));
        }
    }

    /// Letters change with Shift, so a release repeats the key that was pressed.
    fn key(&mut self, HostKey { scancode, keysym }: HostKey, pressed: bool) {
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

    /// It was not the capture shortcut, so the guest gets its keys after all.
    fn send_withheld(&mut self) {
        for key in std::mem::take(&mut self.withheld) {
            self.key(key, true);
        }
    }

    /// Touchpads report many small movements, a wheel one for each step.
    fn scroll(&mut self, delta: f32) {
        self.send_withheld();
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
        self.pointer_sent = true;
        self.send(Command::Input(if self.absolute {
            ConsoleInput::Pointer { x, y, buttons }
        } else {
            ConsoleInput::Motion {
                dx: 0,
                dy: 0,
                buttons,
            }
        }));
    }

    /// Whether the pointer is over something else of the window, although the
    /// mouse belongs to the machine.
    fn strayed(&self) -> bool {
        (self.locked || self.confinement.is_some())
            && self.pointer_at.is_some_and(|at| !self.area.contains(at))
    }

    /// Bring a pointer back that is beside the picture.
    fn pull_back(&mut self) {
        if self.strayed() {
            self.pull(self.pointer_at.unwrap_or_default());
        }
    }

    fn pull(&mut self, to: (f64, f64)) {
        if let Some(confinement) = &mut self.confinement {
            confinement.pull(self.area.nearest(to));
        }
    }

    /// A desktop may drop a movement that crosses the edge instead of shortening
    /// it. A fast mouse would then never reach the edges of the guest.
    fn reach_edge(&mut self, dx: f64, dy: f64) {
        let Some((x, y)) = self.pointer_at.filter(|_| self.confinement.is_some()) else {
            return;
        };
        let to = (x + dx, y + dy);
        let edge = self.area.nearest(to);
        let short =
            |to: f64, edge: f64, at: f64| (to - edge).abs() >= 0.5 && (edge - at).abs() > 0.5;
        if short(to.0, edge.0, x) || short(to.1, edge.1, y) {
            self.pull(to);
        }
    }

    fn move_by(&mut self, dx: f64, dy: f64) {
        self.moved.0 += dx;
        self.moved.1 += dy;
        let (dx, dy) = (self.moved.0.trunc(), self.moved.1.trunc());
        if (dx, dy) != (0.0, 0.0) {
            self.moved.0 -= dx;
            self.moved.1 -= dy;
            self.send(Command::Input(ConsoleInput::Motion {
                dx: dx as i32,
                dy: dy as i32,
                buttons: self.pointer.2,
            }));
        }
    }

    /// Nothing may stay pressed in the guest.
    fn release_all(&mut self) {
        self.release_keys();
        let (x, y, buttons) = self.pointer;
        if buttons != 0 {
            self.point(x, y, 0);
        }
    }

    fn capture_text(&self, host_key: &str) -> String {
        if self.state != ConsoleConnectionState::Connected {
            return "Keyboard and mouse not captured".into();
        }
        if let Some(name) = self.symbol.filter(|_| self.captured) {
            return format!(
                "{name} is not a function key · For F1–F12 hold Fn or switch Fn lock (often Fn+Esc) · {host_key} releases"
            );
        }
        let mouse = if self.locked || self.absolute {
            "Keyboard and mouse"
        } else {
            "Keyboard"
        };
        let held = self.locked || self.confinement.is_some();
        if self.captured && self.mode == ConsoleCapture::Locked && !held {
            return format!(
                "{mouse} captured, but this desktop lets the mouse leave the screen · {host_key} releases"
            );
        }
        match (self.captured, self.shortcuts_active) {
            (true, Some(true)) => format!("{mouse} captured · {host_key} releases"),
            (true, None) => format!("Capturing… · {host_key} releases"),
            (true, Some(false)) => {
                format!("{mouse} captured, except desktop shortcuts · {host_key} releases")
            }
            (false, _) if !self.absolute => {
                format!("Click the screen to use mouse and keyboard, or press {host_key}")
            }
            (false, _) => {
                format!("Keyboard and mouse not captured · click the screen or press {host_key}")
            }
        }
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
    host: Arc<dyn Host>,
    /// Where the capture mode of each machine is kept.
    captures: Option<PathBuf>,
}

impl Consoles {
    pub fn new(
        runtime: Arc<AppRuntime>,
        activity: Activity,
        context: Arc<dyn Fn() -> Context + Send + Sync>,
    ) -> Self {
        let consoles = Self {
            entries: Arc::default(),
            endpoint: Arc::new(move |machine| find_endpoint(&runtime, machine)),
            activity,
            context,
            post: Arc::new(|job| {
                let _ = slint::invoke_from_event_loop(job);
            }),
            timing: Timing::default(),
            host: Arc::new(Desktop),
            captures: prefs::console_captures_path().ok(),
        };
        crate::console_host::on_motion({
            let consoles = consoles.clone();
            move |dx, dy| consoles.mouse_moved(dx, dy)
        });
        consoles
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
        let serial = match self.add(&window, machine, automatic) {
            Ok(serial) => serial,
            Err(error) => {
                self.activity.fail("Console", &error.to_string());
                return;
            }
        };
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
    fn add(
        &self,
        window: &ConsoleWindow,
        machine: Machine,
        automatic: bool,
    ) -> std::io::Result<u64> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let (commands, receiver) = commands()?;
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
        let mode = self
            .captures
            .as_ref()
            .map(|path| prefs::console_capture(path, &machine.uri, &machine.id))
            .unwrap_or_default();
        window.set_capture_mode(mode_index(mode));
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
            pointer_sent: false,
            scrolled: 0.0,
            physical_keys: false,
            held: Vec::new(),
            withheld: Vec::new(),
            swallowed: Vec::new(),
            symbol: None,
            captured: false,
            // A console that opened by itself must not take the keyboard.
            capture_next: !automatic,
            shortcuts: None,
            grabs: 0,
            shortcuts_active: None,
            absolute: true,
            locked: false,
            mode,
            confinement: None,
            area: Area::default(),
            pointer_at: None,
            moved: (0.0, 0.0),
            cursor: GuestCursor::InPicture,
            cursor_position: None,
        });
        std::thread::spawn(move || worker.run());
        Ok(serial)
    }

    fn bind(&self, window: &ConsoleWindow, serial: u64) {
        window.on_view(|width, height, density, guest_width, guest_height| {
            let view = view(
                width,
                height,
                density,
                guest_width as u32,
                guest_height as u32,
            );
            ConsoleView {
                x: view.offset_x,
                y: view.offset_y,
                width: view.width,
                height: view.height,
            }
        });
        crate::console_host::on_input(window, {
            let consoles = self.clone();
            move |event| consoles.host_event(serial, event)
        });
        // For window systems without physical keys.
        window.on_key_event({
            let consoles = self.clone();
            move |text, pressed| {
                let mut physical = false;
                consoles.with(serial, |entry| physical = entry.physical_keys);
                // Slint reports other special keys as characters without a meaning.
                let name = key_name(&text);
                let special = |ch: char| ch.is_control() || ('\u{e000}'..='\u{f8ff}').contains(&ch);
                if physical || (name.is_empty() && text.chars().any(special)) {
                    return false;
                }
                let Some((keysym, scancode)) = map_console_key(name, &text) else {
                    return false;
                };
                consoles.key(serial, HostKey { scancode, keysym }, pressed, false)
            }
        });
        window.on_focus_lost({
            let consoles = self.clone();
            move || consoles.release(serial)
        });
        window.on_outside_clicked({
            let consoles = self.clone();
            move || consoles.release_automatically(serial)
        });
        window.on_capture_mode_selected({
            let consoles = self.clone();
            move |index| consoles.set_mode(serial, mode_at(index))
        });
        window.on_screen_resized({
            let consoles = self.clone();
            move || consoles.send_size(serial)
        });
        window.on_picture_moved({
            let consoles = self.clone();
            move || consoles.confine(serial)
        });
        window.on_pointer_event({
            let consoles = self.clone();
            let weak = window.as_weak();
            move |x, y, width, height, pressed, released| {
                let density = weak
                    .upgrade()
                    .map_or(1.0, |window| window.window().scale_factor());
                let mut inside = true;
                consoles.with(serial, |entry| {
                    let (guest_width, guest_height) = entry.frame_size;
                    let view = view(width, height, density, guest_width, guest_height);
                    // The area of a held pointer is a part of a unit larger.
                    let margin = if entry.confinement.is_some() {
                        1.0
                    } else {
                        0.0
                    };
                    inside = guest_width == 0
                        || (x >= view.offset_x - margin
                            && y >= view.offset_y - margin
                            && x < view.offset_x + view.width + margin
                            && y < view.offset_y + view.height + margin);
                });
                // The black bars beside the picture are not the machine.
                if pressed != 0 && !inside {
                    consoles.release_automatically(serial);
                    return;
                }
                // The click that captures a relative mouse has no place in
                // the guest yet.
                if pressed != 0 && consoles.clicked(serial) {
                    return;
                }
                consoles.with(serial, |entry| {
                    if !entry.captured {
                        return;
                    }
                    if pressed != 0 {
                        entry.send_withheld();
                    }
                    if !entry.absolute {
                        // Without the lock the two pointers would drift apart.
                        if entry.locked && (pressed | released) != 0 {
                            let buttons = (entry.pointer.2 | pressed as u8) & !(released as u8);
                            entry.point(0, 0, buttons);
                        }
                        return;
                    }
                    let (guest_width, guest_height) = entry.frame_size;
                    let view = view(width, height, density, guest_width, guest_height);
                    let (x, y) = map_pointer_to_guest(x, y, view, guest_width, guest_height);
                    let buttons = (entry.pointer.2 | pressed as u8) & !(released as u8);
                    // Slint also repeats the position after other events.
                    if !entry.pointer_sent || entry.pointer != (x, y, buttons) {
                        entry.point(x, y, buttons);
                    }
                });
            }
        });
        window.on_wheel({
            let consoles = self.clone();
            move |delta| {
                consoles.with(serial, |entry| {
                    if entry.captured && (entry.absolute || entry.locked) {
                        entry.scroll(delta);
                    }
                });
            }
        });
        window.on_send_ctrl_alt_del({
            let consoles = self.clone();
            move || {
                consoles.with(serial, |entry| {
                    entry.release_keys();
                    for name in ["ControlLeft", "AltLeft", "Delete"] {
                        if let Some((keysym, scancode)) = map_console_key(name, "") {
                            entry.key(HostKey { scancode, keysym }, true);
                        }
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
            entry.capture_next = true;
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
            entry.confinement = None;
            if let Some(window) = entry.window.upgrade().filter(|_| entry.locked) {
                self.host.free_pointer(&window);
            }
            entry.release_all();
            entry.send(Command::Close);
            if let Some(operation) = entry.operation.take() {
                operation.warn(&format!(
                    "The console of {} was closed before it was connected.",
                    entry.machine.name
                ));
            }
        }
    }

    /// Returns whether the event was used here.
    fn host_event(&self, serial: u64, event: HostEvent) -> bool {
        match event {
            HostEvent::Focus(focused) => self.focus_changed(serial, focused),
            // A desktop that draws the title bar does not report clicks on it.
            // Those on other windows take the focus away.
            HostEvent::Left { through_top } => {
                self.with(serial, |entry| entry.pointer_at = None);
                if through_top {
                    self.release_automatically(serial);
                }
            }
            HostEvent::Arranged => self.release_automatically(serial),
            // Nothing of the window may notice a pointer that has to go back.
            HostEvent::Moved(x, y) => {
                let mut strayed = false;
                self.with(serial, |entry| {
                    entry.pointer_at = Some((x, y));
                    strayed = entry.strayed();
                    entry.pull_back();
                });
                return strayed;
            }
            HostEvent::Clicked => {
                let mut strayed = false;
                // With the lock only the button counts, not the position.
                self.with(serial, |entry| strayed = !entry.locked && entry.strayed());
                return strayed;
            }
            HostEvent::Key {
                key,
                pressed,
                repeated,
            } => {
                self.with(serial, |entry| entry.physical_keys = true);
                return self.key(serial, key, pressed, repeated);
            }
            HostEvent::Symbol(name) => {
                self.with(serial, |entry| {
                    entry.symbol = entry.captured.then_some(name);
                });
                self.show_capture(serial);
            }
        }
        false
    }

    /// A key of this computer. Returns whether it was used here.
    fn key(&self, serial: u64, key: HostKey, pressed: bool, repeated: bool) -> bool {
        let host_key = (self.context)().host_key;
        let mut toggle = None;
        let mut used = false;
        let mut explained = false;
        self.with(serial, |entry| {
            explained = pressed && entry.symbol.take().is_some();
            let held = entry.held.contains(&key.scancode);
            if pressed && !held {
                entry.held.push(key.scancode);
            } else if !pressed {
                entry.held.retain(|code| *code != key.scancode);
            }
            if pressed && host_key.completed_by(key.scancode, &entry.held) {
                used = true;
                entry.withheld.clear();
                entry.swallowed.clone_from(&entry.held);
                entry.swallowed.retain(|code| host_key.contains(*code));
                // Holding the shortcut does not switch back and forth.
                if !held && !repeated && entry.state == ConsoleConnectionState::Connected {
                    toggle = Some(!entry.captured);
                }
                return;
            }
            // Still held after the shortcut, perhaps repeating.
            if entry.swallowed.contains(&key.scancode) {
                used = true;
                if !pressed {
                    entry.swallowed.retain(|code| *code != key.scancode);
                }
                return;
            }
            used = entry.captured;
            if entry.captured && pressed && host_key.may_begin_with(key.scancode) {
                if !held {
                    entry.withheld.push(key);
                }
                // Already sent if another key came in between.
                return;
            }
            if pressed || entry.withheld.contains(&key) {
                entry.send_withheld();
            }
            // Without its agreement the desktop acts on this key as well.
            let desktop_key = matches!(key.scancode, 0xe05b | 0xe05c);
            if entry.captured && !(desktop_key && entry.shortcuts_active != Some(true)) {
                entry.key(key, pressed);
            } else if !pressed {
                entry.key(key, false);
            }
        });
        match toggle {
            Some(true) => {
                self.capture(serial);
                if self.window_of(serial).is_some_and(|w| w.get_pointer_over()) {
                    self.lock_relative(serial);
                }
            }
            Some(false) => self.release(serial),
            None if explained => self.show_capture(serial),
            None => {}
        }
        used
    }

    fn window_of(&self, serial: u64) -> Option<ConsoleWindow> {
        let mut window = None;
        self.with(serial, |entry| window = entry.window.upgrade());
        window
    }

    /// Give keyboard and mouse to the machine, with the shortcuts of the desktop if
    /// the desktop agrees.
    fn capture(&self, serial: u64) {
        let mut window = None;
        self.with(serial, |entry| {
            if entry.state == ConsoleConnectionState::Connected && !entry.captured {
                entry.captured = true;
                entry.capture_next = false;
                window = entry.window.upgrade();
            }
        });
        let Some(window) = window else {
            return;
        };
        let grab = self.host.grab_shortcuts(&window);
        let mut number = 0;
        self.with(serial, |entry| {
            entry.shortcuts_active = grab.is_none().then_some(false);
            entry.shortcuts = grab;
            entry.grabs += 1;
            number = entry.grabs;
        });
        self.confine(serial);
        self.check_grab(serial, number);
    }

    /// Read whether the desktop passes its shortcuts on, while it matters.
    fn check_grab(&self, serial: u64, number: u32) {
        let mut again = false;
        self.with(serial, |entry| {
            if let Some(confinement) = &mut entry.confinement {
                confinement.tend();
            }
            entry.pull_back();
            if let Some(grab) = entry.shortcuts.as_mut().filter(|_| entry.grabs == number) {
                entry.shortcuts_active = grab.active();
                again = true;
            }
        });
        self.show_capture(serial);
        if again {
            let consoles = self.clone();
            slint::Timer::single_shot(GRAB_CHECK, move || consoles.check_grab(serial, number));
        }
    }

    /// Give keyboard and mouse back to this computer. Nothing stays pressed.
    fn release(&self, serial: u64) {
        let mut held = None;
        self.with(serial, |entry| {
            entry.release_all();
            entry.captured = false;
            entry.symbol = None;
            entry.shortcuts = None;
            entry.shortcuts_active = None;
            entry.confinement = None;
            if std::mem::take(&mut entry.locked) {
                held = entry.window.upgrade();
            }
        });
        if let Some(window) = held {
            self.host.free_pointer(&window);
        }
        self.show_capture(serial);
    }

    /// The mouse was used outside of the screen of the machine. That releases
    /// the capture unless it is locked.
    fn release_automatically(&self, serial: u64) {
        let mut automatic = false;
        self.with(serial, |entry| {
            automatic = entry.mode == ConsoleCapture::Automatic;
        });
        if automatic {
            self.release(serial);
        }
    }

    /// Another mode for this machine, now and for its next consoles. The
    /// connection and a capture go on.
    fn set_mode(&self, serial: u64, mode: ConsoleCapture) {
        let mut machine = None;
        self.with(serial, |entry| {
            if std::mem::replace(&mut entry.mode, mode) != mode {
                machine = Some(entry.machine.clone());
            }
        });
        let Some(machine) = machine else {
            return;
        };
        self.confine(serial);
        self.show_capture(serial);
        if let Some(path) = &self.captures {
            let saved = prefs::save_console_capture(path, &machine.uri, &machine.id, mode);
            if let Err(error) = saved {
                self.activity.fail("Console", &error.to_string());
            }
        }
    }

    /// Keep the pointer in the picture of the machine during a locked capture, and
    /// only then. Also called when the picture is somewhere else.
    fn confine(&self, serial: u64) {
        let mut window = None;
        self.with(serial, |entry| {
            if entry.captured && entry.mode == ConsoleCapture::Locked {
                window = entry.window.upgrade();
            } else {
                entry.confinement = None;
            }
        });
        let Some(window) = window else {
            return;
        };
        let area = picture_area(&window, self.host.units(&window));
        let mut missing = false;
        self.with(serial, |entry| {
            let moved = std::mem::replace(&mut entry.area, area) != area;
            match &mut entry.confinement {
                Some(confinement) if moved => confinement.change(area),
                Some(_) => {}
                // A pointer that is held in place needs nothing else.
                None => missing = !entry.locked,
            }
        });
        let confinement = missing.then(|| self.host.confine_pointer(&window, area));
        self.with(serial, |entry| {
            if let Some(confinement) = confinement {
                entry.confinement = confinement;
            }
            entry.pull_back();
        });
    }

    /// A click captures. Returns whether it was used up by locking the pointer.
    fn clicked(&self, serial: u64) -> bool {
        self.capture(serial);
        self.lock_relative(serial)
    }

    /// A guest that only knows movement needs the pointer held in place.
    fn lock_relative(&self, serial: u64) -> bool {
        let mut window = None;
        self.with(serial, |entry| {
            if entry.captured && !entry.absolute && !entry.locked {
                window = entry.window.upgrade();
                entry.confinement = None;
            }
        });
        let Some(window) = window else {
            return false;
        };
        let locked = self.host.lock_pointer(&window);
        self.with(serial, |entry| {
            entry.locked = locked;
            entry.moved = (0.0, 0.0);
        });
        self.confine(serial);
        self.show_capture(serial);
        true
    }

    fn mouse_moved(&self, dx: f64, dy: f64) {
        for entry in self.entries().iter_mut() {
            if entry.locked {
                entry.move_by(dx, dy);
            } else {
                entry.reach_edge(dx, dy);
            }
        }
    }

    fn focus_changed(&self, serial: u64, focused: bool) {
        if focused {
            let mut wanted = false;
            self.with(serial, |entry| wanted = entry.capture_next);
            if wanted {
                self.capture(serial);
            }
        } else {
            self.release(serial);
            self.with(serial, |entry| {
                entry.held.clear();
                entry.swallowed.clear();
            });
        }
    }

    fn capture_if_focused(&self, serial: u64) {
        let mut window = None;
        self.with(serial, |entry| {
            if entry.capture_next {
                window = entry.window.upgrade();
            }
        });
        if window.is_some_and(|window| self.host.has_focus(&window)) {
            self.capture(serial);
        }
    }

    fn show_capture(&self, serial: u64) {
        let host_key = (self.context)().host_key;
        let mut shown = None;
        self.with(serial, |entry| {
            shown = Some((
                entry.window.upgrade(),
                entry.capture_text(host_key.label()),
                entry.captured,
                entry.locked,
                entry.absolute,
                entry.cursor.clone(),
                entry.cursor_position,
            ));
        });
        let Some((Some(window), text, captured, locked, absolute, cursor, position)) = shown else {
            return;
        };
        let hidden = window.get_pointer_hidden();
        window.set_capture_text(text.into());
        window.set_captured(captured);
        window.set_pointer_locked(locked);
        // Without a pointer of the guest the one of this computer has to stay.
        window.set_replaces_pointer(
            captured && (locked || (absolute && cursor != GuestCursor::Unknown)),
        );
        window.set_cursor_follows(absolute);
        // A guest that moves its pointer itself is drawn where it says.
        window.set_cursor_placed(!absolute && position.is_some());
        if window.get_pointer_hidden() != hidden {
            self.host.show_pointer(&window, hidden);
        }
    }

    /// The shortcut was changed in the preferences.
    pub fn refresh_hints(&self) {
        let serials: Vec<_> = self.entries().iter().map(|entry| entry.serial).collect();
        for serial in serials {
            self.show_capture(serial);
        }
    }

    /// Tell the guest how large its desktop can be. Guests without a SPICE
    /// agent keep their size, and the picture is scaled.
    fn send_size(&self, serial: u64) {
        let Some(window) = self.window_of(serial) else {
            return;
        };
        let (width, height) = (window.get_screen_width(), window.get_screen_height());
        // A window without a size yet, or a minimized one.
        if width < 64 || height < 64 {
            return;
        }
        self.with(serial, |entry| {
            entry.send(Command::Resize(width as u32, height as u32));
        });
    }

    fn receive(&self, serial: u64, event: Event) {
        match event {
            Event::Pointer { absolute } => {
                let mut unlock = None;
                self.with(serial, |entry| {
                    entry.release_all();
                    entry.absolute = absolute;
                    entry.pointer_sent = false;
                    if absolute && std::mem::take(&mut entry.locked) {
                        unlock = entry.window.upgrade();
                    }
                });
                if let Some(window) = unlock {
                    self.host.free_pointer(&window);
                    self.confine(serial);
                }
                self.show_capture(serial);
            }
            Event::Cursor(cursor) => {
                self.with(serial, |entry| entry.cursor = cursor.clone());
                if let Some(window) = self.window_of(serial) {
                    show_cursor(&window, &cursor);
                }
                self.show_capture(serial);
            }
            Event::CursorPosition(x, y) => {
                let mut first = false;
                self.with(serial, |entry| {
                    first = entry.cursor_position.replace((x, y)).is_none();
                });
                if let Some(window) = self.window_of(serial) {
                    window.set_cursor_x(x);
                    window.set_cursor_y(y);
                }
                if first {
                    self.show_capture(serial);
                }
            }
            Event::Frame(pixels) => {
                let mut window = None;
                self.with(serial, |entry| {
                    entry.frame_pending.store(false, Ordering::Release);
                    entry.commands.wake();
                    let size = (pixels.width(), pixels.height());
                    entry.pointer_sent &= entry.frame_size == size;
                    entry.frame_size = size;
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
                if state == ConsoleConnectionState::Connected {
                    self.send_size(serial);
                }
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
        let mut captured = false;
        self.with(serial, |entry| {
            if state != ConsoleConnectionState::Connected {
                // Nothing can be released on a connection that is gone.
                entry.keys.clear();
                entry.pointer.2 = 0;
                // Every connection starts like this, see `Worker::relay`.
                entry.absolute = true;
                entry.pointer_sent = false;
                entry.cursor = GuestCursor::InPicture;
                entry.cursor_position = None;
                captured = entry.captured;
                // Go on where the user was once the connection is back.
                if state == ConsoleConnectionState::Reconnecting {
                    entry.capture_next |= captured;
                }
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
        if !connected {
            show_cursor(&window, &GuestCursor::InPicture);
        }
        let was_connected = window.get_connected();
        window.set_status_label(state.label().into());
        window.set_status_message(status.message.as_str().into());
        window.set_password_needed(status.needs_password);
        window.set_connected(connected);
        window.set_waiting(matches!(
            state,
            ConsoleConnectionState::Connecting | ConsoleConnectionState::Reconnecting
        ));
        if captured {
            self.release(serial);
        }
        self.show_capture(serial);
        if connected && !was_connected {
            window.invoke_focus_screen();
            self.capture_if_focused(serial);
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

/// The order of the list in the window.
const MODES: [ConsoleCapture; 2] = [ConsoleCapture::Locked, ConsoleCapture::Automatic];

fn mode_index(mode: ConsoleCapture) -> i32 {
    MODES.iter().position(|item| *item == mode).unwrap_or(0) as i32
}

fn mode_at(index: i32) -> ConsoleCapture {
    let index = usize::try_from(index).unwrap_or(0);
    MODES.get(index).copied().unwrap_or_default()
}

fn show_cursor(window: &ConsoleWindow, cursor: &GuestCursor) {
    let GuestCursor::Shape(shape) = cursor else {
        window.set_cursor_image(Image::default());
        return;
    };
    let pixels = SharedPixelBuffer::clone_from_slice(&shape.rgba, shape.width, shape.height);
    window.set_cursor_image(Image::from_rgba8_premultiplied(pixels));
    window.set_cursor_hot_x(shape.hot_x as i32);
    window.set_cursor_hot_y(shape.hot_y as i32);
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

/// Where a locked capture keeps the mouse, in units of the window system. These
/// are whole numbers there: the picture may get a part of a unit more of the black
/// bars, but never anything of the bars of the window.
fn picture_area(window: &ConsoleWindow, units: f64) -> Area {
    let (space, picture) = (window.get_picture_space(), window.get_picture());
    let scaled = |value: f32| f64::from(value) * units;
    // Rounding errors of the toolkit must not cost a unit.
    let (up, down) = (
        |value: f64| (value - 0.01).ceil() as i32,
        |value: f64| (value + 0.01).floor() as i32,
    );
    let space = Area {
        left: up(scaled(space.x)),
        top: up(scaled(space.y)),
        right: down(scaled(space.x + space.width)),
        bottom: down(scaled(space.y + space.height)),
    };
    let area = Area {
        left: down(scaled(picture.x)).max(space.left),
        top: down(scaled(picture.y)).max(space.top),
        right: up(scaled(picture.x + picture.width)).min(space.right),
        bottom: up(scaled(picture.y + picture.height)).min(space.bottom),
    };
    // Before the first picture.
    if area.left < area.right && area.top < area.bottom {
        area
    } else {
        space
    }
}

/// Fit the picture into the window. A guest that follows the size of the window
/// is shown pixel by pixel, because even a slight enlargement blurs text. Some
/// guests round their size down, which leaves a narrow border.
fn view(
    width: f32,
    height: f32,
    density: f32,
    guest_width: u32,
    guest_height: u32,
) -> veyron_core::vm::ScaledView {
    let mut fit = scale_framebuffer(
        guest_width,
        guest_height,
        width,
        height,
        DisplayScaleMode::FitToWindow,
        1.0,
    );
    let spare = |space: f32, pixels: u32| (space * density + 0.01).floor() - pixels as f32;
    let (right, below) = (spare(width, guest_width), spare(height, guest_height));
    if (0.0..=ROUNDED_OFF).contains(&right) && (0.0..=ROUNDED_OFF).contains(&below) {
        fit.scale = 1.0 / density;
        fit.width = guest_width as f32 / density;
        fit.height = guest_height as f32 / density;
        fit.offset_x = (right / 2.0).floor() / density;
        fit.offset_y = (below / 2.0).floor() / density;
    }
    fit
}

/// How many pixels a guest may leave out when it follows the window.
const ROUNDED_OFF: f32 = 16.0;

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
    use std::sync::mpsc::{channel, Receiver, Sender};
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
        /// Another size for the desktop.
        Size(u16, u16),
        Key(u32, bool),
        Pointer(u16, u16, u8),
    }

    /// A VNC server with a red screen, 200x100 at first.
    struct Server {
        port: u16,
        /// Connections accepted so far.
        connections: Arc<AtomicUsize>,
        open: Arc<Mutex<Option<TcpStream>>>,
        size: Arc<Mutex<(u8, u8)>>,
        received: Receiver<Received>,
    }

    impl Server {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let connections = Arc::new(AtomicUsize::new(0));
            let open = Arc::new(Mutex::new(None));
            let size = Arc::new(Mutex::new((200, 100)));
            let (sender, received) = channel();
            std::thread::spawn({
                let (connections, open) = (Arc::clone(&connections), Arc::clone(&open));
                let size = Arc::clone(&size);
                move || {
                    for stream in listener.incoming() {
                        let stream = stream.unwrap();
                        *open.lock().unwrap() = Some(stream.try_clone().unwrap());
                        connections.fetch_add(1, Ordering::SeqCst);
                        let _ = Self::serve(stream, &sender, &size);
                    }
                }
            });
            Self {
                port,
                connections,
                open,
                size,
                received,
            }
        }

        fn serve(
            mut stream: TcpStream,
            sender: &Sender<Received>,
            size: &Mutex<(u8, u8)>,
        ) -> std::io::Result<()> {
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
            (init[1], init[3]) = *size.lock().unwrap();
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
                            let (width, height) = *size.lock().unwrap();
                            let mut update = vec![0, 0, 0, 1, 0, 0, 0, 0, 0, width, 0, height];
                            update.extend([0; 4]);
                            let pixels = usize::from(width) * usize::from(height);
                            update.extend([0, 0, 255, 0].repeat(pixels));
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
                    251 => {
                        let body = skip(&mut stream, 23)?;
                        let _ = sender.send(Received::Size(
                            u16::from_be_bytes([body[1], body[2]]),
                            u16::from_be_bytes([body[3], body[4]]),
                        ));
                    }
                    other => panic!("unexpected message {other}"),
                }
            }
        }

        /// Tell the client something with an otherwise empty picture.
        fn announce(&self, x: u16, width: u8, height: u8, encoding: i32) {
            let mut update = vec![0, 0, 0, 1];
            update.extend(x.to_be_bytes());
            update.extend([0, 0, 0, width, 0, height]);
            update.extend(encoding.to_be_bytes());
            let mut open = self.open.lock().unwrap();
            open.as_mut().unwrap().write_all(&update).unwrap();
        }

        fn resize(&self, width: u8, height: u8) {
            *self.size.lock().unwrap() = (width, height);
            self.announce(0, width, height, -223);
        }

        /// As QEMU does for a guest that can change its size.
        fn accept_sizes(&self) {
            let (width, height) = *self.size.lock().unwrap();
            self.announce(0, width, height, -308);
            let mut open = self.open.lock().unwrap();
            open.as_mut().unwrap().write_all(&[0; 4]).unwrap();
        }

        /// A pointer of `width` x 1 pixels, with the hot spot on the last one.
        fn send_cursor(&self, width: u8) {
            let height = width.min(1);
            let mut update = vec![0, 0, 0, 1, 0, width.saturating_sub(1), 0, 0];
            update.extend([0, width, 0, height]);
            update.extend((-239i32).to_be_bytes());
            update.extend([255].repeat(usize::from(width) * 4));
            update.extend([255].repeat(usize::from(height)));
            let mut open = self.open.lock().unwrap();
            open.as_mut().unwrap().write_all(&update).unwrap();
        }

        fn set_absolute(&self, absolute: bool) {
            self.announce(u16::from(absolute), 0, 0, -257);
        }

        fn assert_quiet(&self) {
            std::thread::sleep(Duration::from_millis(60));
            assert_eq!(self.received.try_recv().ok(), None);
        }

        fn expect_keys(&self, keys: &[(u32, bool)]) {
            for (keysym, pressed) in keys {
                assert_eq!(self.next(), Received::Key(*keysym, *pressed));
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

    /// A desktop that agrees to what is asked, or not.
    #[derive(Default)]
    struct FakeDesktop {
        refuses_shortcuts: AtomicBool,
        has_no_focus: AtomicBool,
        /// Grabs that exist at this moment.
        grabs: Arc<AtomicUsize>,
        locked: AtomicBool,
        /// Where the pointer is held, if it is.
        area: Arc<Mutex<Option<Area>>>,
        /// Where it was put.
        pulled: Arc<Mutex<Vec<(f64, f64)>>>,
        refuses_confinement: AtomicBool,
        hides_pointer: AtomicBool,
    }

    struct FakeGrab(bool, Arc<AtomicUsize>);

    impl ShortcutGrab for FakeGrab {
        fn active(&mut self) -> Option<bool> {
            Some(self.0)
        }
    }

    impl Drop for FakeGrab {
        fn drop(&mut self) {
            self.1.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct FakeConfinement(Arc<Mutex<Option<Area>>>, Arc<Mutex<Vec<(f64, f64)>>>);

    impl Confinement for FakeConfinement {
        fn change(&mut self, area: Area) {
            *self.0.lock().unwrap() = Some(area);
        }

        fn pull(&mut self, position: (f64, f64)) {
            self.1.lock().unwrap().push(position);
        }
    }

    impl Drop for FakeConfinement {
        fn drop(&mut self) {
            *self.0.lock().unwrap() = None;
        }
    }

    impl Host for FakeDesktop {
        fn grab_shortcuts(&self, _window: &ConsoleWindow) -> Option<Box<dyn ShortcutGrab>> {
            self.grabs.fetch_add(1, Ordering::SeqCst);
            let agrees = !self.refuses_shortcuts.load(Ordering::SeqCst);
            Some(Box::new(FakeGrab(agrees, Arc::clone(&self.grabs))))
        }

        fn lock_pointer(&self, _window: &ConsoleWindow) -> bool {
            // Wayland ends the connection of a window that asks for both.
            assert!(self.area.lock().unwrap().is_none());
            self.locked.store(true, Ordering::SeqCst);
            true
        }

        fn confine_pointer(
            &self,
            _window: &ConsoleWindow,
            area: Area,
        ) -> Option<Box<dyn Confinement>> {
            assert!(!self.locked.load(Ordering::SeqCst));
            if self.refuses_confinement.load(Ordering::SeqCst) {
                return None;
            }
            let previous = self.area.lock().unwrap().replace(area);
            assert!(previous.is_none());
            Some(Box::new(FakeConfinement(
                Arc::clone(&self.area),
                Arc::clone(&self.pulled),
            )))
        }

        fn free_pointer(&self, _window: &ConsoleWindow) {
            self.locked.store(false, Ordering::SeqCst);
        }

        fn show_pointer(&self, _window: &ConsoleWindow, visible: bool) {
            self.hides_pointer.store(!visible, Ordering::SeqCst);
        }

        fn has_focus(&self, _window: &ConsoleWindow) -> bool {
            !self.has_no_focus.load(Ordering::SeqCst)
        }
    }

    type Answer = Arc<Mutex<Box<dyn FnMut() -> Result<ConsoleEndpoint> + Send>>>;

    struct Test {
        consoles: Consoles,
        answer: Answer,
        jobs: Receiver<Job>,
        open_after_start: Arc<AtomicBool>,
        host_key: Arc<Mutex<ConsoleHostKey>>,
        desktop: Arc<FakeDesktop>,
        main: AppWindow,
        operations: OperationsWindow,
        _notice: NoticeWindow,
        folder: PathBuf,
    }

    impl Drop for Test {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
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
            let host_key = Arc::new(Mutex::new(ConsoleHostKey::RightControl));
            let desktop = Arc::new(FakeDesktop::default());
            let (post, jobs) = channel::<Job>();
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let folder = std::env::temp_dir().join(format!(
                "veyron-consoles-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            let consoles = Consoles {
                entries: Arc::default(),
                endpoint: Arc::new({
                    let answer = Arc::clone(&answer);
                    move |_| answer.lock().unwrap()()
                }),
                activity: Activity::new(&main, &operations, &notice),
                context: Arc::new({
                    let open_after_start = Arc::clone(&open_after_start);
                    let host_key = Arc::clone(&host_key);
                    move || Context {
                        theme: 0,
                        host_key: *host_key.lock().unwrap(),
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
                host: Arc::clone(&desktop) as Arc<dyn Host>,
                captures: Some(folder.join("console-capture.json")),
            };
            Self {
                consoles,
                answer,
                jobs,
                open_after_start,
                host_key,
                desktop,
                main,
                operations,
                _notice: notice,
                folder,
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

        fn serial(&self) -> u64 {
            self.consoles.entries()[0].serial
        }

        /// A key of the keyboard. Returns whether the console took it.
        fn key(&self, scancode: u32, keysym: u32, pressed: bool) -> bool {
            let key = HostKey { scancode, keysym };
            self.consoles.key(self.serial(), key, pressed, false)
        }

        fn confined(&self) -> bool {
            self.area().is_some()
        }

        fn area(&self) -> Option<Area> {
            *self.desktop.area.lock().unwrap()
        }

        /// What the desktop reports. Returns whether the window must not see it.
        fn reports(&self, event: HostEvent) -> bool {
            self.consoles.host_event(self.serial(), event)
        }

        /// Where the pointer was put since the last call.
        fn pulled(&self) -> Vec<(f64, f64)> {
            std::mem::take(&mut *self.desktop.pulled.lock().unwrap())
        }

        /// Choose from the list in the console window.
        fn choose(&self, window: &ConsoleWindow, index: i32) {
            window.set_capture_mode(index);
            window.invoke_capture_mode_selected(index);
            slint::platform::update_timers_and_animations();
        }

        fn tap_right_control_as_ordinary_key(&self, window: &ConsoleWindow) {
            assert!(!self.key(0xe01d, 0xffe4, true));
            self.key(0xe01d, 0xffe4, false);
            assert!(!window.get_captured());
        }

        fn tap_host_key(&self) {
            assert!(self.key(0xe01d, 0xffe4, true));
            self.key(0xe01d, 0xffe4, false);
        }

        /// Handle the events that already arrived.
        fn settle(&self) {
            while let Ok(job) = self.jobs.recv_timeout(Duration::from_millis(100)) {
                job();
            }
        }

        /// The newest entry of the history: kind and text.
        fn last_operation(&self) -> (String, String) {
            self.consoles.activity.show_now();
            let entry = slint::Model::row_data(&self.operations.get_entries(), 0).unwrap();
            (entry.kind.into(), entry.detail.into())
        }
    }

    /// Height of the toolbar and the line about the keyboard.
    const BARS: f32 = 70.0;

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
        // Nothing listens there. A port that was free a moment ago can be given
        // to another test, or to this connection itself.
        const CLOSED: u16 = 1;
        let mut test = Test::new(|| {
            Ok(ConsoleEndpoint {
                protocol: ConsoleProtocol::Vnc,
                host: None,
                port: Some(CLOSED),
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
        test.until("first end", || !window.get_connected());
        test.until("second connection", || window.get_connected());
        assert_eq!(server.connections(), 2);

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
        // The window still shows the first connection until it notices.
        test.until("first end", || !window.get_connected());
        test.until("second connection", || window.get_connected());
        assert_eq!(server.connections(), 2);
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
        slint.set_size(LogicalSize::new(800.0, 600.0 + BARS));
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
        let position = LogicalPosition::new(400.0, 300.0 + BARS);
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

        test.choose(&window, 1);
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

        // That was a click outside of the screen.
        assert!(!window.get_captured());
        press(Key::ControlR.into());
        release(Key::ControlR.into());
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
    fn the_windows_key_reaches_only_one_of_the_two_systems() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.consoles.open(guest());
        let window = test.connected();
        assert!(window.get_captured());
        assert_eq!(
            window.get_capture_text(),
            "Keyboard and mouse captured · Right Ctrl releases"
        );
        assert!(test.key(0xe05b, 0xffeb, true));
        assert!(test.key(0x1f, 0x73, true));
        assert!(test.key(0x1f, 0x73, false));
        assert!(test.key(0xe05b, 0xffeb, false));
        server.expect_keys(&[(0xffeb, true), (0x73, true), (0x73, false), (0xffeb, false)]);

        // This desktop opens its own menu, so the guest must not.
        test.tap_host_key();
        test.desktop.refuses_shortcuts.store(true, Ordering::SeqCst);
        test.tap_host_key();
        assert!(window
            .get_capture_text()
            .contains("except desktop shortcuts"));
        test.key(0xe05b, 0xffeb, true);
        test.key(0xe05b, 0xffeb, false);
        test.key(0x2a, 0xffe1, true);
        test.key(0x2a, 0xffe1, false);
        server.expect_keys(&[(0xffe1, true), (0xffe1, false)]);
        server.assert_quiet();
    }

    /// Scancode and keysym of F1 to F12.
    fn function_keys() -> impl Iterator<Item = (u32, u32)> {
        (0x3b..=0x44).chain(0x57..=0x58).zip(0xffbe..)
    }

    const CONTROL: (u32, u32) = (0x1d, 0xffe3);
    const SHIFT: (u32, u32) = (0x2a, 0xffe1);
    const ALT: (u32, u32) = (0x38, 0xffe9);

    #[test]
    fn function_keys_reach_the_guest_with_every_modifier() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.consoles.open(guest());
        let window = test.connected();
        // Ctrl+Alt+F keys must also get through if the shortcut begins like them.
        for host_key in [
            ConsoleHostKey::RightAltEnter,
            ConsoleHostKey::ControlAlt,
            ConsoleHostKey::ControlShiftAlt,
        ] {
            *test.host_key.lock().unwrap() = host_key;
            for modifiers in [
                &[][..],
                &[CONTROL],
                &[SHIFT],
                &[ALT],
                &[CONTROL, SHIFT],
                &[ALT, SHIFT],
            ] {
                for key in function_keys() {
                    let pressed: Vec<_> = modifiers.iter().copied().chain([key]).collect();
                    for (scancode, keysym) in &pressed {
                        assert!(test.key(*scancode, *keysym, true));
                    }
                    for (scancode, keysym) in pressed.iter().rev() {
                        assert!(test.key(*scancode, *keysym, false));
                    }
                    let sent: Vec<_> = pressed.iter().map(|key| (key.1, true)).collect();
                    server.expect_keys(&sent);
                    let sent: Vec<_> = pressed.iter().rev().map(|key| (key.1, false)).collect();
                    server.expect_keys(&sent);
                }
            }
            assert!(window.get_captured());
        }
        server.assert_quiet();
    }

    #[test]
    fn function_keys_belong_to_the_host_unless_captured() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.consoles.open(guest());
        let window = test.connected();
        let grabs = || test.desktop.grabs.load(Ordering::SeqCst);
        let host_gets_them = || {
            assert!(!window.get_captured());
            assert_eq!(grabs(), 0);
            assert!(!test.key(CONTROL.0, CONTROL.1, true));
            for (scancode, keysym) in function_keys() {
                assert!(!test.key(scancode, keysym, true));
                assert!(!test.key(scancode, keysym, false));
            }
            assert!(!test.key(CONTROL.0, CONTROL.1, false));
            server.assert_quiet();
        };
        assert_eq!(grabs(), 1);
        // A held key is released in the guest together with the capture.
        test.key(0x3f, 0xffc2, true);
        test.tap_host_key();
        server.expect_keys(&[(0xffc2, true), (0xffc2, false)]);
        test.key(0x3f, 0xffc2, false);
        host_gets_them();

        test.tap_host_key();
        assert_eq!(grabs(), 1);
        test.key(CONTROL.0, CONTROL.1, true);
        test.key(0x3c, 0xffbf, true);
        test.consoles.focus_changed(test.serial(), false);
        server.expect_keys(&[
            (0xffe3, true),
            (0xffbf, true),
            (0xffbf, false),
            (0xffe3, false),
        ]);
        host_gets_them();
        // Coming back does not capture by itself.
        test.consoles.focus_changed(test.serial(), true);
        host_gets_them();

        // The button works in both states. With automatic release it leaves the
        // keyboard to the host.
        test.choose(&window, 1);
        for captured in [false, true] {
            if captured {
                test.tap_host_key();
            }
            click(&window, "Ctrl+Alt+Del");
            server.expect_keys(&[
                (0xffe3, true),
                (0xffe9, true),
                (0xffff, true),
                (0xffff, false),
                (0xffe9, false),
                (0xffe3, false),
            ]);
            host_gets_them();
        }

        // Neither does a closed window keep the shortcuts of the desktop.
        test.tap_host_key();
        assert_eq!(grabs(), 1);
        test.consoles.close(test.serial());
        assert_eq!(grabs(), 0);
    }

    #[test]
    fn a_symbol_instead_of_a_function_key_is_explained() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.consoles.open(guest());
        let window = test.connected();
        let send = |event| test.consoles.host_event(test.serial(), event);
        let explained = || window.get_capture_text().contains("is not a function key");
        let brightness = || HostEvent::Symbol("Brightness down");
        // Nothing the guest could get.
        send(brightness());
        server.assert_quiet();
        assert_eq!(
            window.get_capture_text(),
            "Brightness down is not a function key · For F1–F12 hold Fn or switch Fn lock (often Fn+Esc) · Right Ctrl releases"
        );
        // Until a key works again.
        test.key(0x3f, 0xffc2, true);
        assert!(!explained());
        test.key(0x3f, 0xffc2, false);
        server.expect_keys(&[(0xffc2, true), (0xffc2, false)]);

        // Released, the key is none of our business.
        send(brightness());
        assert!(explained());
        test.tap_host_key();
        assert!(!explained());
        send(brightness());
        assert!(!explained());
        test.tap_host_key();
        assert!(!explained());
    }

    #[test]
    fn nothing_stays_pressed_when_the_window_loses_the_focus() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.consoles.open(guest());
        let window = test.connected();
        window
            .window()
            .set_size(LogicalSize::new(800.0, 600.0 + BARS));
        let position = LogicalPosition::new(400.0, 300.0 + BARS);
        let button = PointerEventButton::Left;
        let dispatch = |event| window.window().dispatch_event(event);
        dispatch(WindowEvent::PointerMoved { position });
        dispatch(WindowEvent::PointerPressed { position, button });
        while server.next() != Received::Pointer(100, 50, 1) {}
        test.key(0x1d, 0xffe3, true);
        test.key(0x38, 0xffe9, true);
        test.key(0xe05b, 0xffeb, true);
        server.expect_keys(&[(0xffe3, true), (0xffe9, true), (0xffeb, true)]);
        assert_eq!(test.desktop.grabs.load(Ordering::SeqCst), 1);

        test.consoles.focus_changed(test.serial(), false);
        server.expect_keys(&[(0xffeb, false), (0xffe9, false), (0xffe3, false)]);
        assert_eq!(server.next(), Received::Pointer(100, 50, 0));
        assert!(!window.get_captured());
        // The desktop has its shortcuts back.
        assert_eq!(test.desktop.grabs.load(Ordering::SeqCst), 0);
        // The releases come late, or not at all.
        assert!(!test.key(0x1d, 0xffe3, false));
        test.consoles.focus_changed(test.serial(), true);
        assert!(!test.key(0x1e, 0x61, true));
        server.assert_quiet();
        assert!(window.get_capture_text().contains("not captured"));

        dispatch(WindowEvent::PointerReleased { position, button });
        dispatch(WindowEvent::PointerPressed { position, button });
        assert!(window.get_captured());
    }

    #[test]
    fn the_shortcut_captures_and_releases() {
        let server = Server::start();
        let test = Test::serving(&server);
        // A console that opens by itself leaves the keyboard alone.
        test.consoles.after_start(guest());
        let window = test.connected();
        assert!(!window.get_captured());
        assert!(!test.key(0x1e, 0x61, true));
        test.key(0x1e, 0x61, false);
        server.assert_quiet();

        test.tap_host_key();
        assert!(window.get_captured());
        // Holding it down is one press.
        let key = HostKey {
            scancode: 0xe01d,
            keysym: 0xffe4,
        };
        assert!(test.consoles.key(test.serial(), key, true, false));
        assert!(test.consoles.key(test.serial(), key, true, true));
        assert!(!window.get_captured());
        test.key(0xe01d, 0xffe4, false);
        server.assert_quiet();

        // Another shortcut from the preferences.
        *test.host_key.lock().unwrap() = ConsoleHostKey::ControlAlt;
        test.consoles.refresh_hints();
        assert!(window.get_capture_text().contains("Ctrl+Alt"));
        test.tap_right_control_as_ordinary_key(&window);
        test.key(0x1d, 0xffe3, true);
        test.key(0x38, 0xffe9, true);
        assert!(window.get_captured());
        test.key(0x38, 0xffe9, false);
        test.key(0x1d, 0xffe3, false);
        server.assert_quiet();
        test.key(0x1d, 0xffe3, true);
        test.key(0x38, 0xffe9, true);
        assert!(!window.get_captured());
        // The guest did not even see the beginning of the shortcut.
        server.assert_quiet();
    }

    const RIGHT_ALT: (u32, u32) = (0xe038, 0xffea);
    const ENTER: (u32, u32) = (0x1c, 0xff0d);

    /// The default shortcut, in a window of 800x600 with a 200x100 picture.
    fn with_default_shortcut(server: &Server) -> (Test, ConsoleWindow) {
        let test = Test::serving(server);
        *test.host_key.lock().unwrap() = ConsoleHostKey::parse("");
        test.consoles.after_start(guest());
        let window = test.connected();
        window
            .window()
            .set_size(LogicalSize::new(800.0, 600.0 + BARS));
        (test, window)
    }

    fn press_default_shortcut(test: &Test) {
        test.key(RIGHT_ALT.0, RIGHT_ALT.1, true);
        assert!(test.key(ENTER.0, ENTER.1, true));
        // Right Alt first, while Enter still repeats.
        test.key(RIGHT_ALT.0, RIGHT_ALT.1, false);
        let key = HostKey {
            scancode: ENTER.0,
            keysym: ENTER.1,
        };
        assert!(test.consoles.key(test.serial(), key, true, true));
        test.key(ENTER.0, ENTER.1, false);
    }

    #[test]
    fn right_alt_and_enter_capture_and_release_unseen_by_the_guest() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        assert!(window.get_capture_text().contains("Right Alt+Enter"));
        for _ in 0..3 {
            press_default_shortcut(&test);
            assert!(window.get_captured());
            press_default_shortcut(&test);
            assert!(!window.get_captured());
        }
        assert!(test.consoles.entries()[0].held.is_empty());
        server.assert_quiet();

        // Other held keys are released, and only those.
        press_default_shortcut(&test);
        test.key(0x2a, 0xffe1, true);
        test.key(0x1e, 0x41, true);
        test.key(0x2a, 0xffe1, false);
        press_default_shortcut(&test);
        server.expect_keys(&[(0xffe1, true), (0x41, true), (0xffe1, false), (0x41, false)]);
        server.assert_quiet();
    }

    #[test]
    fn the_guest_keeps_right_alt_for_everything_else() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        press_default_shortcut(&test);
        // AltGr with a letter.
        assert!(test.key(RIGHT_ALT.0, RIGHT_ALT.1, true));
        server.assert_quiet();
        test.key(0x10, 0x71, true);
        test.key(0x10, 0x71, false);
        test.key(RIGHT_ALT.0, RIGHT_ALT.1, false);
        server.expect_keys(&[(0xffea, true), (0x71, true), (0x71, false), (0xffea, false)]);
        // Alone, and with a click.
        test.key(RIGHT_ALT.0, RIGHT_ALT.1, true);
        test.key(RIGHT_ALT.0, RIGHT_ALT.1, false);
        server.expect_keys(&[(0xffea, true), (0xffea, false)]);
        test.key(RIGHT_ALT.0, RIGHT_ALT.1, true);
        let position = LogicalPosition::new(400.0, 300.0 + BARS);
        let button = PointerEventButton::Left;
        window
            .window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        server.expect_keys(&[(0xffea, true)]);
        assert_eq!(server.next(), Received::Pointer(100, 50, 1));
        // Another program gets the keyboard in the middle of the shortcut.
        test.consoles.focus_changed(test.serial(), false);
        server.expect_keys(&[(0xffea, false)]);
        assert_eq!(server.next(), Received::Pointer(100, 50, 0));
        test.consoles.focus_changed(test.serial(), true);
        assert!(!test.key(ENTER.0, ENTER.1, true));
        server.assert_quiet();
        // Enter alone, and with the left Alt key, is for the guest.
        test.key(ENTER.0, ENTER.1, false);
        press_default_shortcut(&test);
        test.key(0x38, 0xffe9, true);
        test.key(ENTER.0, ENTER.1, true);
        server.expect_keys(&[(0xffe9, true), (0xff0d, true)]);
        assert!(window.get_captured());
    }

    #[test]
    fn only_one_pointer_is_visible() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        let hidden = || test.desktop.hides_pointer.load(Ordering::SeqCst);
        let move_to = |x, y| {
            let position = LogicalPosition::new(x, y);
            window
                .window()
                .dispatch_event(WindowEvent::PointerMoved { position });
        };
        let drawn = || {
            ElementQuery::from_root(&window)
                .match_accessible_role(AccessibleRole::Image)
                .match_accessible_label("Pointer of guest")
                .find_first()
        };
        // Not captured: the guest does not follow, and the host shows its own.
        move_to(400.0, 300.0 + BARS);
        assert!(!window.get_pointer_hidden());
        server.assert_quiet();
        // At once, without another movement of the mouse.
        press_default_shortcut(&test);
        assert!(window.get_pointer_hidden() && hidden());
        press_default_shortcut(&test);
        assert!(!window.get_pointer_hidden() && !hidden());

        press_default_shortcut(&test);
        // Over the black bars, the toolbar, and outside of the window.
        move_to(400.0, 50.0 + BARS);
        assert!(!window.get_pointer_hidden());
        move_to(400.0, 300.0 + BARS);
        assert!(window.get_pointer_hidden());
        move_to(400.0, 20.0);
        assert!(!window.get_pointer_hidden());
        move_to(400.0, 300.0 + BARS);
        window.window().dispatch_event(WindowEvent::PointerExited);
        assert!(!window.get_pointer_hidden());
        // That alone does not end the capture.
        assert!(window.get_captured());
        move_to(400.0, 300.0 + BARS);
        assert!(window.get_pointer_hidden() && drawn().is_none());

        // The guest sends its pointer separately: 2x1 pixels, hot spot (1, 0).
        server.send_cursor(2);
        test.until("pointer", || drawn().is_some());
        assert!(window.get_pointer_hidden());
        let (at, size) = (
            drawn().unwrap().absolute_position(),
            drawn().unwrap().size(),
        );
        assert_eq!((at.x, at.y), (400.0 - 4.0, 300.0 + BARS));
        assert_eq!((size.width, size.height), (8.0, 4.0));
        // The guest hides it.
        server.send_cursor(0);
        test.until("no pointer", || drawn().is_none());
        assert!(window.get_pointer_hidden());

        // One that cannot be shown leaves the pointer of the host.
        let serial = test.serial();
        test.consoles
            .receive(serial, Event::Cursor(GuestCursor::Unknown));
        assert!(!window.get_pointer_hidden() && !hidden());
        test.consoles
            .receive(serial, Event::Cursor(GuestCursor::InPicture));
        assert!(hidden());
        test.consoles.focus_changed(serial, false);
        assert!(!window.get_pointer_hidden() && !hidden());
    }

    #[test]
    fn a_pointer_that_moves_by_itself_is_drawn_where_the_guest_has_it() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        server.send_cursor(2);
        server.set_absolute(false);
        test.until("relative mode", || !test.consoles.entries()[0].absolute);
        let position = LogicalPosition::new(400.0, 300.0 + BARS);
        window
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        // The shortcut also locks the mouse if it is over the picture.
        press_default_shortcut(&test);
        assert!(test.desktop.locked.load(Ordering::SeqCst));
        test.consoles
            .receive(test.serial(), Event::CursorPosition(10, 20));
        let drawn = ElementQuery::from_root(&window)
            .match_accessible_label("Pointer of guest")
            .find_first()
            .unwrap();
        let at = drawn.absolute_position();
        assert_eq!((at.x, at.y), (40.0 - 4.0, 180.0 + BARS));
        press_default_shortcut(&test);
        assert!(!test.desktop.locked.load(Ordering::SeqCst));
    }

    #[test]
    fn a_click_outside_the_screen_releases_an_automatic_capture() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        test.choose(&window, 1);
        let dispatch = |event| window.window().dispatch_event(event);
        let button = PointerEventButton::Left;
        let click_at = |x, y| {
            let position = LogicalPosition::new(x, y);
            dispatch(WindowEvent::PointerMoved { position });
            dispatch(WindowEvent::PointerPressed { position, button });
            let captured = window.get_captured();
            dispatch(WindowEvent::PointerReleased { position, button });
            captured
        };
        for (place, x, y) in [
            ("toolbar", 300.0, 2.0),
            ("status", 300.0, 22.0),
            ("line about the capture", 400.0, 57.0),
            ("black bar", 400.0, 20.0 + BARS),
            ("other black bar", 400.0, 590.0 + BARS),
        ] {
            // The click that captures also reaches the guest.
            assert!(click_at(400.0, 300.0 + BARS), "{place}");
            while server.next() != Received::Pointer(100, 50, 1) {}
            assert_eq!(server.next(), Received::Pointer(100, 50, 0));
            test.key(0x1d, 0xffe3, true);
            server.expect_keys(&[(0xffe3, true)]);
            assert!(!click_at(x, y), "{place}");
            while server.next() != Received::Key(0xffe3, false) {}
            test.key(0x1d, 0xffe3, false);
            assert_eq!(test.desktop.grabs.load(Ordering::SeqCst), 0);
            server.assert_quiet();
        }

        // The buttons too, and this one still does its work.
        assert!(click_at(400.0, 300.0 + BARS));
        while server.next() != Received::Pointer(100, 50, 1) {}
        assert_eq!(server.next(), Received::Pointer(100, 50, 0));
        let send = self::button(&window, "Ctrl+Alt+Del");
        let (at, size) = (send.absolute_position(), send.size());
        click_at(at.x + size.width / 2.0, at.y + size.height / 2.0);
        assert!(!window.get_captured());
        while server.next() != Received::Key(0xffff, true) {}
        server.expect_keys(&[(0xffff, false), (0xffe9, false), (0xffe3, false)]);
        server.assert_quiet();
    }

    #[test]
    fn the_title_bar_and_other_programs_release_an_automatic_capture() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        test.choose(&window, 1);
        let serial = test.serial();
        let button = PointerEventButton::Left;
        let position = LogicalPosition::new(400.0, 300.0 + BARS);
        let dispatch = |event| window.window().dispatch_event(event);
        let capture = || {
            dispatch(WindowEvent::PointerMoved { position });
            dispatch(WindowEvent::PointerPressed { position, button });
            while server.next() != Received::Pointer(100, 50, 1) {}
            assert!(window.get_captured() && window.get_pointer_hidden());
            // The mouse can leave the window at any time.
            assert!(!test.confined());
        };
        for event in [
            // To the title bar, also if that moves or resizes the window.
            HostEvent::Left { through_top: true },
            HostEvent::Arranged,
            // A click on another program.
            HostEvent::Focus(false),
        ] {
            capture();
            test.key(0x1d, 0xffe3, true);
            server.expect_keys(&[(0xffe3, true)]);
            test.consoles.host_event(serial, event);
            // Keyboard, button, pointer, and the shortcuts of the desktop.
            server.expect_keys(&[(0xffe3, false)]);
            assert_eq!(server.next(), Received::Pointer(100, 50, 0));
            assert!(!window.get_captured() && !window.get_pointer_hidden());
            assert!(!test.desktop.hides_pointer.load(Ordering::SeqCst));
            assert_eq!(test.desktop.grabs.load(Ordering::SeqCst), 0);
            test.key(0x1d, 0xffe3, false);
            dispatch(WindowEvent::PointerReleased { position, button });
            // Coming back is not enough. Only a click or the shortcut is.
            test.consoles.host_event(serial, HostEvent::Focus(true));
            dispatch(WindowEvent::PointerMoved { position });
            assert!(!window.get_captured());
            server.assert_quiet();
        }
        // The mouse only left the window, so typing goes on.
        capture();
        test.consoles
            .host_event(serial, HostEvent::Left { through_top: false });
        assert!(window.get_captured());
        assert!(test.key(0x1e, 0x61, true));
        server.expect_keys(&[(0x61, true)]);
    }

    fn move_to(window: &ConsoleWindow, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        window
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        slint::platform::update_timers_and_animations();
    }

    fn click_at(window: &ConsoleWindow, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        move_to(window, x, y);
        for event in [
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            window.window().dispatch_event(event);
        }
        slint::platform::update_timers_and_animations();
    }

    fn click_button(window: &ConsoleWindow, label: &str) {
        let element = button(window, label);
        let (at, size) = (element.absolute_position(), element.size());
        click_at(window, at.x + size.width / 2.0, at.y + size.height / 2.0);
    }

    #[test]
    fn a_locked_capture_is_the_default_and_only_the_shortcut_ends_it() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        assert_eq!(window.get_capture_mode(), 0);
        assert!(!test.confined());
        click_at(&window, 400.0, 300.0 + BARS);
        assert!(window.get_captured() && test.confined());
        while server.next() != Received::Pointer(100, 50, 1) {}
        assert_eq!(server.next(), Received::Pointer(100, 50, 0));

        // Neither the bars of the window nor the black ones beside the picture.
        for (x, y) in [
            (300.0, 2.0),
            (400.0, 57.0),
            (400.0, 20.0 + BARS),
            (400.0, 590.0 + BARS),
        ] {
            click_at(&window, x, y);
            assert!(window.get_captured() && test.confined(), "{x} {y}");
        }
        // Nor what the desktop reports, should it let the pointer leave.
        for event in [
            HostEvent::Left { through_top: true },
            HostEvent::Left { through_top: false },
            HostEvent::Arranged,
        ] {
            test.consoles.host_event(test.serial(), event);
            assert!(window.get_captured() && test.confined());
        }
        // No click arrived in the guest, and keys still do.
        test.settle();
        while let Ok(received) = server.received.try_recv() {
            assert!(matches!(received, Received::Pointer(_, _, 0)));
        }
        assert!(test.key(0x1e, 0x61, true));
        test.key(0x1e, 0x61, false);
        server.expect_keys(&[(0x61, true), (0x61, false)]);

        // Ctrl+Alt+Del does its work without ending the capture.
        click_button(&window, "Ctrl+Alt+Del");
        while server.next() != Received::Key(0xffff, true) {}
        server.expect_keys(&[(0xffff, false), (0xffe9, false), (0xffe3, false)]);
        assert!(window.get_captured() && test.confined());

        press_default_shortcut(&test);
        assert!(!window.get_captured() && !test.confined());
        assert_eq!(test.desktop.grabs.load(Ordering::SeqCst), 0);
        press_default_shortcut(&test);
        assert!(window.get_captured() && test.confined());
        // Another program has the keyboard now, so holding the mouse is wrong.
        test.consoles
            .host_event(test.serial(), HostEvent::Focus(false));
        assert!(!window.get_captured() && !test.confined());
    }

    fn area(left: i32, top: i32, right: i32, bottom: i32) -> Option<Area> {
        Some(Area {
            left,
            top,
            right,
            bottom,
        })
    }

    /// The window has 800x670, and the picture of 200x100 is shown with 800x400.
    #[test]
    fn a_locked_capture_holds_the_mouse_in_the_picture() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        // The bars of the window end at 70, the black ones at 170.
        let picture = area(0, 170, 800, 570);
        assert_eq!(test.area(), None);
        assert!(!test.reports(HostEvent::Moved(400.0, 20.0)));
        click_at(&window, 400.0, 300.0 + BARS);
        assert_eq!(test.area(), picture);
        // Captured by the shortcut with the pointer over the buttons: it goes to
        // the picture at once, and a click there does nothing.
        assert_eq!(test.pulled().last(), Some(&(400.0, 170.0)));
        assert!(test.reports(HostEvent::Clicked));

        for (stray, inside) in [
            ((400.0, 169.9), (400.0, 170.0)),
            ((760.0, 20.0), (760.0, 170.0)),
            ((400.0, 570.0), (400.0, 569.5)),
            ((-5.0, 300.0), (0.0, 300.0)),
            ((800.0, 300.0), (799.5, 300.0)),
            ((900.0, -30.0), (799.5, 170.0)),
        ] {
            assert!(test.reports(HostEvent::Moved(stray.0, stray.1)));
            assert!(test.reports(HostEvent::Clicked));
            assert_eq!(test.pulled(), [inside]);
            assert!(!test.reports(HostEvent::Moved(inside.0, inside.1)));
            assert!(!test.reports(HostEvent::Clicked));
            assert_eq!(test.pulled(), []);
        }

        // The outermost position is still a click on the first row of the guest.
        while server.received.try_recv().is_ok() {}
        click_at(&window, 400.0, 169.5);
        while server.next() != Received::Pointer(100, 0, 1) {}
        assert_eq!(server.next(), Received::Pointer(100, 0, 0));
        assert!(window.get_pointer_hidden());

        // Free at once, then the same again.
        press_default_shortcut(&test);
        assert_eq!(test.area(), None);
        assert!(!test.reports(HostEvent::Moved(760.0, 20.0)));
        assert!(!test.reports(HostEvent::Clicked));
        assert_eq!(test.pulled(), []);
        press_default_shortcut(&test);
        assert_eq!(test.area(), picture);
        // Again until the desktop reports it there.
        let pulled = test.pulled();
        assert!(!pulled.is_empty() && pulled.iter().all(|to| *to == (760.0, 170.0)));

        // Automatic release holds nothing back.
        test.choose(&window, 1);
        assert!(window.get_captured());
        assert_eq!(test.area(), None);
        assert!(!test.reports(HostEvent::Moved(760.0, 20.0)));
        assert!(!test.reports(HostEvent::Clicked));
        test.consoles.mouse_moved(0.0, -500.0);
        assert_eq!(test.pulled(), []);
    }

    #[test]
    fn a_fast_mouse_reaches_the_edges_of_the_picture() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        test.reports(HostEvent::Moved(400.0, 300.0));
        test.consoles.mouse_moved(0.0, -500.0);
        assert_eq!(test.pulled(), [], "not captured");
        click_at(&window, 400.0, 300.0);
        for (movement, edge) in [
            ((0.0, -500.0), (400.0, 170.0)),
            ((10.0, 500.0), (410.0, 569.5)),
            ((-900.0, 0.0), (0.0, 300.0)),
            ((900.0, 0.0), (799.5, 300.0)),
        ] {
            test.consoles.mouse_moved(movement.0, movement.1);
            assert_eq!(test.pulled(), [edge]);
        }
        // Within the picture, and at an edge already.
        test.consoles.mouse_moved(-20.0, 20.0);
        test.reports(HostEvent::Moved(400.0, 170.0));
        test.consoles.mouse_moved(5.0, -40.0);
        test.reports(HostEvent::Moved(799.0, 300.0));
        test.consoles.mouse_moved(40.0, 0.0);
        assert_eq!(test.pulled(), []);
    }

    #[test]
    fn the_mouse_stays_in_the_picture_when_that_moves() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        full_screen(&test, &window);
        click_at(&window, 400.0, 300.0);
        assert_eq!(test.area(), area(0, 100, 800, 500));
        // Back in a window, which has the bars again.
        window.window().set_fullscreen(false);
        window
            .window()
            .set_size(LogicalSize::new(800.0, 400.0 + BARS));
        slint::platform::update_timers_and_animations();
        assert_eq!(test.area(), area(0, 70, 800, 470));
        // Black bars at the sides.
        window
            .window()
            .set_size(LogicalSize::new(801.0, 300.0 + BARS));
        slint::platform::update_timers_and_animations();
        let held = test.area().unwrap();
        assert_eq!((held.top, held.bottom), (70, 370));
        assert!(held.left >= 100 && held.right <= 701, "{held:?}");
        press_default_shortcut(&test);
        assert_eq!(test.area(), None);
    }

    #[test]
    fn the_mouse_is_free_when_the_connection_or_the_window_is_gone() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        click_at(&window, 400.0, 300.0 + BARS);
        assert!(test.confined());
        click_button(&window, "Disconnect");
        test.until("end", || !window.get_connected());
        assert!(!window.get_captured() && !test.confined());

        test.desktop.has_no_focus.store(true, Ordering::SeqCst);
        click_button(&window, "Reconnect");
        test.connected();
        click_at(&window, 400.0, 300.0 + BARS);
        assert!(test.confined());
        test.consoles.close(test.serial());
        assert!(!test.confined());
    }

    #[test]
    fn a_minimized_idle_console_stays_connected_and_sends_nothing() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        while server.received.try_recv().is_ok() {}
        window.window().set_minimized(true);
        for _ in 0..60 {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(60));
            slint::platform::update_timers_and_animations();
        }
        std::thread::sleep(Duration::from_millis(600));
        window.window().set_minimized(false);
        assert!(window.get_connected());
        assert_eq!(server.connections.load(Ordering::SeqCst), 1);
        let sent = server.received.try_recv();
        assert!(sent.is_err(), "{sent:?}");
        drop(test);
    }

    #[test]
    fn a_desktop_that_cannot_confine_the_mouse_is_named() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        test.desktop
            .refuses_confinement
            .store(true, Ordering::SeqCst);
        click_at(&window, 400.0, 300.0 + BARS);
        assert!(window.get_captured());
        let text = window.get_capture_text();
        assert!(text.contains("lets the mouse leave the screen"), "{text}");
        assert!(text.contains("Right Alt+Enter releases"), "{text}");
    }

    #[test]
    fn the_mode_changes_at_once_and_without_a_new_connection() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        click_at(&window, 400.0, 300.0 + BARS);
        assert!(test.confined());
        test.choose(&window, 1);
        assert!(window.get_captured() && !test.confined());
        test.choose(&window, 0);
        assert!(window.get_captured() && test.confined());
        test.choose(&window, 1);
        click_at(&window, 300.0, 57.0);
        assert!(!window.get_captured());
        test.choose(&window, 0);
        assert!(!test.confined(), "only a capture holds the mouse");
        assert_eq!(server.connections(), 1);

        // The list itself, which has a name for everybody.
        let list = ElementQuery::from_root(&window)
            .match_accessible_role(AccessibleRole::Combobox)
            .find_first()
            .unwrap();
        assert_eq!(
            list.accessible_label().as_deref(),
            Some("Mouse and keyboard capture")
        );
        assert_eq!(list.accessible_value().as_deref(), Some("Locked capture"));
        let (at, size) = (list.absolute_position(), list.size());
        assert!(at.y >= 44.0 && at.y + size.height <= BARS);
    }

    #[test]
    fn each_machine_keeps_its_mode() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        test.choose(&window, 1);
        test.consoles.close(test.serial());
        test.consoles.open(guest());
        assert_eq!(test.window().get_capture_mode(), 1);
        let mode = |consoles: &Consoles| consoles.entries()[0].mode;
        assert_eq!(mode(&test.consoles), ConsoleCapture::Automatic);
        test.consoles.close(test.serial());

        let other = Machine {
            id: "2".into(),
            ..guest()
        };
        test.consoles.open(other);
        assert_eq!(test.window().get_capture_mode(), 0);
        assert_eq!(mode(&test.consoles), ConsoleCapture::Locked);
    }

    #[test]
    fn a_locked_capture_survives_a_change_of_the_pointing_device() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        let locked = || test.desktop.locked.load(Ordering::SeqCst);
        click_at(&window, 400.0, 300.0 + BARS);
        server.set_absolute(false);
        test.until("relative mode", || !test.consoles.entries()[0].absolute);
        assert!(test.confined() && !locked());
        click_at(&window, 400.0, 300.0 + BARS);
        assert!(!test.confined() && locked());
        // The bars do not end it either.
        test.consoles
            .host_event(test.serial(), HostEvent::Left { through_top: true });
        assert!(window.get_captured() && locked());
        server.set_absolute(true);
        test.until("absolute mode", || test.consoles.entries()[0].absolute);
        assert!(window.get_captured() && test.confined() && !locked());
        press_default_shortcut(&test);
        assert!(!test.confined() && !locked());
    }

    /// The time in which the bars of a full screen go away.
    fn wait_for_the_bars() {
        for _ in 0..10 {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
        }
    }

    /// A full screen of 800x600 that shows only the machine.
    fn full_screen(test: &Test, window: &ConsoleWindow) {
        click_button(window, "Fullscreen");
        assert!(window.window().is_fullscreen());
        window.window().set_size(LogicalSize::new(800.0, 600.0));
        move_to(window, 400.0, 300.0);
        wait_for_the_bars();
        assert!(!window.get_bars_visible());
        test.settle();
    }

    #[test]
    fn a_full_screen_shows_only_the_machine() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        assert!(window.get_bars_visible());
        assert_eq!(window.get_screen_height(), 600);
        full_screen(&test, &window);
        // All of it, and the position in the guest is still right.
        assert_eq!(
            (window.get_screen_width(), window.get_screen_height()),
            (800, 600)
        );
        while server.received.try_recv().is_ok() {}
        click_at(&window, 400.0, 300.0);
        while server.next() != Received::Pointer(100, 50, 1) {}
        assert_eq!(server.next(), Received::Pointer(100, 50, 0));
        assert!(window.get_captured() && test.confined());

        // While captured, the top edge belongs to the guest.
        move_to(&window, 400.0, 0.0);
        move_to(&window, 401.0, 0.0);
        wait_for_the_bars();
        assert!(!window.get_bars_visible());
        // Released where the mouse already is.
        press_default_shortcut(&test);
        slint::platform::update_timers_and_animations();
        assert!(window.get_bars_visible());
    }

    #[test]
    fn the_bars_of_a_full_screen_come_at_the_top_edge_and_go_again() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        full_screen(&test, &window);
        let height = window.get_screen_height();
        move_to(&window, 400.0, 40.0);
        assert!(!window.get_bars_visible(), "only the edge");
        move_to(&window, 400.0, 0.0);
        assert!(window.get_bars_visible());
        // They stay while they are used, and do not resize the guest.
        move_to(&window, 400.0, 57.0);
        wait_for_the_bars();
        wait_for_the_bars();
        assert!(window.get_bars_visible());
        assert_eq!(window.get_screen_height(), height);

        // A short way out and back is no reason to go.
        move_to(&window, 400.0, 100.0);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(400));
        assert!(window.get_bars_visible());
        move_to(&window, 400.0, 57.0);
        wait_for_the_bars();
        assert!(window.get_bars_visible());
        move_to(&window, 400.0, 100.0);
        wait_for_the_bars();
        assert!(!window.get_bars_visible());

        // The shortcut captures, and nothing covers the screen any more.
        move_to(&window, 400.0, 0.0);
        assert!(window.get_bars_visible());
        press_default_shortcut(&test);
        slint::platform::update_timers_and_animations();
        assert!(!window.get_bars_visible());
    }

    #[test]
    fn the_bars_lead_out_of_a_full_screen() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        full_screen(&test, &window);
        move_to(&window, 400.0, 0.0);
        click_button(&window, "Exit Fullscreen");
        assert!(!window.window().is_fullscreen());
        window
            .window()
            .set_size(LogicalSize::new(800.0, 600.0 + BARS));
        move_to(&window, 400.0, 400.0);
        wait_for_the_bars();
        assert!(window.get_bars_visible());
        assert_eq!(window.get_screen_height(), 600);

        // As the desktop does it with its own shortcut.
        window.window().set_fullscreen(true);
        window.window().set_size(LogicalSize::new(800.0, 600.0));
        slint::platform::update_timers_and_animations();
        assert!(window.get_bars_visible(), "for a moment");
        wait_for_the_bars();
        assert!(!window.get_bars_visible());

        // Without a connection there is nothing else to see, and a way out.
        move_to(&window, 400.0, 0.0);
        click_button(&window, "Disconnect");
        test.until("end", || !window.get_connected());
        move_to(&window, 400.0, 500.0);
        wait_for_the_bars();
        assert!(window.get_bars_visible());
        click_button(&window, "Exit Fullscreen");
        assert!(!window.window().is_fullscreen());
    }

    #[test]
    fn a_drag_that_ends_outside_the_screen_is_completed() {
        let server = Server::start();
        let (test, window) = with_default_shortcut(&server);
        let dispatch = |event| window.window().dispatch_event(event);
        let button = PointerEventButton::Left;
        let position = LogicalPosition::new(400.0, 300.0 + BARS);
        dispatch(WindowEvent::PointerMoved { position });
        dispatch(WindowEvent::PointerPressed { position, button });
        let position = LogicalPosition::new(400.0, 10.0);
        dispatch(WindowEvent::PointerMoved { position });
        dispatch(WindowEvent::PointerReleased { position, button });
        while server.next() != Received::Pointer(100, 0, 1) {}
        assert_eq!(server.next(), Received::Pointer(100, 0, 0));
        assert!(window.get_captured());
        drop(test);
    }

    #[test]
    fn a_window_without_the_focus_captures_when_it_gets_it() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.desktop.has_no_focus.store(true, Ordering::SeqCst);
        test.consoles.open(guest());
        let window = test.connected();
        assert!(!window.get_captured());
        test.consoles.focus_changed(test.serial(), true);
        assert!(window.get_captured());
        test.desktop.has_no_focus.store(false, Ordering::SeqCst);

        // A lost connection gives the keyboard back until it is restored.
        server.drop_connection();
        test.until("loss", || !window.get_connected());
        assert!(!window.get_captured());
        assert_eq!(test.desktop.grabs.load(Ordering::SeqCst), 0);
        test.until("second connection", || window.get_connected());
        assert!(window.get_captured());
    }

    #[test]
    fn a_guest_without_absolute_pointer_gets_movement_from_a_locked_one() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.consoles.open(guest());
        let window = test.connected();
        window
            .window()
            .set_size(LogicalSize::new(800.0, 600.0 + BARS));
        server.set_absolute(false);
        test.until("relative mode", || !test.consoles.entries()[0].absolute);
        while server.received.try_recv().is_ok() {}

        // Two pointers with different positions would only drift apart.
        let position = LogicalPosition::new(300.0, 250.0);
        let button = PointerEventButton::Left;
        let dispatch = |event| window.window().dispatch_event(event);
        dispatch(WindowEvent::PointerMoved { position });
        test.consoles.mouse_moved(5.0, 5.0);
        server.assert_quiet();
        assert!(!test.desktop.locked.load(Ordering::SeqCst));

        // The click that locks the pointer is not a click in the guest.
        dispatch(WindowEvent::PointerPressed { position, button });
        dispatch(WindowEvent::PointerReleased { position, button });
        assert!(test.desktop.locked.load(Ordering::SeqCst) && window.get_pointer_locked());
        assert!(window.get_capture_text().contains("mouse captured"));
        let origin = 0x7fff;
        assert_eq!(server.next(), Received::Pointer(origin, origin, 0));

        // Fractions add up, without any acceleration.
        for _ in 0..4 {
            test.consoles.mouse_moved(0.75, -0.5);
        }
        let (mut x, mut y) = (0, 0);
        while (x, y) != (3, -2) {
            let Received::Pointer(dx, dy, 0) = server.next() else {
                panic!("not a movement");
            };
            x += i32::from(dx) - i32::from(origin);
            y += i32::from(dy) - i32::from(origin);
        }
        dispatch(WindowEvent::PointerPressed { position, button });
        assert_eq!(server.next(), Received::Pointer(origin, origin, 1));
        test.consoles.mouse_moved(1.0, 0.0);
        assert_eq!(server.next(), Received::Pointer(origin + 1, origin, 1));

        // Released with the keyboard, including the button.
        test.tap_host_key();
        assert_eq!(server.next(), Received::Pointer(origin, origin, 0));
        assert!(!test.desktop.locked.load(Ordering::SeqCst));
        test.consoles.mouse_moved(9.0, 9.0);
        server.assert_quiet();
        dispatch(WindowEvent::PointerReleased { position, button });

        // The guest has loaded the driver of its tablet.
        dispatch(WindowEvent::PointerPressed { position, button });
        assert!(test.desktop.locked.load(Ordering::SeqCst));
        server.set_absolute(true);
        test.until("absolute mode", || !window.get_pointer_locked());
        assert!(!test.desktop.locked.load(Ordering::SeqCst));
    }

    #[test]
    fn the_pointer_stays_aligned_when_sizes_change() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.consoles.open(guest());
        let window = test.connected();
        let mut guest_size = (200, 100);
        for (scale_factor, width, height, new_guest) in [
            (1.0, 800.0, 600.0, None),
            // Bars at the sides.
            (1.0, 900.0, 300.0, None),
            (1.5, 1138.0, 641.0, None),
            (1.5, 1138.0, 641.0, Some((150, 200))),
            (2.0, 500.0, 700.0, Some((240, 135))),
        ] {
            let slint = window.window();
            slint.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
            slint.set_size(LogicalSize::new(width, height + BARS));
            if let Some((guest_width, guest_height)) = new_guest {
                server.resize(guest_width, guest_height);
                guest_size = (u32::from(guest_width), u32::from(guest_height));
                test.until("new size", || {
                    let size = window.get_frame().size();
                    (size.width, size.height) == guest_size
                });
            }
            let picture = ElementQuery::from_root(&window)
                .match_accessible_role(AccessibleRole::Image)
                .find_first()
                .unwrap();
            let (at, size) = (picture.absolute_position(), picture.size());
            // Square pixels, in the middle of the window.
            let pixel = size.width / guest_size.0 as f32;
            assert!((size.height / guest_size.1 as f32 - pixel).abs() < 0.01);
            assert!((at.x * 2.0 + size.width - width).abs() < 1.0);
            assert!(((at.y - BARS) * 2.0 + size.height - height).abs() < 1.0);
            // What is drawn under the pointer is what the guest gets.
            for (x, y) in [
                (0, 0),
                (guest_size.0 / 3, guest_size.1 / 4),
                (guest_size.0 - 1, guest_size.1 - 1),
            ] {
                let position = LogicalPosition::new(
                    at.x + (x as f32 + 0.5) * pixel,
                    at.y + (y as f32 + 0.5) * pixel,
                );
                slint.dispatch_event(WindowEvent::PointerMoved { position });
                assert_eq!(server.next(), Received::Pointer(x as u16, y as u16, 0));
            }
        }
        test.settle();
        server.assert_quiet();
    }

    #[test]
    fn the_guest_is_asked_for_the_size_of_the_window() {
        let server = Server::start();
        let test = Test::serving(&server);
        test.consoles.open(guest());
        let window = test.connected();
        let resize = |scale_factor, width, height: f32| {
            let slint = window.window();
            slint.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
            slint.set_size(LogicalSize::new(width, height + BARS));
            slint::platform::update_timers_and_animations();
        };
        // This server has not offered it. A guest without support is left alone.
        resize(1.0, 900.0, 700.0);
        std::thread::sleep(Duration::from_millis(300));
        server.assert_quiet();
        server.accept_sizes();
        assert_eq!(server.next(), Received::Size(900, 700));

        // Only the last of many sizes, in pixels of the screen.
        for width in 0..20 {
            resize(1.5, 1000.0 + width as f32, 600.0);
        }
        resize(1.5, 1280.0, 720.0);
        assert_eq!(server.next(), Received::Size(1920, 1080));
        server.assert_quiet();

        // Again after the guest or its console was restarted.
        server.drop_connection();
        test.until("new connection", || server.connections() == 2);
        test.connected();
        server.accept_sizes();
        assert_eq!(server.next(), Received::Size(1920, 1080));
        std::thread::sleep(Duration::from_millis(300));
        server.assert_quiet();
    }

    #[test]
    fn a_guest_that_follows_the_window_is_not_scaled() {
        // On a display with 150 %, pixel by pixel and on whole pixels.
        for (guest_width, guest_height, x, y) in [
            (1561, 1125, 0.0, 0.0),
            (1560, 1120, 0.0, 2.0),
            (1545, 1124, 8.0, 0.0),
        ] {
            let view = view(1041.0, 750.0, 1.5, guest_width, guest_height);
            assert!((view.width * 1.5 - guest_width as f32).abs() < 0.01);
            assert!((view.height * 1.5 - guest_height as f32).abs() < 0.01);
            assert!((view.offset_x * 1.5 - x).abs() < 0.01, "{view:?}");
            assert!((view.offset_y * 1.5 - y).abs() < 0.01, "{view:?}");
        }
        // Any other size still fills the window.
        for (guest_width, guest_height) in [(1280, 800), (1562, 1125), (3840, 2160)] {
            let view = view(1041.0, 750.0, 1.5, guest_width, guest_height);
            assert!((view.width - 1041.0).abs() < 0.1 || (view.height - 750.0).abs() < 0.1);
        }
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
