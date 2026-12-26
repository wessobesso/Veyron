//! What a console window needs from the desktop beyond ordinary input:
//! physical keys, raw mouse movement, a pointer that is locked or kept in the
//! picture of the machine, and the keyboard shortcuts that the desktop normally keeps for itself.

use std::cell::RefCell;

use slint::winit_030::winit::dpi::LogicalPosition;
use slint::winit_030::winit::event::{DeviceEvent, DeviceId, ElementState, WindowEvent};
use slint::winit_030::winit::event_loop::ActiveEventLoop;
use slint::winit_030::winit::keyboard::{Key, PhysicalKey};
use slint::winit_030::winit::platform::scancode::PhysicalKeyExtScancode;
use slint::winit_030::winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use slint::winit_030::winit::window::CursorGrabMode;
use slint::winit_030::{CustomApplicationHandler, EventResult, WinitWindowAccessor};
use slint::ComponentHandle;
use veyron_core::vm::{keysym_for, scancode_from_evdev, symbol_key_name};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::protocol::{
    wl_callback, wl_compositor, wl_pointer, wl_region, wl_registry, wl_seat, wl_surface,
};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1 as Manager,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1 as Inhibitor},
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1::ZwpConfinedPointerV1 as ConfinedPointer,
    zwp_locked_pointer_v1::ZwpLockedPointerV1 as LockedPointer,
    zwp_pointer_constraints_v1::{Lifetime, ZwpPointerConstraintsV1 as Constraints},
};

use crate::ConsoleWindow;

/// A part of a window, in the units of the window system. The right and the
/// bottom edge do not belong to it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Area {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Area {
    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        x >= f64::from(self.left)
            && x < f64::from(self.right)
            && y >= f64::from(self.top)
            && y < f64::from(self.bottom)
    }

    /// The nearest position inside. Half a unit before the far edges is still
    /// the last pixel of the picture.
    pub fn nearest(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let within =
            |value: f64, from: i32, to: i32| value.min(f64::from(to) - 0.5).max(f64::from(from));
        (
            within(x, self.left, self.right),
            within(y, self.top, self.bottom),
        )
    }
}

/// A key of the keyboard of this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostKey {
    pub scancode: u32,
    pub keysym: u32,
}

impl HostKey {
    /// `text` is what the key types here. `None` for keys that no PC has.
    fn new(key: PhysicalKey, text: &str) -> Option<Self> {
        let scancode = scancode_from_evdev(key.to_scancode()?)?;
        Some(Self {
            scancode,
            keysym: keysym_for(scancode, text),
        })
    }
}

