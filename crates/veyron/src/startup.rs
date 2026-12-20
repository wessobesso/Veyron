//! Startup diagnostics: say why the main window is missing.

use std::sync::mpsc;
use std::time::Duration;

use slint::ComponentHandle;

use crate::AppWindow;

const FIRST_FRAME_WARNING: Duration = Duration::from_secs(10);

/// Add the failed startup step and the display environment to an error.
pub fn describe(step: &str, error: &slint::PlatformError) -> String {
    format!(
        "veyron: startup failed while {step}: {error}\nveyron: {}",
        environment()
    )
}

/// Warn on stderr when the main window has not drawn its first frame in time.
///
/// Wayland compositors show a window only after its first frame, so a blocked
/// event loop otherwise looks like a running process without a window.
pub fn watch_first_frame(window: &AppWindow) {
    let (drawn, first_frame) = mpsc::channel();
    let notifier = window.window().set_rendering_notifier(move |state, _| {
        if matches!(state, slint::RenderingState::AfterRendering) {
            let _ = drawn.send(());
        }
    });
    // Renderers without notifications cannot be observed.
    if notifier.is_err() {
        return;
    }
    std::thread::spawn(move || {
        if let Err(mpsc::RecvTimeoutError::Timeout) = first_frame.recv_timeout(FIRST_FRAME_WARNING)
        {
            eprintln!(
                "veyron: the main window has not been drawn after {} seconds; the event loop may be blocked or the display may not be accepting frames\nveyron: {}",
                FIRST_FRAME_WARNING.as_secs(),
                environment()
            );
        }
    });
}

fn environment() -> String {
    [
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "XDG_SESSION_TYPE",
        "SLINT_BACKEND",
    ]
    .map(|name| {
        let value = std::env::var(name).unwrap_or_else(|_| "(unset)".into());
        format!("{name}={value}")
    })
    .join(" ")
}
