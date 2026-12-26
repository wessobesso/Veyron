use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Virtual video adapters Veyron can configure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoAdapterKind {
    Virtio,
    Qxl,
    Vga,
    Vmvga,
    Cirrus,
    Bochs,
    Ramfb,
    None,
}

impl VideoAdapterKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "virtio" | "virtio-gpu" | "virtio-vga" => Some(Self::Virtio),
            "qxl" => Some(Self::Qxl),
            "vga" => Some(Self::Vga),
            "vmvga" => Some(Self::Vmvga),
            "cirrus" => Some(Self::Cirrus),
            "bochs" => Some(Self::Bochs),
            "ramfb" => Some(Self::Ramfb),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    pub fn libvirt_type(self) -> &'static str {
        match self {
            Self::Virtio => "virtio",
            Self::Qxl => "qxl",
            Self::Vga => "vga",
            Self::Vmvga => "vmvga",
            Self::Cirrus => "cirrus",
            Self::Bochs => "bochs",
            Self::Ramfb => "ramfb",
            Self::None => "none",
        }
    }

    pub fn supports_video_memory(self) -> bool {
        matches!(self, Self::Virtio | Self::Qxl | Self::Vga | Self::Vmvga)
    }

    pub fn supports_multiple_heads(self) -> bool {
        matches!(self, Self::Virtio | Self::Qxl)
    }

    pub fn max_heads(self) -> u32 {
        if self.supports_multiple_heads() {
            4
        } else {
            1
        }
    }

    pub fn from_combo_index(index: i32) -> Self {
        match index {
            1 => Self::Vga,
            2 => Self::Qxl,
            3 => Self::Vmvga,
            4 => Self::Cirrus,
            5 => Self::Bochs,
            6 => Self::Ramfb,
            7 => Self::None,
            _ => Self::Virtio,
        }
    }
}

pub const VIDEO_ADAPTER_LABELS: &[&str] = &[
    "virtio", "vga", "qxl", "vmvga", "cirrus", "bochs", "ramfb", "none",
];

/// How the console framebuffer is scaled inside the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayScaleMode {
    FitToWindow,
    Native,
}

impl DisplayScaleMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::FitToWindow => "Fit to window",
            Self::Native => "Native resolution",
        }
    }

    pub fn from_index(index: i32) -> Self {
        if index == 1 {
            Self::Native
        } else {
            Self::FitToWindow
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::FitToWindow => 0,
            Self::Native => 1,
        }
    }
}

/// When a console gives captured keyboard and mouse back to this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConsoleCapture {
    /// Only with the capture shortcut. The pointer stays in the window.
    #[default]
    Locked,
    /// Also with a click outside of the screen, or on the way to the title bar.
    Automatic,
}

/// Shortcut that captures keyboard and mouse for the guest, and releases them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleHostKey {
    RightAltEnter,
    RightControl,
    ControlAlt,
    ControlShiftAlt,
    Pause,
}

