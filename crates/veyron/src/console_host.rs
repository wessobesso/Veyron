//! What a console window needs from the desktop beyond ordinary input:
//! physical keys, raw mouse movement, a locked pointer, and the keyboard
//! shortcuts that the desktop normally keeps for itself.

use std::cell::RefCell;

use slint::winit_030::winit::event::{DeviceEvent, DeviceId, ElementState, WindowEvent};
use slint::winit_030::winit::event_loop::ActiveEventLoop;
use slint::winit_030::winit::keyboard::Key;
use slint::winit_030::winit::platform::scancode::PhysicalKeyExtScancode;
use slint::winit_030::winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use slint::winit_030::winit::window::CursorGrabMode;
use slint::winit_030::{CustomApplicationHandler, EventResult, WinitWindowAccessor};
use slint::ComponentHandle;
use veyron_core::vm::{keysym_for, scancode_from_evdev};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::protocol::{wl_callback, wl_registry, wl_seat, wl_surface};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1 as Manager,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1 as Inhibitor},
};

use crate::ConsoleWindow;

/// A key of the keyboard of this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostKey {
    pub scancode: u32,
    pub keysym: u32,
}

pub enum HostEvent {
    Key {
        key: HostKey,
        pressed: bool,
        repeated: bool,
    },
    Focus(bool),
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

/// Replaced in tests, which have no desktop.
pub trait Host: Send + Sync {
    fn grab_shortcuts(&self, window: &ConsoleWindow) -> Option<Box<dyn ShortcutGrab>>;
    /// Hide the pointer and keep it in place. Returns whether that worked.
    fn lock_pointer(&self, window: &ConsoleWindow) -> bool;
    fn unlock_pointer(&self, window: &ConsoleWindow);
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
                EventResult::Propagate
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
                let Some(scancode) = event
                    .physical_key
                    .to_scancode()
                    .and_then(scancode_from_evdev)
                else {
                    return EventResult::Propagate;
                };
                let text = match &event.logical_key {
                    Key::Character(text) => text.as_str(),
                    _ => "",
                };
                let pressed = event.state == ElementState::Pressed;
                let taken = receive(HostEvent::Key {
                    key: HostKey {
                        scancode,
                        keysym: keysym_for(scancode, text),
                    },
                    pressed,
                    repeated: event.repeat,
                });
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

    fn unlock_pointer(&self, window: &ConsoleWindow) {
        window.window().with_winit_window(|window| {
            let _ = window.set_cursor_grab(CursorGrabMode::None);
            window.set_cursor_visible(true);
        });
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

impl WaylandGrab {
    fn new(window: &slint::winit_030::winit::window::Window) -> Option<Self> {
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        let RawWindowHandle::Wayland(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: the window toolkit owns the display and the surface. Both
        // outlive the grab, which ends when the window loses the keyboard or
        // is closed. The events go to a queue of their own.
        let (connection, surface) = unsafe {
            let backend = Backend::from_foreign_display(display.display.as_ptr().cast());
            let id = ObjectId::from_ptr(
                wl_surface::WlSurface::interface(),
                handle.surface.as_ptr().cast(),
            );
            (Connection::from_backend(backend), id.ok()?)
        };
        let surface = wl_surface::WlSurface::from_id(&connection, surface).ok()?;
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
    use super::left_through_top;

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