pub enum HostEvent {
    Key {
        key: HostKey,
        pressed: bool,
        repeated: bool,
    },
    /// A key such as "Brightness down" was pressed, perhaps instead of one of F1
    /// to F12. Follows its `Key`, if it has one.
    Symbol(&'static str),
    Focus(bool),
    /// The pointer is there, in the units of `Area`.
    Moved(f64, f64),
    /// A button was pressed or the wheel was turned.
    Clicked,
    /// The pointer left the window, perhaps to its title bar.
    Left {
        through_top: bool,
    },
    /// The window was moved or resized while the pointer was outside.
    Arranged,
}

/// Whether a pointer that moved from `before` to `last`, both inside, and then
/// left a window of this size did so through the top edge. A fast pointer is
/// last seen far from the edge, so its direction counts.
fn left_through_top(before: (f64, f64), last: (f64, f64), size: (f64, f64)) -> bool {
    let (dx, dy) = (last.0 - before.0, last.1 - before.1);
    // Steps of this size until an edge is reached.
    let steps = |position: f64, delta: f64, size: f64| {
        if delta < 0.0 {
            position / -delta
        } else if delta > 0.0 {
            (size - position) / delta
        } else {
            f64::INFINITY
        }
    };
    if (dx, dy) == (0.0, 0.0) {
        let (x, y) = last;
        return y <= x.min(size.0 - x).min(size.1 - y);
    }
    dy < 0.0 && steps(last.1, dy, size.1) <= steps(last.0, dx, size.0)
}

/// Holds the shortcuts of the desktop until it is dropped.
pub trait ShortcutGrab: Send {
    /// Whether the desktop passes its shortcuts on. `None` before it answered.
    fn active(&mut self) -> Option<bool>;
}

/// Keeps the pointer in a part of the window until it is dropped.
pub trait Confinement: Send {
    fn change(&mut self, area: Area);
    /// Put the pointer there. Confinement only begins once it is inside.
    fn pull(&mut self, position: (f64, f64));
    /// Called again and again while it exists.
    fn tend(&mut self) {}
}

/// Replaced in tests, which have no desktop.
pub trait Host: Send + Sync {
    fn grab_shortcuts(&self, window: &ConsoleWindow) -> Option<Box<dyn ShortcutGrab>>;
    /// Hide the pointer and keep it in place. Returns whether that worked. The
    /// pointer must not be confined, because a window can only have one of both.
    fn lock_pointer(&self, window: &ConsoleWindow) -> bool;
    /// Keep the pointer inside this part of the window, if that is possible.
    fn confine_pointer(&self, window: &ConsoleWindow, area: Area) -> Option<Box<dyn Confinement>>;
    /// Units of the window system in one unit of the toolkit.
    fn units(&self, _window: &ConsoleWindow) -> f64 {
        1.0
    }
    /// End the lock.
    fn free_pointer(&self, window: &ConsoleWindow);
    /// The toolkit only does this when the pointer moves the next time.
    fn show_pointer(&self, window: &ConsoleWindow, visible: bool);
    fn has_focus(&self, window: &ConsoleWindow) -> bool;
}

type Receiver = Box<dyn Fn(f64, f64)>;

thread_local! {
    static MOTION: RefCell<Option<Receiver>> = const { RefCell::new(None) };
}

struct RawMotion;

impl CustomApplicationHandler for RawMotion {
    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device: DeviceId,
        event: DeviceEvent,
    ) -> EventResult {
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            MOTION.with_borrow(|receive| {
                if let Some(receive) = receive {
                    receive(dx, dy);
                }
            });
        }
        EventResult::Propagate
    }
}

/// Select the window toolkit. Must come before the first window.
pub fn select_backend() -> Result<(), slint::PlatformError> {
    slint::BackendSelector::new()
        .with_winit_custom_application_handler(RawMotion)
        .select()
}

/// Receive the movement of the mouse without the acceleration of the desktop.
pub fn on_motion(receive: impl Fn(f64, f64) + 'static) {
    MOTION.set(Some(Box::new(receive)));
}