impl ConsoleHostKey {
    /// In the order of the preferences window. The first one is the default.
    const ALL: [Self; 5] = [
        Self::RightAltEnter,
        Self::RightControl,
        Self::ControlAlt,
        Self::ControlShiftAlt,
        Self::Pause,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::RightAltEnter => "Right Alt+Enter",
            Self::RightControl => "Right Ctrl",
            Self::ControlAlt => "Ctrl+Alt",
            Self::ControlShiftAlt => "Ctrl+Shift+Alt",
            Self::Pause => "Pause",
        }
    }

    pub fn from_index(index: i32) -> Self {
        usize::try_from(index)
            .ok()
            .and_then(|index| Self::ALL.get(index).copied())
            .unwrap_or(Self::RightAltEnter)
    }

    pub fn index(self) -> i32 {
        Self::ALL
            .iter()
            .position(|key| *key == self)
            .unwrap_or_default() as i32
    }

    /// Anything unknown is the default. That includes "right-ctrl", which older
    /// versions stored as their default before it could be chosen.
    pub fn parse(value: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|key| key.as_str() == value.trim())
            .unwrap_or(Self::RightAltEnter)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RightAltEnter => "right-alt-enter",
            Self::RightControl => "right-control",
            Self::ControlAlt => "ctrl-alt",
            Self::ControlShiftAlt => "ctrl-shift-alt",
            Self::Pause => "pause",
        }
    }

    /// The scancodes of each part. Any one of a part is enough.
    fn parts(self) -> &'static [&'static [u32]] {
        match self {
            Self::RightAltEnter => &[&[0xe038], &[0x1c, 0xe01c]],
            Self::RightControl => &[&[0xe01d]],
            Self::ControlAlt => &[&[0x1d, 0xe01d], &[0x38]],
            Self::ControlShiftAlt => &[&[0x1d, 0xe01d], &[0x2a, 0x36], &[0x38]],
            Self::Pause => &[&[0xe046]],
        }
    }

    pub fn contains(self, scancode: u32) -> bool {
        self.parts().iter().any(|part| part.contains(&scancode))
    }

    /// Whether this key only starts the shortcut. The guest must not see it
    /// before it is clear that something else was meant.
    pub fn may_begin_with(self, scancode: u32) -> bool {
        self.parts().len() > 1 && is_modifier(scancode) && self.contains(scancode)
    }

    /// Whether pressing this key completes the shortcut. `held` includes it.
    pub fn completed_by(self, scancode: u32, held: &[u32]) -> bool {
        let modifiers_only = self.parts().iter().all(|part| is_modifier(part[0]));
        self.contains(scancode)
            && (modifiers_only || !is_modifier(scancode) || self.parts().len() == 1)
            && self
                .parts()
                .iter()
                .all(|part| part.iter().any(|code| held.contains(code)))
            // Otherwise Ctrl+Alt would be part of Ctrl+Shift+Alt.
            && (self.parts().len() == 1
                || held
                    .iter()
                    .all(|code| !matches!(code, 0x2a | 0x36) || self.contains(*code)))
    }
}

fn is_modifier(scancode: u32) -> bool {
    matches!(scancode, 0x1d | 0xe01d | 0x38 | 0xe038 | 0x2a | 0x36)
}

/// How the guest shows its mouse pointer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GuestCursor {
    /// The guest draws it into the picture.
    #[default]
    InPicture,
    /// The guest shows none at the moment.
    Hidden,
    /// It is not in the picture, and the client has to draw it.
    Shape(CursorShape),
    /// The guest has one that cannot be shown.
    Unknown,
}

/// RGBA pixels, premultiplied with their alpha.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorShape {
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub rgba: std::sync::Arc<[u8]>,
}

/// Console connection lifecycle shown in the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
    Failed,
}

impl ConsoleConnectionState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "Disconnected",
            Self::Connecting => "Connecting",
            Self::Connected => "Connected",
            Self::Reconnecting => "Reconnecting",
            Self::Failed => "Connection failed",
        }
    }
}

/// RGBA framebuffer produced by a console protocol client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub generation: u64,
}

impl ConsoleFrame {
    pub fn new(width: u32, height: u32) -> Self {
        let pixels = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        Self {
            width,
            height,
            rgba: vec![0; pixels],
            generation: 0,
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if self.width == width && self.height == height {
            return;
        }
        *self = Self::new(width, height);
        self.generation = self.generation.wrapping_add(1);
    }
}

/// Keyboard, pointer, or clipboard event sent to a guest console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsoleInput {
    Key {
        keysym: u32,
        scancode: u32,
        pressed: bool,
    },
    Pointer {
        x: u16,
        y: u16,
        buttons: u8,
    },
    /// Movement for a guest whose pointing device has no absolute position.
    Motion {
        dx: i32,
        dy: i32,
        buttons: u8,
    },
    Clipboard(String),
}

/// Scaled destination for a guest framebuffer inside a viewport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScaledView {
    pub width: f32,
    pub height: f32,
    pub scale: f32,
    pub offset_x: f32,
    pub offset_y: f32,
}

/// Map a guest framebuffer into a viewport using fit or native scaling.
pub fn scale_framebuffer(
    guest_width: u32,
    guest_height: u32,
    viewport_width: f32,
    viewport_height: f32,
    mode: DisplayScaleMode,
    extra_scale: f32,
) -> ScaledView {
    let guest_width = guest_width.max(1) as f32;
    let guest_height = guest_height.max(1) as f32;
    let extra = extra_scale.clamp(0.25, 4.0);
    let scale = match mode {
        DisplayScaleMode::Native => extra,
        DisplayScaleMode::FitToWindow => {
            let fit = (viewport_width / guest_width)
                .min(viewport_height / guest_height)
                .max(0.01);
            fit * extra
        }
    };
    let width = guest_width * scale;
    let height = guest_height * scale;
    ScaledView {
        width,
        height,
        scale,
        offset_x: ((viewport_width - width) / 2.0).max(0.0),
        offset_y: ((viewport_height - height) / 2.0).max(0.0),
    }
}

/// Convert a viewport pointer position into guest framebuffer coordinates.
pub fn map_pointer_to_guest(
    pointer_x: f32,
    pointer_y: f32,
    view: ScaledView,
    guest_width: u32,
    guest_height: u32,
) -> (u16, u16) {
    let local_x =
        ((pointer_x - view.offset_x) / view.scale).clamp(0.0, guest_width.saturating_sub(1) as f32);
    let local_y = ((pointer_y - view.offset_y) / view.scale)
        .clamp(0.0, guest_height.saturating_sub(1) as f32);
    // A guest pixel covers the whole area up to the next one.
    (local_x.floor() as u16, local_y.floor() as u16)
}

/// Map a Slint-style key name or character to an X11/RFB keysym and XT scancode.
pub fn map_console_key(key_name: &str, text: &str) -> Option<(u32, u32)> {
    if let Some(mapped) = named_key(key_name) {
        return Some(mapped);
    }
    let ch = text.chars().next().or_else(|| {
        let mut chars = key_name.chars();
        let first = chars.next()?;
        if chars.next().is_none() {
            Some(first)
        } else {
            None
        }
    })?;
    Some(character_key(ch))
}

/// The XT scancode of a Linux key code. It names the key itself, so the guest
/// applies its own keyboard layout.
pub fn scancode_from_evdev(code: u32) -> Option<u32> {
    Some(match code {
        // The main block, the keypad, and F1 to F12 share their numbers.
        1..=83 | 86..=88 => code,
        89 => 0x73,
        92 => 0x79,
        93 => 0x70,
        94 => 0x7b,
        96 => 0xe01c,
        97 => 0xe01d,
        98 => 0xe035,
        99 => 0xe037,
        100 => 0xe038,
        102 => 0xe047,
        103 => 0xe048,
        104 => 0xe049,
        105 => 0xe04b,
        106 => 0xe04d,
        107 => 0xe04f,
        108 => 0xe050,
        109 => 0xe051,
        110 => 0xe052,
        111 => 0xe053,
        113 => 0xe020,
        114 => 0xe02e,
        115 => 0xe030,
        117 => 0x59,
        119 => 0xe046,
        124 => 0x7d,
        125 => 0xe05b,
        126 => 0xe05c,
        127 => 0xe05d,
        163 => 0xe019,
        164 => 0xe022,
        165 => 0xe010,
        166 => 0xe024,
        _ => return None,
    })
}

/// What keyboards send for the symbols on their function keys, by Linux key
/// code. The keyboard decides between these and F1 to F12 (Fn, Fn lock), and no
/// program can see which key was really pressed.
pub fn symbol_key_name(code: u32) -> Option<&'static str> {
    Some(match code {
        113 => "Mute",
        114 => "Volume down",
        115 => "Volume up",
        140 => "Calculator",
        142 => "Sleep",
        148 | 149 | 202 | 203 => "A special key",
        163 => "Next track",
        164 => "Play/Pause",
        165 => "Previous track",
        166 => "Stop",
        212 => "Camera",
        224 => "Brightness down",
        225 => "Brightness up",
        227 => "Switch display",
        228 => "Keyboard light",
        229 => "Keyboard light down",
        230 => "Keyboard light up",
        238 | 247 => "Airplane mode",
        248 => "Microphone mute",
        530..=532 => "Touchpad",
        _ => return None,
    })
}