/// Receive keys before the window toolkit does. `receive` returns whether the
/// key belongs to the virtual machine.
pub fn on_input(window: &ConsoleWindow, receive: impl Fn(HostEvent) -> bool + 'static) {
    // The last two positions of the pointer, and whether it is outside.
    let mut before = (0.0, 0.0);
    let mut last = (0.0, 0.0);
    let mut outside = false;
    window
        .window()
        .on_winit_window_event(move |window, event| match event {
            WindowEvent::CursorEntered { .. } => {
                outside = false;
                EventResult::Propagate
            }
            WindowEvent::CursorMoved { position, .. } => {
                before = if outside {
                    (position.x, position.y)
                } else {
                    last
                };
                last = (position.x, position.y);
                outside = false;
                let scale = window.with_winit_window(|window| window.scale_factor());
                let at = position.to_logical::<f64>(scale.unwrap_or(1.0));
                if receive(HostEvent::Moved(at.x, at.y)) {
                    EventResult::PreventDefault
                } else {
                    EventResult::Propagate
                }
            }
            WindowEvent::MouseWheel { .. }
            | WindowEvent::MouseInput {
                state: ElementState::Pressed,
                ..
            } => {
                if receive(HostEvent::Clicked) {
                    EventResult::PreventDefault
                } else {
                    EventResult::Propagate
                }
            }
            WindowEvent::CursorLeft { .. } => {
                outside = true;
                let size = window.size();
                let size = (f64::from(size.width), f64::from(size.height));
                receive(HostEvent::Left {
                    through_top: left_through_top(before, last, size),
                });
                EventResult::Propagate
            }
            WindowEvent::Resized(_) | WindowEvent::Moved(_) => {
                if outside {
                    receive(HostEvent::Arranged);
                }
                EventResult::Propagate
            }
            WindowEvent::Focused(focused) => {
                receive(HostEvent::Focus(*focused));
                EventResult::Propagate
            }
            // Synthetic events repeat keys that were held before the window
            // got the keyboard.
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } => {
                let text = match &event.logical_key {
                    Key::Character(text) => text.as_str(),
                    _ => "",
                };
                let pressed = event.state == ElementState::Pressed;
                let taken = HostKey::new(event.physical_key, text).is_some_and(|key| {
                    receive(HostEvent::Key {
                        key,
                        pressed,
                        repeated: event.repeat,
                    })
                });
                let symbol = event.physical_key.to_scancode().and_then(symbol_key_name);
                if let Some(name) = symbol.filter(|_| pressed && !event.repeat) {
                    receive(HostEvent::Symbol(name));
                }
                // The toolkit must see the release of a key that it saw pressed.
                if taken && pressed {
                    EventResult::PreventDefault
                } else {
                    EventResult::Propagate
                }
            }
            _ => EventResult::Propagate,
        });
}

pub struct Desktop;

impl Host for Desktop {
    fn grab_shortcuts(&self, window: &ConsoleWindow) -> Option<Box<dyn ShortcutGrab>> {
        window
            .window()
            .with_winit_window(WaylandGrab::new)
            .flatten()
            .map(|grab| Box::new(grab) as Box<dyn ShortcutGrab>)
    }

    fn lock_pointer(&self, window: &ConsoleWindow) -> bool {
        window
            .window()
            .with_winit_window(|window| {
                // X11 can only keep the pointer inside the window.
                let locked = window
                    .set_cursor_grab(CursorGrabMode::Locked)
                    .or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined))
                    .is_ok();
                window.set_cursor_visible(!locked);
                locked
            })
            .unwrap_or(false)
    }

    /// The toolkit can only keep the pointer in the whole window, which includes
    /// the bars above the picture.
    fn confine_pointer(&self, window: &ConsoleWindow, area: Area) -> Option<Box<dyn Confinement>> {
        let weak = window.as_weak();
        window
            .window()
            .with_winit_window(|window| -> Option<Box<dyn Confinement>> {
                if let RawDisplayHandle::Wayland(_) = window.display_handle().ok()?.as_raw() {
                    return Some(Box::new(WaylandConfinement::new(window, area)?));
                }
                window.set_cursor_grab(CursorGrabMode::Confined).ok()?;
                Some(Box::new(WindowConfinement(weak)))
            })
            .flatten()
    }

    fn units(&self, window: &ConsoleWindow) -> f64 {
        let toolkit = f64::from(window.window().scale_factor());
        window
            .window()
            .with_winit_window(|window| toolkit / window.scale_factor())
            .unwrap_or(1.0)
    }

    fn free_pointer(&self, window: &ConsoleWindow) {
        window
            .window()
            .with_winit_window(|window| window.set_cursor_grab(CursorGrabMode::None));
    }

    fn show_pointer(&self, window: &ConsoleWindow, visible: bool) {
        window
            .window()
            .with_winit_window(|window| window.set_cursor_visible(visible));
    }

    fn has_focus(&self, window: &ConsoleWindow) -> bool {
        window
            .window()
            .with_winit_window(|window| window.has_focus())
            .unwrap_or(false)
    }
}