/// The name of a key that does not type a character.
pub fn scancode_name(scancode: u32) -> &'static str {
    const NAMES: [&str; 43] = [
        "Escape",
        "Return",
        "Tab",
        "Backspace",
        "Delete",
        "Insert",
        "Home",
        "End",
        "PageUp",
        "PageDown",
        "Left",
        "Up",
        "Right",
        "Down",
        "ShiftLeft",
        "ShiftRight",
        "ControlLeft",
        "ControlRight",
        "AltLeft",
        "AltRight",
        "SuperLeft",
        "SuperRight",
        "Menu",
        "CapsLock",
        "ScrollLock",
        "NumLock",
        "PrintScreen",
        "Pause",
        "Space",
        "F1",
        "F2",
        "F3",
        "F4",
        "F5",
        "F6",
        "F7",
        "F8",
        "F9",
        "F10",
        "F11",
        "F12",
        "KeypadEnter",
        "KeypadDivide",
    ];
    NAMES
        .into_iter()
        .find(|name| named_key(name).is_some_and(|(_, code)| code == scancode))
        .unwrap_or("")
}

/// The keysym of a physical key. `text` is what it types on the host, if
/// anything.
pub fn keysym_for(scancode: u32, text: &str) -> u32 {
    let name = match scancode_name(scancode) {
        // The keypad without Num Lock: the same keys as in the block beside it.
        "" if text.is_empty() => scancode_name(0xe000 | scancode),
        name => name,
    };
    if let Some((keysym, _)) = named_key(name) {
        return keysym;
    }
    text.chars()
        .next()
        .filter(|ch| !ch.is_control())
        .map_or(0, |ch| character_key(ch).0)
}

fn named_key(name: &str) -> Option<(u32, u32)> {
    Some(match name {
        "Escape" | "Esc" => (0xff1b, 0x01),
        "Return" | "Enter" => (0xff0d, 0x1c),
        "Tab" => (0xff09, 0x0f),
        "Backspace" => (0xff08, 0x0e),
        "Delete" => (0xffff, 0xe053),
        "Insert" => (0xff63, 0xe052),
        "Home" => (0xff50, 0xe047),
        "End" => (0xff57, 0xe04f),
        "PageUp" => (0xff55, 0xe049),
        "PageDown" => (0xff56, 0xe051),
        "Left" | "LeftArrow" => (0xff51, 0xe04b),
        "Up" | "UpArrow" => (0xff52, 0xe048),
        "Right" | "RightArrow" => (0xff53, 0xe04d),
        "Down" | "DownArrow" => (0xff54, 0xe050),
        "Shift" | "ShiftLeft" => (0xffe1, 0x2a),
        "ShiftRight" => (0xffe2, 0x36),
        "Control" | "ControlLeft" => (0xffe3, 0x1d),
        "ControlRight" | "RightControl" => (0xffe4, 0xe01d),
        "Alt" | "AltLeft" => (0xffe9, 0x38),
        "AltRight" => (0xffea, 0xe038),
        "Meta" | "Super" | "SuperLeft" => (0xffeb, 0xe05b),
        "SuperRight" => (0xffec, 0xe05c),
        "Menu" => (0xff67, 0xe05d),
        "CapsLock" => (0xffe5, 0x3a),
        "ScrollLock" => (0xff14, 0x46),
        "NumLock" => (0xff7f, 0x45),
        "KeypadEnter" => (0xff8d, 0xe01c),
        "KeypadDivide" => (0xffaf, 0xe035),
        "PrintScreen" => (0xff61, 0xe037),
        "F1" => (0xffbe, 0x3b),
        "F2" => (0xffbf, 0x3c),
        "F3" => (0xffc0, 0x3d),
        "F4" => (0xffc1, 0x3e),
        "F5" => (0xffc2, 0x3f),
        "F6" => (0xffc3, 0x40),
        "F7" => (0xffc4, 0x41),
        "F8" => (0xffc5, 0x42),
        "F9" => (0xffc6, 0x43),
        "F10" => (0xffc7, 0x44),
        "F11" => (0xffc8, 0x57),
        "F12" => (0xffc9, 0x58),
        "Pause" => (0xff13, 0xe046),
        "Space" | " " => (0x20, 0x39),
        _ => return None,
    })
}

fn character_key(ch: char) -> (u32, u32) {
    // X11 numbers characters after Latin-1 by their Unicode value.
    let keysym = match ch as u32 {
        code @ 0..=0xff => code,
        code => 0x0100_0000 | code,
    };
    let scancode = match ch.to_ascii_lowercase() {
        'a' => 0x1e,
        'b' => 0x30,
        'c' => 0x2e,
        'd' => 0x20,
        'e' => 0x12,
        'f' => 0x21,
        'g' => 0x22,
        'h' => 0x23,
        'i' => 0x17,
        'j' => 0x24,
        'k' => 0x25,
        'l' => 0x26,
        'm' => 0x32,
        'n' => 0x31,
        'o' => 0x18,
        'p' => 0x19,
        'q' => 0x10,
        'r' => 0x13,
        's' => 0x1f,
        't' => 0x14,
        'u' => 0x16,
        'v' => 0x2f,
        'w' => 0x11,
        'x' => 0x2d,
        'y' => 0x15,
        'z' => 0x2c,
        '1' | '!' => 0x02,
        '2' | '@' => 0x03,
        '3' | '#' => 0x04,
        '4' | '$' => 0x05,
        '5' | '%' => 0x06,
        '6' | '^' => 0x07,
        '7' | '&' => 0x08,
        '8' | '*' => 0x09,
        '9' | '(' => 0x0a,
        '0' | ')' => 0x0b,
        '-' | '_' => 0x0c,
        '=' | '+' => 0x0d,
        '[' | '{' => 0x1a,
        ']' | '}' => 0x1b,
        '\\' | '|' => 0x2b,
        ';' | ':' => 0x27,
        '\'' | '"' => 0x28,
        '`' | '~' => 0x29,
        ',' | '<' => 0x33,
        '.' | '>' => 0x34,
        '/' | '?' => 0x35,
        ' ' => 0x39,
        _ => 0,
    };
    (keysym, scancode)
}

/// Validate virtual display configuration before a confirmed settings save.
pub fn validate_display_settings(
    video_adapter: &str,
    vram_kib: Option<u32>,
    ram_kib: Option<u32>,
    vgamem_kib: Option<u32>,
    heads: u32,
    width: Option<u32>,
    height: Option<u32>,
) -> Result<()> {
    let adapter = video_adapter.trim();
    if adapter.is_empty() {
        return Err(Error::InvalidConfig(
            "video adapter must not be empty".into(),
        ));
    }
    if let Some(kind) = VideoAdapterKind::parse(adapter) {
        if heads == 0 {
            return Err(Error::InvalidConfig(
                "display heads must be at least 1".into(),
            ));
        }
        if heads > kind.max_heads() {
            return Err(Error::InvalidConfig(format!(
                "{} supports at most {} display head(s)",
                kind.libvirt_type(),
                kind.max_heads()
            )));
        }
        if !kind.supports_video_memory()
            && (vram_kib.is_some() || ram_kib.is_some() || vgamem_kib.is_some())
        {
            return Err(Error::InvalidConfig(format!(
                "{} does not support configurable video memory",
                kind.libvirt_type()
            )));
        }
    } else if heads == 0 {
        return Err(Error::InvalidConfig(
            "display heads must be at least 1".into(),
        ));
    }
    if let Some(vram) = vram_kib {
        if !(1024..=262144).contains(&vram) {
            return Err(Error::InvalidConfig(
                "video memory must be between 1024 and 262144 KiB".into(),
            ));
        }
    }
    if let Some(ram) = ram_kib {
        if !(1024..=262144).contains(&ram) {
            return Err(Error::InvalidConfig(
                "video RAM must be between 1024 and 262144 KiB".into(),
            ));
        }
    }
    if let Some(vgamem) = vgamem_kib {
        if !(1024..=65536).contains(&vgamem) {
            return Err(Error::InvalidConfig(
                "VGA memory must be between 1024 and 65536 KiB".into(),
            ));
        }
    }
    match (width, height) {
        (Some(width), Some(height)) => {
            if !(640..=7680).contains(&width) || !(480..=4320).contains(&height) {
                return Err(Error::InvalidConfig(
                    "display resolution must be between 640x480 and 7680x4320".into(),
                ));
            }
        }
        (None, None) => {}
        _ => {
            return Err(Error::InvalidConfig(
                "display resolution requires both width and height".into(),
            ));
        }
    }
    Ok(())
}