/// The Wayland protocol for this purpose (keyboard-shortcuts-inhibit). It is a
/// request: the compositor decides, says so, and applies it only while the
/// window has the keyboard.
struct WaylandGrab {
    connection: Connection,
    queue: EventQueue<Grab>,
    grab: Grab,
}

struct Grab {
    surface: wl_surface::WlSurface,
    manager: Option<Manager>,
    seat: Option<wl_seat::WlSeat>,
    inhibitor: Option<Inhibitor>,
    active: Option<bool>,
}

/// The connection of the toolkit and its surface for the window.
fn wayland_surface(
    window: &slint::winit_030::winit::window::Window,
) -> Option<(Connection, wl_surface::WlSurface)> {
    let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else {
        return None;
    };
    let RawWindowHandle::Wayland(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    // SAFETY: the window toolkit owns the display and the surface. Both outlive
    // what is made of them here, which ends when the window loses the keyboard
    // or is closed. The events go to queues of their own.
    let (connection, surface) = unsafe {
        let backend = Backend::from_foreign_display(display.display.as_ptr().cast());
        let id = ObjectId::from_ptr(
            wl_surface::WlSurface::interface(),
            handle.surface.as_ptr().cast(),
        );
        (Connection::from_backend(backend), id.ok()?)
    };
    let surface = wl_surface::WlSurface::from_id(&connection, surface).ok()?;
    Some((connection, surface))
}

impl WaylandGrab {
    fn new(window: &slint::winit_030::winit::window::Window) -> Option<Self> {
        let (connection, surface) = wayland_surface(window)?;
        let queue = connection.new_event_queue();
        let display = connection.display();
        display.get_registry(&queue.handle(), ());
        // Answered after all globals were announced.
        display.sync(&queue.handle(), ());
        connection.flush().ok()?;
        Some(Self {
            connection,
            queue,
            grab: Grab {
                surface,
                manager: None,
                seat: None,
                inhibitor: None,
                active: None,
            },
        })
    }
}

impl ShortcutGrab for WaylandGrab {
    fn active(&mut self) -> Option<bool> {
        // The toolkit reads the events. Waiting for them here would block it.
        if self.queue.dispatch_pending(&mut self.grab).is_err() || self.connection.flush().is_err()
        {
            return Some(false);
        }
        self.grab.active
    }
}

impl Drop for WaylandGrab {
    fn drop(&mut self) {
        if let Some(inhibitor) = self.grab.inhibitor.take() {
            inhibitor.destroy();
        }
        if let Some(manager) = self.grab.manager.take() {
            manager.destroy();
        }
        if let Some(seat) = self.grab.seat.take().filter(|seat| seat.version() >= 5) {
            seat.release();
        }
        let _ = self.connection.flush();
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Grab {
    fn event(
        grab: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _connection: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        if interface == Manager::interface().name {
            grab.manager = Some(registry.bind(name, 1, queue, ()));
        } else if interface == wl_seat::WlSeat::interface().name && grab.seat.is_none() {
            grab.seat = Some(registry.bind(name, version.min(5), queue, ()));
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Grab {
    fn event(
        grab: &mut Self,
        _callback: &wl_callback::WlCallback,
        _event: wl_callback::Event,
        _data: &(),
        _connection: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match (&grab.manager, &grab.seat) {
            (Some(manager), Some(seat)) => {
                let inhibitor = manager.inhibit_shortcuts(&grab.surface, seat, queue, ());
                grab.inhibitor = Some(inhibitor);
            }
            _ => grab.active = Some(false),
        }
    }
}

impl Dispatch<Inhibitor, ()> for Grab {
    fn event(
        grab: &mut Self,
        _inhibitor: &Inhibitor,
        event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _data: &(),
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
    ) {
        match event {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => grab.active = Some(true),
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => grab.active = Some(false),
            _ => {}
        }
    }
}

delegate_noop!(Grab: Manager);
delegate_noop!(Grab: ignore wl_seat::WlSeat);

#[cfg(test)]
mod tests {
    use slint::winit_030::winit::keyboard::{KeyCode, NativeKeyCode};

    use super::*;

    #[test]
    fn the_window_toolkit_reports_every_function_key() {
        use KeyCode::*;
        let keys = [F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12];
        let scancodes = (0x3b..=0x44).chain(0x57..=0x58);
        for (index, (key, scancode)) in keys.into_iter().zip(scancodes).enumerate() {
            let keysym = 0xffbe + index as u32;
            assert_eq!(
                HostKey::new(PhysicalKey::Code(key), ""),
                Some(HostKey { scancode, keysym })
            );
        }
        // Brightness down has no name in the toolkit, and no scancode.
        let key = PhysicalKey::Unidentified(NativeKeyCode::Xkb(224));
        assert_eq!(HostKey::new(key, ""), None);
        assert_eq!(
            key.to_scancode().and_then(symbol_key_name),
            Some("Brightness down")
        );
    }

    #[test]
    fn the_way_to_the_title_bar_is_recognised() {
        let size = (1000.0, 800.0);
        // Slowly, and so fast that it was last seen in the picture.
        assert!(left_through_top((500.0, 5.0), (500.0, 1.0), size));
        assert!(left_through_top((500.0, 500.0), (510.0, 250.0), size));
        // To the other sides, also from a place near the top.
        assert!(!left_through_top((20.0, 12.0), (2.0, 10.0), size));
        assert!(!left_through_top((980.0, 10.0), (999.0, 9.0), size));
        assert!(!left_through_top((500.0, 780.0), (500.0, 799.0), size));
        // Without a direction the nearest edge counts.
        assert!(left_through_top((500.0, 3.0), (500.0, 3.0), size));
        assert!(!left_through_top((3.0, 300.0), (3.0, 300.0), size));
    }
}

/// Without Wayland the pointer can only be kept in the window. It is put back
/// when it reaches something else in there.
struct WindowConfinement(slint::Weak<ConsoleWindow>);

impl Confinement for WindowConfinement {
    fn change(&mut self, _area: Area) {}

    fn pull(&mut self, (x, y): (f64, f64)) {
        if let Some(window) = self.0.upgrade() {
            window.window().with_winit_window(|window| {
                let _ = window.set_cursor_position(LogicalPosition::new(x, y));
            });
        }
    }
}

impl Drop for WindowConfinement {
    fn drop(&mut self) {
        if let Some(window) = self.0.upgrade() {
            Desktop.free_pointer(&window);
        }
    }
}

/// The Wayland protocol for this purpose (pointer-constraints). The compositor
/// applies it while the window is active, once the pointer is in the area.
struct WaylandConfinement {
    connection: Connection,
    queue: EventQueue<Confine>,
    globals: Confine,
    surface: wl_surface::WlSurface,
    area: Area,
    confined: Option<ConfinedPointer>,
}

#[derive(Default)]
struct Confine {
    constraints: Option<Constraints>,
    compositor: Option<wl_compositor::WlCompositor>,
    seat: Option<wl_seat::WlSeat>,
    has_pointer: bool,
    pointer: Option<wl_pointer::WlPointer>,
}

impl WaylandConfinement {
    /// Waits twice for a short answer of the compositor.
    fn new(window: &slint::winit_030::winit::window::Window, area: Area) -> Option<Self> {
        let (connection, surface) = wayland_surface(window)?;
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut this = Self {
            connection,
            queue,
            globals: Confine::default(),
            surface,
            area,
            confined: None,
        };
        // The globals, then what the seat can do.
        this.queue.roundtrip(&mut this.globals).ok()?;
        this.queue.roundtrip(&mut this.globals).ok()?;
        this.globals.constraints.as_ref()?;
        this.globals.compositor.as_ref()?;
        // Asking a seat without a mouse for one would end the connection.
        let seat = this.globals.seat.as_ref();
        let seat = seat.filter(|_| this.globals.has_pointer)?;
        this.globals.pointer = Some(seat.get_pointer(&this.queue.handle(), ()));
        this.confine();
        let _ = this.connection.flush();
        Some(this)
    }

    /// A new object applies at once. A changed region would wait for the next
    /// picture of the window.
    fn confine(&mut self) {
        self.free();
        let Confine {
            constraints: Some(constraints),
            compositor: Some(compositor),
            pointer: Some(pointer),
            ..
        } = &self.globals
        else {
            return;
        };
        let queue = self.queue.handle();
        let Area { left, top, .. } = self.area;
        let region = compositor.create_region(&queue, ());
        region.add(left, top, self.area.right - left, self.area.bottom - top);
        self.confined = Some(constraints.confine_pointer(
            &self.surface,
            pointer,
            Some(&region),
            Lifetime::Persistent,
            &queue,
            (),
        ));
        region.destroy();
    }

    fn free(&mut self) {
        if let Some(confined) = self.confined.take() {
            confined.destroy();
        }
    }
}

impl Confinement for WaylandConfinement {
    fn change(&mut self, area: Area) {
        self.area = area;
        self.confine();
        let _ = self.connection.flush();
    }

    /// Wayland lets a window move the pointer only this way: a locked pointer
    /// may be somewhere else when the lock ends.
    fn pull(&mut self, (x, y): (f64, f64)) {
        self.free();
        if let (Some(constraints), Some(pointer)) =
            (&self.globals.constraints, &self.globals.pointer)
        {
            let locked = constraints.lock_pointer(
                &self.surface,
                pointer,
                None,
                Lifetime::Persistent,
                &self.queue.handle(),
                (),
            );
            locked.set_cursor_position_hint(x, y);
            // The position counts from then on. Nothing else is pending here,
            // because the toolkit draws and commits in one step.
            self.surface.commit();
            locked.destroy();
        }
        self.confine();
        let _ = self.connection.flush();
    }

    /// The second object for the mouse gets all of its events as well.
    fn tend(&mut self) {
        let _ = self.queue.dispatch_pending(&mut self.globals);
    }
}

impl Drop for WaylandConfinement {
    fn drop(&mut self) {
        self.free();
        if let Some(constraints) = self.globals.constraints.take() {
            constraints.destroy();
        }
        if let Some(pointer) = self.globals.pointer.take().filter(|p| p.version() >= 3) {
            pointer.release();
        }
        if let Some(seat) = self.globals.seat.take().filter(|seat| seat.version() >= 5) {
            seat.release();
        }
        let _ = self.connection.flush();
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Confine {
    fn event(
        globals: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _connection: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        if interface == Constraints::interface().name {
            globals.constraints = Some(registry.bind(name, 1, queue, ()));
        } else if interface == wl_compositor::WlCompositor::interface().name {
            globals.compositor = Some(registry.bind(name, 1, queue, ()));
        } else if interface == wl_seat::WlSeat::interface().name && globals.seat.is_none() {
            globals.seat = Some(registry.bind(name, version.min(5), queue, ()));
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Confine {
    fn event(
        globals: &mut Self,
        _seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _data: &(),
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            globals.has_pointer = capabilities.contains(wl_seat::Capability::Pointer);
        }
    }
}

delegate_noop!(Confine: Constraints);
delegate_noop!(Confine: wl_compositor::WlCompositor);
delegate_noop!(Confine: wl_region::WlRegion);
delegate_noop!(Confine: ignore wl_pointer::WlPointer);
delegate_noop!(Confine: ignore ConfinedPointer);
delegate_noop!(Confine: ignore LockedPointer);