/// Delay used between automatic console reconnect attempts.
pub fn reconnect_delay_ms(attempt: u32) -> u64 {
    match attempt {
        0 => 250,
        1 => 500,
        2 => 1000,
        _ => 2000,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_adapters_report_memory_and_head_limits() {
        assert!(VideoAdapterKind::Qxl.supports_multiple_heads());
        assert_eq!(VideoAdapterKind::Vga.max_heads(), 1);
        assert!(VideoAdapterKind::Virtio.supports_video_memory());
        assert!(!VideoAdapterKind::Cirrus.supports_video_memory());
        assert_eq!(VideoAdapterKind::from_combo_index(2).libvirt_type(), "qxl");
    }

    #[test]
    fn fit_to_window_preserves_aspect_ratio() {
        let view = scale_framebuffer(800, 600, 400.0, 400.0, DisplayScaleMode::FitToWindow, 1.0);
        assert!((view.width - 400.0).abs() < 0.1);
        assert!((view.height - 300.0).abs() < 0.1);
        assert!(view.offset_y > 0.0);
    }

    #[test]
    fn native_resolution_uses_guest_size() {
        let view = scale_framebuffer(1024, 768, 400.0, 400.0, DisplayScaleMode::Native, 1.0);
        assert_eq!(view.width, 1024.0);
        assert_eq!(view.height, 768.0);
    }

    #[test]
    fn pointer_maps_through_fitted_view() {
        let view = scale_framebuffer(800, 600, 400.0, 300.0, DisplayScaleMode::FitToWindow, 1.0);
        let (x, y) = map_pointer_to_guest(200.0, 150.0, view, 800, 600);
        assert_eq!((x, y), (400, 300));
    }

    #[test]
    fn every_guest_pixel_can_be_reached_and_stays_under_the_pointer() {
        let guests = [(640, 480), (1024, 768), (1920, 1080), (1080, 1920)];
        // Letterboxed above and below, at the sides, larger, and smaller.
        let windows = [
            (1040.0, 776.0),
            (1707.0, 900.0),
            (480.0, 1000.0),
            (333.0, 222.0),
        ];
        for (guest_width, guest_height) in guests {
            for (width, height) in windows {
                let view = scale_framebuffer(
                    guest_width,
                    guest_height,
                    width,
                    height,
                    DisplayScaleMode::FitToWindow,
                    1.0,
                );
                assert!((view.width / guest_width as f32 - view.scale).abs() < 0.001);
                assert!((view.height / guest_height as f32 - view.scale).abs() < 0.001);
                assert!((view.offset_x * 2.0 + view.width - width).abs() < 0.1);
                assert!((view.offset_y * 2.0 + view.height - height).abs() < 0.1);
                let to_guest = |x, y| map_pointer_to_guest(x, y, view, guest_width, guest_height);
                // The middle of a drawn pixel is that pixel.
                for (x, y) in [
                    (0, 0),
                    (guest_width / 3, guest_height / 7),
                    (guest_width - 1, guest_height - 1),
                ] {
                    let at = |pixel: u32, offset: f32| offset + (pixel as f32 + 0.5) * view.scale;
                    assert_eq!(
                        to_guest(at(x, view.offset_x), at(y, view.offset_y)),
                        (x as u16, y as u16)
                    );
                }
                // The bars belong to the nearest edge.
                assert_eq!(to_guest(-5.0, -5.0), (0, 0));
                assert_eq!(
                    to_guest(width + 5.0, height + 5.0),
                    (guest_width as u16 - 1, guest_height as u16 - 1)
                );
            }
        }
    }

    #[test]
    fn physical_keys_do_not_depend_on_the_host_layout() {
        assert_eq!(scancode_from_evdev(30), Some(0x1e));
        assert_eq!(scancode_from_evdev(125), Some(0xe05b));
        assert_eq!(scancode_from_evdev(119), Some(0xe046));
        assert_eq!(scancode_from_evdev(500), None);
        assert_eq!(scancode_name(0xe05b), "SuperLeft");
        assert_eq!(scancode_name(0xe01d), "ControlRight");
        assert_eq!(scancode_name(0x1e), "");
        assert_eq!(keysym_for(0x1e, "A"), 0x41);
        // The same key with an Arabic layout.
        assert_eq!(keysym_for(0x1e, "ش"), 0x0100_0634);
        assert_eq!(keysym_for(0x1c, "\r"), 0xff0d);
        assert_eq!(keysym_for(0x0f, "\t"), 0xff09);
        // The keypad with and without Num Lock.
        assert_eq!(keysym_for(0x47, "7"), 0x37);
        assert_eq!(keysym_for(0x47, ""), 0xff50);
    }

    #[test]
    fn function_keys_are_told_from_the_symbols_on_them() {
        // Linux key code, scancode, and keysym of F1 to F12.
        for (index, code) in (59..=68).chain(87..=88).enumerate() {
            let scancode = scancode_from_evdev(code).unwrap();
            assert_eq!(scancode, code);
            assert_eq!(scancode_name(scancode), format!("F{}", index + 1));
            assert_eq!(keysym_for(scancode, ""), 0xffbe + index as u32);
            assert_eq!(symbol_key_name(code), None);
        }
        assert_eq!(symbol_key_name(114), Some("Volume down"));
        // No PC keyboard has a scancode for this one.
        assert_eq!(symbol_key_name(224), Some("Brightness down"));
        assert_eq!(scancode_from_evdev(224), None);
        assert_eq!(symbol_key_name(30), None);
    }

    #[test]
    fn shortcuts_are_recognised_by_their_keys() {
        use ConsoleHostKey::*;
        // Right Alt first, then either Enter key.
        assert!(RightAltEnter.completed_by(0x1c, &[0xe038, 0x1c]));
        assert!(RightAltEnter.completed_by(0xe01c, &[0xe038, 0xe01c]));
        assert!(!RightAltEnter.completed_by(0xe038, &[0x1c, 0xe038]));
        // Enter alone, and with the left Alt key.
        assert!(!RightAltEnter.completed_by(0x1c, &[0x1c]));
        assert!(!RightAltEnter.completed_by(0x1c, &[0x38, 0x1c]));
        assert!(RightAltEnter.may_begin_with(0xe038));
        assert!(!RightAltEnter.may_begin_with(0x1c));
        assert!(!RightAltEnter.may_begin_with(0x38));

        assert!(RightControl.completed_by(0xe01d, &[0xe01d]));
        assert!(!RightControl.may_begin_with(0xe01d));
        assert!(ControlAlt.completed_by(0x38, &[0x1d, 0x38]));
        assert!(ControlAlt.completed_by(0x1d, &[0x38, 0x1d]));
        assert!(!ControlAlt.completed_by(0x38, &[0x1d, 0x2a, 0x38]));
        assert!(ControlShiftAlt.completed_by(0x2a, &[0x1d, 0x38, 0x2a]));
        assert!(Pause.completed_by(0xe046, &[0xe046]));
    }

    #[test]
    fn shortcuts_survive_being_stored() {
        for key in ConsoleHostKey::ALL {
            assert_eq!(ConsoleHostKey::parse(key.as_str()), key);
            assert_eq!(ConsoleHostKey::from_index(key.index()), key);
        }
        // The old default, which nobody chose.
        let old = ConsoleHostKey::parse("right-ctrl");
        assert_eq!(old, ConsoleHostKey::RightAltEnter);
        assert_eq!(old.index(), 0);
    }

    #[test]
    fn keyboard_mapping_covers_letters_and_special_keys() {
        assert_eq!(map_console_key("a", "a"), Some((b'a' as u32, 0x1e)));
        assert_eq!(map_console_key("Return", ""), Some((0xff0d, 0x1c)));
        assert_eq!(map_console_key("F1", ""), Some((0xffbe, 0x3b)));
        assert_eq!(map_console_key("", "ł"), Some((0x0100_0142, 0)));
    }

    #[test]
    fn unsupported_heads_and_partial_resolution_are_rejected() {
        assert!(validate_display_settings("vga", None, None, None, 2, None, None).is_err());
        assert!(
            validate_display_settings("virtio", Some(16384), None, None, 2, Some(1280), None)
                .is_err()
        );
        assert!(validate_display_settings(
            "qxl",
            Some(16384),
            None,
            None,
            2,
            Some(1280),
            Some(800)
        )
        .is_ok());
        assert!(validate_display_settings("mystery", None, None, None, 1, None, None).is_ok());
    }

    #[test]
    fn reconnect_backoff_increases() {
        assert!(reconnect_delay_ms(3) > reconnect_delay_ms(0));
    }
}
