//! Blocking SPICE client used by the embedded console.
//!
//! The client speaks mini-header framing, ticket authentication, and the main,
//! display, and inputs channels. Image compression is requested off so QEMU can
//! send raw bitmaps that decode into an RGBA framebuffer.

use std::collections::HashMap;
use std::os::fd::{AsFd, BorrowedFd};
use std::time::Duration;

use rand::rngs::OsRng;
use rsa::pkcs8::DecodePublicKey;
use rsa::{Oaep, RsaPublicKey};
use sha1::Sha1;
use veyron_core::error::{Error, Result};
use veyron_core::vm::console::ConsoleEndpoint;
use veyron_core::vm::display::{ConsoleFrame, ConsoleInput, CursorShape, GuestCursor};

use crate::console_io::{read_exact_deadline, set_timeouts, write_all, ConsoleStream};
use crate::spice_agent::AgentLink;

const MAGIC: u32 = 0x5144_4552;
const MAJOR: u32 = 2;
const MINOR: u32 = 2;
const CHANNEL_MAIN: u8 = 1;
const CHANNEL_DISPLAY: u8 = 2;
const CHANNEL_INPUTS: u8 = 3;
const CHANNEL_CURSOR: u8 = 4;
const CAP_AUTH_SELECTION: u32 = 1 << 0;
const CAP_AUTH_SPICE: u32 = 1 << 1;
const CAP_MINI_HEADER: u32 = 1 << 3;
const MAIN_CAP_AGENT_CONNECTED_TOKENS: u32 = 1 << 2;
const DISPLAY_CAP_PREF_COMPRESSION: u32 = 1 << 6;
const AUTH_SPICE: u32 = 1;
const LINK_ERR_OK: u32 = 0;
const LINK_ERR_NEED_SECURED: u32 = 5;
const LINK_ERR_PERMISSION_DENIED: u32 = 7;
const LINK_ERR_BAD_CONNECTION_ID: u32 = 8;
const LINK_ERR_CHANNEL_NOT_AVAILABLE: u32 = 9;
const MSG_SET_ACK: u16 = 3;
const MSG_PING: u16 = 4;
const MSG_DISCONNECTING: u16 = 6;
const MSGC_ACK_SYNC: u16 = 1;
const MSGC_ACK: u16 = 2;
const MSGC_PONG: u16 = 3;
const MSG_MAIN_INIT: u16 = 103;
const MSG_MAIN_CHANNELS_LIST: u16 = 104;
const MSG_MAIN_MOUSE_MODE: u16 = 105;
const MSG_MAIN_AGENT_CONNECTED: u16 = 107;
const MSG_MAIN_AGENT_DISCONNECTED: u16 = 108;
const MSG_MAIN_AGENT_DATA: u16 = 109;
const MSG_MAIN_AGENT_TOKEN: u16 = 110;
const MSG_MAIN_AGENT_CONNECTED_TOKENS: u16 = 115;
const MSGC_MAIN_ATTACH_CHANNELS: u16 = 104;
const MSGC_MAIN_MOUSE_MODE_REQUEST: u16 = 105;
const MSGC_MAIN_AGENT_START: u16 = 106;
const MSGC_MAIN_AGENT_DATA: u16 = 107;
const MSG_DISPLAY_MODE: u16 = 101;
const MSG_DISPLAY_COPY_BITS: u16 = 104;
const MSG_DISPLAY_INVAL_LIST: u16 = 105;
const MSG_DISPLAY_INVAL_ALL_PIXMAPS: u16 = 106;
const MSG_DISPLAY_DRAW_FILL: u16 = 302;
const MSG_DISPLAY_DRAW_COPY: u16 = 304;
const MSG_DISPLAY_DRAW_BLACKNESS: u16 = 306;
const MSG_DISPLAY_DRAW_WHITENESS: u16 = 307;
const MSG_DISPLAY_SURFACE_CREATE: u16 = 314;
const MSGC_DISPLAY_INIT: u16 = 101;
const MSGC_DISPLAY_PREFERRED_COMPRESSION: u16 = 103;
const IMAGE_COMPRESSION_OFF: u8 = 1;
const MSG_CURSOR_INIT: u16 = 101;
const MSG_CURSOR_RESET: u16 = 102;
const MSG_CURSOR_SET: u16 = 103;
const MSG_CURSOR_MOVE: u16 = 104;
const MSG_CURSOR_HIDE: u16 = 105;
const MSG_CURSOR_INVAL_ONE: u16 = 107;
const MSG_CURSOR_INVAL_ALL: u16 = 108;
const CURSOR_FLAG_NONE: u16 = 1 << 0;
const CURSOR_FLAG_CACHE_ME: u16 = 1 << 1;
const CURSOR_FLAG_FROM_CACHE: u16 = 1 << 2;
const CURSOR_TYPE_ALPHA: u8 = 0;
const CURSOR_TYPE_MONO: u8 = 1;
const CURSOR_TYPE_COLOR32: u8 = 6;
const MAX_CURSOR_SIDE: usize = 1024;
const MSG_INPUTS_MOUSE_MOTION_ACK: u16 = 111;
const MSGC_INPUTS_KEY_DOWN: u16 = 101;
const MSGC_INPUTS_KEY_UP: u16 = 102;
const MSGC_INPUTS_MOUSE_MOTION: u16 = 111;
const MSGC_INPUTS_MOUSE_POSITION: u16 = 112;
const MSGC_INPUTS_MOUSE_PRESS: u16 = 113;
const MSGC_INPUTS_MOUSE_RELEASE: u16 = 114;
const IMAGE_TYPE_BITMAP: u8 = 0;
const IMAGE_TYPE_FROM_CACHE: u8 = 103;
const IMAGE_TYPE_FROM_CACHE_LOSSLESS: u8 = 106;
const IMAGE_FLAG_CACHE_ME: u8 = 1 << 0;
const IMAGE_FLAG_CACHE_REPLACE_ME: u8 = 1 << 2;
const SURFACE_FLAG_PRIMARY: u32 = 1 << 0;
const RES_TYPE_PIXMAP: u8 = 1;
const BRUSH_TYPE_SOLID: u8 = 1;
const CLIP_TYPE_RECTS: u8 = 1;
const BITMAP_PAL_FROM_CACHE: u8 = 2;
const BITMAP_TOP_DOWN: u8 = 4;
const MOUSE_MODE_CLIENT: u32 = 2;
/// The server acknowledges relative motion in bunches of four.
const MOTION_ACK_BUNCH: u32 = 4;
const MAX_PENDING_MOTION: u32 = 8;
/// Image cache shared with the server, in pixels.
const PIXMAP_CACHE_PIXELS: i64 = 4 * 1024 * 1024;
const MAX_SURFACE_SIDE: u32 = 16384;

/// Only used when data is already there.
const READ_WAIT: Duration = Duration::from_secs(5);
/// Uncompressed frames are sent whole; this covers an 8K 32-bit update.
const MAX_MESSAGE_BYTES: usize = 160 * 1024 * 1024;
const LINK_MESS_BYTES: usize = 18;
const LINK_REPLY_BYTES: usize = 178;
const MAX_LINK_REPLY_BYTES: usize = 64 * 1024;
/// Input waits while the picture is read, so that must not take long.
const DISPLAY_BUDGET: Duration = Duration::from_millis(8);
const SETUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Live SPICE console session.
pub struct SpiceClient {
    main: SpiceChannel,
    display: Option<SpiceChannel>,
    inputs: Option<SpiceChannel>,
    cursor: Option<SpiceChannel>,
    pointer: PointerState,
    frame: ConsoleFrame,
    cache: HashMap<u64, CachedImage>,
    mouse_mode: u32,
    buttons: u16,
    /// Relative motion that has not been sent yet.
    motion: (i32, i32),
    pending_motion: u32,
    primary_surface: u32,
    agent: AgentLink,
    clipboard: Option<String>,
    dirty: bool,
    closed: bool,
}

/// The pointer of a guest whose graphics card draws it, not the guest.
#[derive(Default)]
struct PointerState {
    /// `None` as long as the guest has not defined one.
    shape: Option<GuestCursor>,
    visible: bool,
    position: (i32, i32),
    cache: HashMap<u64, GuestCursor>,
    changes: u64,
}

impl PointerState {
    fn cursor(&self) -> GuestCursor {
        match &self.shape {
            None => GuestCursor::InPicture,
            Some(_) if !self.visible => GuestCursor::Hidden,
            Some(shape) => shape.clone(),
        }
    }

    fn handle(&mut self, msg_type: u16, body: &[u8]) {
        let before = (self.visible, self.shape.is_some());
        match msg_type {
            MSG_CURSOR_INIT => {
                self.cache.clear();
                self.place(body);
                self.define(body, 8);
            }
            MSG_CURSOR_SET => {
                self.place(body);
                self.define(body, 4);
            }
            MSG_CURSOR_MOVE => {
                self.place(body);
                self.visible = true;
            }
            MSG_CURSOR_HIDE => self.visible = false,
            MSG_CURSOR_RESET => self.shape = None,
            MSG_CURSOR_INVAL_ONE if body.len() >= 8 => {
                self.cache.remove(&u64_le(&body[..8]));
            }
            MSG_CURSOR_INVAL_ALL => self.cache.clear(),
            _ => {}
        }
        if before != (self.visible, self.shape.is_some()) {
            self.changes += 1;
        }
    }

    fn place(&mut self, body: &[u8]) {
        if let (Some(x), Some(y)) = (read_u16(body, 0), read_u16(body, 2)) {
            self.position = (i32::from(x as i16), i32::from(y as i16));
        }
    }

    /// `visible: u8`, then `flags: u16`, `unique: u64`, `type: u8`, the size
    /// and the hot spot as 16-bit numbers, and the pixels.
    fn define(&mut self, body: &[u8], offset: usize) {
        self.changes += 1;
        self.visible = body.get(offset).is_some_and(|visible| *visible != 0);
        let body = body.get(offset + 1..).unwrap_or_default();
        let flags = read_u16(body, 0).unwrap_or(CURSOR_FLAG_NONE);
        if flags & CURSOR_FLAG_NONE != 0 || body.len() < 19 {
            self.shape = None;
            return;
        }
        let id = u64_le(&body[2..10]);
        if flags & CURSOR_FLAG_FROM_CACHE != 0 {
            let cached = self.cache.get(&id).cloned();
            self.shape = Some(cached.unwrap_or(GuestCursor::Unknown));
            return;
        }
        let shape = decode_cursor(&body[10..]).map_or(GuestCursor::Unknown, GuestCursor::Shape);
        if flags & CURSOR_FLAG_CACHE_ME != 0 {
            self.cache.insert(id, shape.clone());
        }
        self.shape = Some(shape);
    }
}

fn decode_cursor(body: &[u8]) -> Option<CursorShape> {
    let field = |offset| read_u16(body, offset).map(usize::from);
    let (width, height) = (field(1)?, field(3)?);
    let (hot_x, hot_y) = (field(5)?, field(7)?);
    let data = body.get(9..)?;
    if !(1..=MAX_CURSOR_SIDE).contains(&width) || !(1..=MAX_CURSOR_SIDE).contains(&height) {
        return None;
    }
    let pixels = width * height;
    // One bit for each pixel, in rows of whole bytes.
    let stride = width.div_ceil(8);
    let bit = |mask: &[u8], index: usize| {
        mask[index / width * stride + index % width / 8] & (0x80 >> (index % width % 8)) != 0
    };
    let mut rgba = Vec::with_capacity(pixels * 4);
    match body[0] {
        CURSOR_TYPE_ALPHA => {
            for pixel in data.get(..pixels * 4)?.as_chunks::<4>().0 {
                rgba.extend([pixel[2], pixel[1], pixel[0], pixel[3]]);
            }
        }
        // Colours, then a mask of the transparent pixels.
        CURSOR_TYPE_COLOR32 => {
            let (colours, mask) = data
                .get(..pixels * 4 + stride * height)?
                .split_at(pixels * 4);
            for (index, pixel) in colours.as_chunks::<4>().0.iter().enumerate() {
                if bit(mask, index) {
                    rgba.extend([0; 4]);
                } else {
                    rgba.extend([pixel[2], pixel[1], pixel[0], 255]);
                }
            }
        }
        // Two masks: what stays of the screen, and what is inverted after that.
        CURSOR_TYPE_MONO => {
            let (and, xor) = data.get(..stride * height * 2)?.split_at(stride * height);
            for index in 0..pixels {
                rgba.extend(match (bit(and, index), bit(xor, index)) {
                    (true, false) => [0; 4],
                    (false, true) => [255; 4],
                    // Inverting the screen is not possible here. Black is seen.
                    _ => [0, 0, 0, 255],
                });
            }
        }
        _ => return None,
    }
    Some(CursorShape {
        width: width as u32,
        height: height as u32,
        hot_x: hot_x as u32,
        hot_y: hot_y as u32,
        rgba: rgba.into(),
    })
}

struct SpiceChannel {
    stream: ConsoleStream,
    /// Channel capabilities announced by the server.
    channel_caps: u32,
    ack_window: u32,
    ack_count: u32,
}

#[derive(Clone)]
struct CachedImage {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl SpiceClient {
    pub fn connect(endpoint: &ConsoleEndpoint, password: Option<&str>) -> Result<Self> {
        if endpoint.password_protected && password.unwrap_or("").is_empty() {
            return Err(Error::ConsoleUnavailable(
                "this SPICE console requires a password; enter it to connect".into(),
            ));
        }
        if endpoint.tls_port.filter(|port| *port > 0).is_some()
            && endpoint.port.filter(|port| *port > 0).is_none()
            && endpoint.socket.as_deref().unwrap_or("").is_empty()
        {
            return Err(Error::ConsoleUnavailable(
                "this console is TLS-only; open the external viewer fallback".into(),
            ));
        }
        let password = password.unwrap_or("").to_string();
        let mut main = SpiceChannel::connect(endpoint, 0, CHANNEL_MAIN, 0, &password)?;
        let init = read_main_init(&mut main)?;
        main.write_message(MSGC_MAIN_ATTACH_CHANNELS, &[])?;
        if init.supported_mouse_modes & MOUSE_MODE_CLIENT != 0
            && init.current_mouse_mode != MOUSE_MODE_CLIENT
        {
            main.request_absolute_pointer()?;
        }
        let mut client = Self {
            main,
            display: None,
            inputs: None,
            cursor: None,
            pointer: PointerState::default(),
            frame: ConsoleFrame::new(1024, 768),
            cache: HashMap::new(),
            mouse_mode: init.current_mouse_mode,
            buttons: 0,
            motion: (0, 0),
            pending_motion: 0,
            primary_surface: 0,
            agent: AgentLink::new(init.agent_tokens),
            clipboard: None,
            dirty: false,
            closed: false,
        };
        if init.agent_connected {
            client.start_agent(None)?;
        }
        client.open_channels(endpoint, init.session_id, &password)?;
        client.main.stream.set_nonblocking_poll();
        Ok(client)
    }

    /// Wait for the server's channel list, then link display and inputs.
    fn open_channels(
        &mut self,
        endpoint: &ConsoleEndpoint,
        session_id: u32,
        password: &str,
    ) -> Result<()> {
        let deadline = std::time::Instant::now() + SETUP_TIMEOUT;
        let channels = loop {
            if std::time::Instant::now() >= deadline {
                return Err(Error::ConsoleUnavailable(
                    "the SPICE server did not list its channels".into(),
                ));
            }
            match self.main.read_message(Duration::from_millis(250))? {
                Some((MSG_MAIN_CHANNELS_LIST, body)) => break parse_channels(&body),
                Some((msg_type, body)) => self.handle_main(msg_type, &body)?,
                None => {}
            }
        };
        let find = |kind: u8| {
            channels
                .iter()
                .find(|(channel_type, _)| *channel_type == kind)
                .map(|(_, id)| *id)
        };
        let display_id = find(CHANNEL_DISPLAY).ok_or_else(|| {
            Error::ConsoleUnavailable("the SPICE display channel is not available".into())
        })?;
        let inputs_id = find(CHANNEL_INPUTS).ok_or_else(|| {
            Error::ConsoleUnavailable("the SPICE inputs channel is not available".into())
        })?;
        let mut display =
            SpiceChannel::connect(endpoint, session_id, CHANNEL_DISPLAY, display_id, password)?;
        display.write_message(MSGC_DISPLAY_INIT, &display_init_payload())?;
        if display.channel_caps & DISPLAY_CAP_PREF_COMPRESSION != 0 {
            display.write_message(MSGC_DISPLAY_PREFERRED_COMPRESSION, &[IMAGE_COMPRESSION_OFF])?;
        }
        let inputs =
            SpiceChannel::connect(endpoint, session_id, CHANNEL_INPUTS, inputs_id, password)?;
        display.stream.set_nonblocking_poll();
        inputs.stream.set_nonblocking_poll();
        // Without it the window keeps the pointer of the host.
        self.cursor = find(CHANNEL_CURSOR).and_then(|id| {
            let channel =
                SpiceChannel::connect(endpoint, session_id, CHANNEL_CURSOR, id, password).ok()?;
            channel.stream.set_nonblocking_poll();
            Some(channel)
        });
        self.display = Some(display);
        self.inputs = Some(inputs);
        Ok(())
    }

    /// True once the guest's SPICE agent has answered. An attached agent
    /// channel alone does not prove that anything runs inside the guest.
    pub fn guest_agent_ready(&self) -> bool {
        self.agent.guest_agent_ready()
    }

    pub fn frame(&self) -> &ConsoleFrame {
        &self.frame
    }

    pub fn take_clipboard(&mut self) -> Option<String> {
        self.clipboard.take()
    }

    pub fn poll(&mut self) -> Result<bool> {
        if self.closed {
            return Err(Error::ConsoleUnavailable(
                "the graphical console closed the connection".into(),
            ));
        }
        self.poll_main()?;
        self.poll_display()?;
        self.poll_inputs()?;
        self.poll_cursor();
        let dirty = self.dirty;
        self.dirty = false;
        Ok(dirty)
    }

    pub fn send_input(&mut self, input: &ConsoleInput) -> Result<()> {
        match input {
            ConsoleInput::Key {
                scancode, pressed, ..
            } => {
                // A character without a key of its own cannot be sent.
                if *scancode == 0 {
                    return Ok(());
                }
                let msg = if *pressed {
                    MSGC_INPUTS_KEY_DOWN
                } else {
                    MSGC_INPUTS_KEY_UP
                };
                if let Some(inputs) = self.inputs.as_mut() {
                    inputs.write_message(msg, &key_payload(*scancode, *pressed))?;
                }
                Ok(())
            }
            ConsoleInput::Pointer { x, y, buttons } => self.send_position(*x, *y, *buttons),
            ConsoleInput::Motion { dx, dy, buttons } => self.send_motion(*dx, *dy, *buttons),
            ConsoleInput::Clipboard(text) => {
                self.agent.offer_clipboard(text);
                self.flush_agent()
            }
        }
    }

    /// Whether the guest accepts absolute positions at this moment.
    pub fn absolute_pointer(&self) -> bool {
        self.mouse_mode == MOUSE_MODE_CLIENT
    }

    fn send_position(&mut self, x: u16, y: u16, host_buttons: u8) -> Result<()> {
        // A position means nothing to a guest that only knows movement.
        if self.absolute_pointer() {
            if let Some(inputs) = self.inputs.as_mut() {
                let body = mouse_position_payload(x, y, spice_buttons(host_buttons));
                inputs.write_message(MSGC_INPUTS_MOUSE_POSITION, &body)?;
            }
        }
        self.send_buttons(host_buttons)
    }

    fn send_motion(&mut self, dx: i32, dy: i32, host_buttons: u8) -> Result<()> {
        if !self.absolute_pointer() {
            self.motion.0 += dx;
            self.motion.1 += dy;
            self.flush_motion()?;
        }
        self.send_buttons(host_buttons)
    }

    /// The server takes a few movements at a time. The rest is kept and sent as
    /// one, so nothing is lost.
    fn flush_motion(&mut self) -> Result<()> {
        let (dx, dy) = self.motion;
        if (dx, dy) == (0, 0) || self.pending_motion >= MAX_PENDING_MOTION {
            return Ok(());
        }
        if let Some(inputs) = self.inputs.as_mut() {
            inputs.write_message(
                MSGC_INPUTS_MOUSE_MOTION,
                &mouse_motion_payload(dx, dy, self.buttons),
            )?;
            self.pending_motion += 1;
            self.motion = (0, 0);
        }
        Ok(())
    }

    fn send_buttons(&mut self, host_buttons: u8) -> Result<()> {
        let Some(inputs) = self.inputs.as_mut() else {
            return Ok(());
        };
        let previous = self.buttons;
        self.buttons = spice_buttons(host_buttons);
        for (mask, button) in [(1u16, 1u8), (2, 2), (4, 3)] {
            let was = previous & mask != 0;
            let now = self.buttons & mask != 0;
            if was != now {
                let msg = if now {
                    MSGC_INPUTS_MOUSE_PRESS
                } else {
                    MSGC_INPUTS_MOUSE_RELEASE
                };
                inputs.write_message(msg, &mouse_button_payload(button, self.buttons))?;
            }
        }
        for (mask, button) in [(8u8, 4u8), (16, 5)] {
            if host_buttons & mask != 0 {
                let body = mouse_button_payload(button, self.buttons);
                inputs.write_message(MSGC_INPUTS_MOUSE_PRESS, &body)?;
                inputs.write_message(MSGC_INPUTS_MOUSE_RELEASE, &body)?;
            }
        }
        Ok(())
    }

    /// Ask the guest agent for a new desktop size. The request is held until
    /// the agent announces itself and is never sent to a guest without one.
    pub fn request_desktop_size(&mut self, width: u32, height: u32) -> Result<()> {
        self.agent
            .request_desktop_size(width.clamp(640, 7680), height.clamp(480, 4320));
        self.flush_agent()
    }

    fn start_agent(&mut self, tokens: Option<u32>) -> Result<()> {
        // The server may always send: messages are consumed on every poll.
        self.main
            .write_message(MSGC_MAIN_AGENT_START, &u32::MAX.to_le_bytes())?;
        self.agent.connect(tokens);
        self.flush_agent()
    }

    fn flush_agent(&mut self) -> Result<()> {
        while let Some(chunk) = self.agent.next_chunk() {
            self.main.write_message(MSGC_MAIN_AGENT_DATA, &chunk)?;
        }
        Ok(())
    }

    fn poll_main(&mut self) -> Result<()> {
        while self.main.stream.has_data() {
            if let Some((msg_type, body)) = self.main.read_message(READ_WAIT)? {
                self.handle_main(msg_type, &body)?;
            }
        }
        Ok(())
    }

    fn handle_main(&mut self, msg_type: u16, body: &[u8]) -> Result<()> {
        match msg_type {
            MSG_SET_ACK => self.main.handle_set_ack(body)?,
            MSG_PING => self.main.pong(body)?,
            MSG_MAIN_MOUSE_MODE => {
                if let Some((supported, current)) = parse_mouse_mode(body) {
                    self.mouse_mode = current;
                    self.pending_motion = 0;
                    self.motion = (0, 0);
                    // The server never changes to absolute positions on its
                    // own. It only says when the guest has started to use its
                    // tablet, which is long after a console opened at startup.
                    if supported & MOUSE_MODE_CLIENT != 0 && current != MOUSE_MODE_CLIENT {
                        self.main.request_absolute_pointer()?;
                    }
                }
            }
            MSG_MAIN_AGENT_CONNECTED => self.start_agent(None)?,
            MSG_MAIN_AGENT_CONNECTED_TOKENS if body.len() >= 4 => {
                self.start_agent(Some(u32_le(&body[0..4])))?;
            }
            MSG_MAIN_AGENT_DISCONNECTED => self.agent.disconnect(),
            MSG_MAIN_AGENT_TOKEN if body.len() >= 4 => {
                self.agent.grant(u32_le(&body[0..4]));
                self.flush_agent()?;
            }
            MSG_MAIN_AGENT_DATA => {
                if let Some(text) = self.agent.receive(body) {
                    self.clipboard = Some(text);
                }
                self.flush_agent()?;
            }
            MSG_DISCONNECTING => {
                self.closed = true;
                return Err(Error::ConsoleUnavailable(
                    "the SPICE server disconnected".into(),
                ));
            }
            _ => {}
        }
        Ok(())
    }

    fn poll_display(&mut self) -> Result<()> {
        // Frames are pushed by the server; return regularly so input is sent.
        let deadline = std::time::Instant::now() + DISPLAY_BUDGET;
        while std::time::Instant::now() < deadline {
            let message = {
                let Some(display) = self.display.as_mut() else {
                    return Ok(());
                };
                if !display.stream.has_data() {
                    break;
                }
                display.read_message(READ_WAIT)?
            };
            let Some((msg_type, body)) = message else {
                break;
            };
            match msg_type {
                MSG_SET_ACK => {
                    if let Some(display) = self.display.as_mut() {
                        display.handle_set_ack(&body)?;
                    }
                }
                MSG_PING => {
                    if let Some(display) = self.display.as_mut() {
                        display.pong(&body)?;
                    }
                }
                MSG_DISPLAY_MODE if body.len() >= 8 => {
                    self.resize_frame(u32_le(&body[0..4]), u32_le(&body[4..8]))?;
                }
                MSG_DISPLAY_SURFACE_CREATE if body.len() >= 20 => {
                    if u32_le(&body[16..20]) & SURFACE_FLAG_PRIMARY != 0 {
                        self.primary_surface = u32_le(&body[0..4]);
                        self.resize_frame(u32_le(&body[4..8]), u32_le(&body[8..12]))?;
                    }
                }
                MSG_DISPLAY_INVAL_LIST => {
                    for id in parse_inval_pixmaps(&body) {
                        self.cache.remove(&id);
                    }
                }
                MSG_DISPLAY_INVAL_ALL_PIXMAPS => self.cache.clear(),
                MSG_DISPLAY_COPY_BITS => self.copy_bits(&body),
                MSG_DISPLAY_DRAW_FILL => self.draw_fill(&body),
                MSG_DISPLAY_DRAW_BLACKNESS => self.draw_solid(&body, [0; 3]),
                MSG_DISPLAY_DRAW_WHITENESS => self.draw_solid(&body, [255; 3]),
                MSG_DISPLAY_DRAW_COPY => self.draw_copy(&body),
                MSG_DISCONNECTING => {
                    self.closed = true;
                    return Err(Error::ConsoleUnavailable(
                        "the SPICE display channel disconnected".into(),
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn poll_inputs(&mut self) -> Result<()> {
        let Some(inputs) = self.inputs.as_mut() else {
            return Ok(());
        };
        let mut acknowledged = false;
        while inputs.stream.has_data() {
            let Some((msg_type, body)) = inputs.read_message(READ_WAIT)? else {
                break;
            };
            match msg_type {
                MSG_SET_ACK => inputs.handle_set_ack(&body)?,
                MSG_PING => inputs.pong(&body)?,
                MSG_INPUTS_MOUSE_MOTION_ACK => {
                    self.pending_motion = self.pending_motion.saturating_sub(MOTION_ACK_BUNCH);
                    acknowledged = true;
                }
                MSG_DISCONNECTING => {
                    self.closed = true;
                    return Err(Error::ConsoleUnavailable(
                        "the SPICE inputs channel disconnected".into(),
                    ));
                }
                _ => {}
            }
        }
        if acknowledged {
            self.flush_motion()?;
        }
        Ok(())
    }

    /// The picture and the input work without this channel.
    fn poll_cursor(&mut self) {
        if self.read_cursor().is_err() {
            self.cursor = None;
            self.pointer.changes += 1;
        }
    }

    fn read_cursor(&mut self) -> Result<()> {
        let Some(cursor) = self.cursor.as_mut() else {
            return Ok(());
        };
        while cursor.stream.has_data() {
            let Some((msg_type, body)) = cursor.read_message(READ_WAIT)? else {
                break;
            };
            match msg_type {
                MSG_SET_ACK => cursor.handle_set_ack(&body)?,
                MSG_PING => cursor.pong(&body)?,
                _ => self.pointer.handle(msg_type, &body),
            }
        }
        Ok(())
    }

    pub fn cursor(&self) -> (u64, GuestCursor) {
        let cursor = if self.cursor.is_none() {
            GuestCursor::Unknown
        } else {
            self.pointer.cursor()
        };
        (self.pointer.changes, cursor)
    }

    /// Where the guest has its pointer. Only useful for relative movement, as
    /// otherwise the host decides.
    pub fn cursor_position(&self) -> Option<(i32, i32)> {
        (!self.absolute_pointer()).then_some(self.pointer.position)
    }

    pub fn files(&self) -> Vec<BorrowedFd<'_>> {
        [&self.display, &self.inputs, &self.cursor]
            .into_iter()
            .flatten()
            .chain([&self.main])
            .map(|channel| channel.stream.as_fd())
            .collect()
    }

    fn resize_frame(&mut self, width: u32, height: u32) -> Result<()> {
        if width > MAX_SURFACE_SIDE || height > MAX_SURFACE_SIDE {
            return Err(Error::ConsoleUnavailable(
                "the SPICE server announced an unsupported display size".into(),
            ));
        }
        self.frame.resize(width.max(1), height.max(1));
        self.dirty = true;
        Ok(())
    }

    /// Decode the common draw header. Off-screen surfaces are not rendered.
    fn primary_draw(&self, body: &[u8]) -> Option<DrawBase> {
        DrawBase::parse(body).filter(|base| base.surface == self.primary_surface)
    }

    fn draw_copy(&mut self, body: &[u8]) {
        let Some(base) = DrawBase::parse(body) else {
            return;
        };
        let (Some(offset), Some(area)) = (
            read_u32(body, base.len).map(|offset| offset as usize),
            Rect::parse(body, base.len + 4),
        ) else {
            return;
        };
        let Some(image) = decode_image(body, offset, &self.cache) else {
            return;
        };
        if base.surface == self.primary_surface {
            for target in base.regions() {
                blit_image(&mut self.frame, &base.area, &target, &area, &image.pixels);
            }
            self.dirty = true;
        }
        if image.cache {
            self.cache.insert(image.id, image.pixels);
        }
    }

    fn draw_fill(&mut self, body: &[u8]) {
        let Some(base) = DrawBase::parse(body) else {
            return;
        };
        if body.get(base.len) != Some(&BRUSH_TYPE_SOLID) {
            return;
        }
        if let Some(color) = read_u32(body, base.len + 1) {
            let [b, g, r, _] = color.to_le_bytes();
            self.draw_solid(body, [r, g, b]);
        }
    }

    fn draw_solid(&mut self, body: &[u8], color: [u8; 3]) {
        if let Some(base) = self.primary_draw(body) {
            for target in base.regions() {
                fill_rect(&mut self.frame, &target, color);
            }
            self.dirty = true;
        }
    }

    fn copy_bits(&mut self, body: &[u8]) {
        let Some(base) = self.primary_draw(body) else {
            return;
        };
        let (Some(src_x), Some(src_y)) = (read_i32(body, base.len), read_i32(body, base.len + 4))
        else {
            return;
        };
        // Copy from one snapshot so clipped regions cannot read moved pixels.
        let source = self.frame.clone();
        for target in base.regions() {
            copy_bits_rect(&mut self.frame, &source, &base.area, &target, src_x, src_y);
        }
        self.dirty = true;
    }
}

impl SpiceChannel {
    fn connect(
        endpoint: &ConsoleEndpoint,
        connection_id: u32,
        channel_type: u8,
        channel_id: u8,
        password: &str,
    ) -> Result<Self> {
        let mut stream = ConsoleStream::connect(endpoint)?;
        set_timeouts(&stream, Duration::from_millis(250), Duration::from_secs(5));
        let channel_caps = spice_link(
            &mut stream,
            connection_id,
            channel_type,
            channel_id,
            password,
        )?;
        Ok(Self {
            stream,
            channel_caps,
            ack_window: 0,
            ack_count: 0,
        })
    }

    /// Read one message, or `None` when nothing arrives within `wait`.
    ///
    /// Only the first byte may time out. Once a message has started, the rest
    /// must arrive, otherwise the next read would begin mid-message.
    fn read_message(&mut self, wait: Duration) -> Result<Option<(u16, Vec<u8>)>> {
        let mut header = [0u8; 6];
        match read_exact_deadline(&mut self.stream, &mut header[..1], wait) {
            Ok(()) => {}
            Err(Error::Interrupted(_)) => return Ok(None),
            Err(error) => return Err(error),
        }
        self.read_rest(&mut header[1..])?;
        let msg_type = u16::from_le_bytes([header[0], header[1]]);
        let size = u32_le(&header[2..6]) as usize;
        if size > MAX_MESSAGE_BYTES {
            return Err(Error::ConsoleUnavailable(
                "SPICE message is too large".into(),
            ));
        }
        let mut body = vec![0u8; size];
        self.read_rest(&mut body)?;
        self.note_received()?;
        Ok(Some((msg_type, body)))
    }

    fn read_rest(&mut self, buf: &mut [u8]) -> Result<()> {
        read_exact_deadline(&mut self.stream, buf, Duration::from_secs(5)).map_err(|error| {
            match error {
                Error::Interrupted(_) => {
                    Error::ConsoleUnavailable("the SPICE server stopped mid-message".into())
                }
                other => other,
            }
        })
    }

    fn request_absolute_pointer(&mut self) -> Result<()> {
        // `mouse_mode` is a 16-bit flags field in client messages.
        self.write_message(
            MSGC_MAIN_MOUSE_MODE_REQUEST,
            &(MOUSE_MODE_CLIENT as u16).to_le_bytes(),
        )
    }

    fn write_message(&mut self, msg_type: u16, body: &[u8]) -> Result<()> {
        let mut packet = Vec::with_capacity(6 + body.len());
        packet.extend_from_slice(&msg_type.to_le_bytes());
        packet.extend_from_slice(&(body.len() as u32).to_le_bytes());
        packet.extend_from_slice(body);
        write_all(&mut self.stream, &packet)
    }

    fn handle_set_ack(&mut self, body: &[u8]) -> Result<()> {
        if body.len() < 8 {
            return Ok(());
        }
        let generation = &body[0..4];
        self.ack_window = u32_le(&body[4..8]);
        self.ack_count = 0;
        self.write_message(MSGC_ACK_SYNC, generation)
    }

    fn note_received(&mut self) -> Result<()> {
        if self.ack_window == 0 {
            return Ok(());
        }
        self.ack_count += 1;
        if self.ack_count >= self.ack_window {
            self.ack_count = 0;
            self.write_message(MSGC_ACK, &[])?;
        }
        Ok(())
    }

    fn pong(&mut self, body: &[u8]) -> Result<()> {
        // The reply is `id` and `timestamp` only. Pings may carry padding.
        match body.get(..12) {
            Some(reply) => self.write_message(MSGC_PONG, reply),
            None => Ok(()),
        }
    }
}

/// Encode `SpiceLinkHeader` + `SpiceLinkMess` + one word per capability set.
fn link_message(connection_id: u32, channel_type: u8, channel_id: u8) -> Vec<u8> {
    let common = CAP_AUTH_SELECTION | CAP_AUTH_SPICE | CAP_MINI_HEADER;
    let channel_caps = match channel_type {
        CHANNEL_MAIN => MAIN_CAP_AGENT_CONNECTED_TOKENS,
        CHANNEL_DISPLAY => DISPLAY_CAP_PREF_COMPRESSION,
        _ => 0,
    };
    let mut body = Vec::with_capacity(LINK_MESS_BYTES + 8);
    body.extend_from_slice(&connection_id.to_le_bytes());
    body.push(channel_type);
    body.push(channel_id);
    body.extend_from_slice(&1u32.to_le_bytes());
    body.extend_from_slice(&1u32.to_le_bytes());
    body.extend_from_slice(&(LINK_MESS_BYTES as u32).to_le_bytes());
    body.extend_from_slice(&common.to_le_bytes());
    body.extend_from_slice(&channel_caps.to_le_bytes());
    let mut packet = Vec::with_capacity(16 + body.len());
    packet.extend_from_slice(&MAGIC.to_le_bytes());
    packet.extend_from_slice(&MAJOR.to_le_bytes());
    packet.extend_from_slice(&MINOR.to_le_bytes());
    packet.extend_from_slice(&(body.len() as u32).to_le_bytes());
    packet.extend_from_slice(&body);
    packet
}

/// Link and authenticate one channel. Returns the server's channel
/// capabilities.
fn spice_link(
    stream: &mut ConsoleStream,
    connection_id: u32,
    channel_type: u8,
    channel_id: u8,
    password: &str,
) -> Result<u32> {
    let packet = link_message(connection_id, channel_type, channel_id);
    write_all(stream, &packet)?;

    let mut header = [0u8; 16];
    read_exact_deadline(stream, &mut header, Duration::from_secs(5))?;
    if u32::from_le_bytes(header[0..4].try_into().unwrap()) != MAGIC {
        return Err(Error::ConsoleUnavailable(
            "the SPICE server sent an invalid link reply".into(),
        ));
    }
    let size = u32::from_le_bytes(header[12..16].try_into().unwrap()) as usize;
    if !(4..=MAX_LINK_REPLY_BYTES).contains(&size) {
        return Err(Error::ConsoleUnavailable(
            "the SPICE server sent an invalid link reply".into(),
        ));
    }
    let mut reply = vec![0u8; size];
    read_exact_deadline(stream, &mut reply, Duration::from_secs(5))?;
    // A refusal carries only the error code.
    let error = u32_le(&reply[0..4]);
    if error != LINK_ERR_OK {
        return Err(link_result_error(error, channel_type));
    }
    if reply.len() < LINK_REPLY_BYTES {
        return Err(Error::ConsoleUnavailable(
            "the SPICE link reply was truncated".into(),
        ));
    }
    let common_count = u32_le(&reply[166..170]) as usize;
    let channel_count = u32_le(&reply[170..174]) as usize;
    let caps_offset = u32_le(&reply[174..178]) as usize;
    let channel_caps = if channel_count > 0 {
        common_count
            .checked_mul(4)
            .and_then(|common| common.checked_add(caps_offset))
            .and_then(|offset| read_u32(&reply, offset))
            .unwrap_or(0)
    } else {
        0
    };
    write_all(stream, &AUTH_SPICE.to_le_bytes())?;
    let ticket = encrypt_ticket(&reply[4..166], password)?;
    write_all(stream, &ticket)?;
    let mut result = [0u8; 4];
    read_exact_deadline(stream, &mut result, Duration::from_secs(5))?;
    let result = u32_le(&result);
    if result != LINK_ERR_OK {
        return Err(link_result_error(result, channel_type));
    }
    Ok(channel_caps)
}

/// Explain a non-zero `SpiceLinkErr`. Only `PERMISSION_DENIED` is an
/// authentication failure; the others describe the session or channel.
fn link_result_error(code: u32, channel_type: u8) -> Error {
    let channel = match channel_type {
        CHANNEL_MAIN => "main",
        CHANNEL_DISPLAY => "display",
        CHANNEL_INPUTS => "inputs",
        _ => "requested",
    };
    Error::ConsoleUnavailable(match code {
        LINK_ERR_NEED_SECURED => {
            format!("the SPICE {channel} channel requires TLS; open the external viewer fallback")
        }
        LINK_ERR_PERMISSION_DENIED => {
            "SPICE authentication failed: the server rejected the ticket".into()
        }
        LINK_ERR_BAD_CONNECTION_ID => format!(
            "the SPICE server no longer recognizes this session while opening the {channel} channel"
        ),
        LINK_ERR_CHANNEL_NOT_AVAILABLE => {
            format!("the SPICE {channel} channel is not available")
        }
        _ => format!("the SPICE server refused the {channel} channel with code {code}"),
    })
}

fn encrypt_ticket(pubkey: &[u8], password: &str) -> Result<Vec<u8>> {
    let key = RsaPublicKey::from_public_key_der(pubkey).map_err(|err| {
        Error::ConsoleUnavailable(format!("SPICE public key could not be read: {err}"))
    })?;
    let mut secret = password.as_bytes().to_vec();
    secret.push(0);
    key.encrypt(&mut OsRng, Oaep::new::<Sha1>(), &secret)
        .map_err(|err| Error::ConsoleUnavailable(format!("SPICE ticket encryption failed: {err}")))
}

/// Fields of `SpiceMsgMainInit` used by the client.
#[derive(Debug, PartialEq, Eq)]
struct MainInit {
    session_id: u32,
    supported_mouse_modes: u32,
    current_mouse_mode: u32,
    agent_connected: bool,
    agent_tokens: u32,
}

impl MainInit {
    /// Layout: session id, display channels hint, supported mouse modes,
    /// current mouse mode, agent connected, agent tokens, multimedia time,
    /// RAM hint. Every field is 32 bits.
    fn parse(body: &[u8]) -> Option<Self> {
        if body.len() < 32 {
            return None;
        }
        Some(Self {
            session_id: read_u32(body, 0)?,
            supported_mouse_modes: read_u32(body, 8)?,
            current_mouse_mode: read_u32(body, 12)?,
            agent_connected: read_u32(body, 16)? != 0,
            agent_tokens: read_u32(body, 20)?,
        })
    }
}

fn read_main_init(main: &mut SpiceChannel) -> Result<MainInit> {
    let deadline = std::time::Instant::now() + SETUP_TIMEOUT;
    while std::time::Instant::now() < deadline {
        let Some((msg_type, body)) = main.read_message(Duration::from_millis(250))? else {
            continue;
        };
        match msg_type {
            MSG_SET_ACK => main.handle_set_ack(&body)?,
            MSG_PING => main.pong(&body)?,
            MSG_MAIN_INIT => {
                return MainInit::parse(&body).ok_or_else(|| {
                    Error::ConsoleUnavailable("SPICE main init message was truncated".into())
                });
            }
            MSG_DISCONNECTING => {
                return Err(Error::ConsoleUnavailable(
                    "the SPICE server disconnected during setup".into(),
                ));
            }
            _ => {}
        }
    }
    Err(Error::ConsoleUnavailable(
        "SPICE main channel did not initialize".into(),
    ))
}

/// `(channel type, channel id)` pairs from the server's channel list.
fn parse_channels(body: &[u8]) -> Vec<(u8, u8)> {
    let count = read_u32(body, 0).unwrap_or(0) as usize;
    body.get(4..)
        .unwrap_or_default()
        .as_chunks::<2>()
        .0
        .iter()
        .take(count)
        .map(|entry| (entry[0], entry[1]))
        .collect()
}

/// Modes from `MOUSE_MODE`: two 16-bit fields, supported then current.
fn parse_mouse_mode(body: &[u8]) -> Option<(u32, u32)> {
    let field = |at: usize| {
        let bytes = body.get(at..at + 2)?;
        Some(u32::from(u16::from_le_bytes([bytes[0], bytes[1]])))
    };
    Some((field(0)?, field(2)?))
}

fn parse_inval_pixmaps(body: &[u8]) -> Vec<u64> {
    let Some(count) = body.get(..2) else {
        return Vec::new();
    };
    let count = u16::from_le_bytes([count[0], count[1]]) as usize;
    body[2..]
        .as_chunks::<9>()
        .0
        .iter()
        .take(count)
        .filter(|entry| entry[0] == RES_TYPE_PIXMAP)
        .map(|entry| u64_le(&entry[1..9]))
        .collect()
}

/// `pixmap_cache_id: u8, pixmap_cache_size: i64, glz_dictionary_id: u8,
/// glz_dictionary_window_size: i32`.
fn display_init_payload() -> Vec<u8> {
    let mut body = Vec::with_capacity(14);
    body.push(1);
    body.extend_from_slice(&PIXMAP_CACHE_PIXELS.to_le_bytes());
    body.push(0);
    body.extend_from_slice(&0i32.to_le_bytes());
    body
}

/// PC scancode bytes. The server forwards them unchanged, so releases must
/// carry the break bit themselves.
fn key_payload(scancode: u32, pressed: bool) -> [u8; 4] {
    let mut key = (scancode & 0x7f) as u8;
    if !pressed {
        key |= 0x80;
    }
    if scancode > 0xff {
        [0xe0, key, 0, 0]
    } else {
        [key, 0, 0, 0]
    }
}

fn mouse_position_payload(x: u16, y: u16, buttons: u16) -> Vec<u8> {
    let mut body = Vec::with_capacity(11);
    body.extend_from_slice(&u32::from(x).to_le_bytes());
    body.extend_from_slice(&u32::from(y).to_le_bytes());
    body.extend_from_slice(&buttons.to_le_bytes());
    body.push(0);
    body
}

fn mouse_motion_payload(dx: i32, dy: i32, buttons: u16) -> Vec<u8> {
    let mut body = Vec::with_capacity(10);
    body.extend_from_slice(&dx.to_le_bytes());
    body.extend_from_slice(&dy.to_le_bytes());
    body.extend_from_slice(&buttons.to_le_bytes());
    body
}

fn mouse_button_payload(button: u8, buttons: u16) -> [u8; 3] {
    let [low, high] = buttons.to_le_bytes();
    [button, low, high]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Rect {
    /// Wire order is top, left, bottom, right.
    fn parse(body: &[u8], offset: usize) -> Option<Self> {
        Some(Self {
            top: read_i32(body, offset)?,
            left: read_i32(body, offset + 4)?,
            bottom: read_i32(body, offset + 8)?,
            right: read_i32(body, offset + 12)?,
        })
    }

    fn intersect(&self, other: &Self) -> Self {
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }
}

/// `SpiceMsgDisplayBase`: surface, box, and an inline clip description.
struct DrawBase {
    surface: u32,
    area: Rect,
    clip: Option<Vec<Rect>>,
    /// Encoded size; operation data starts here.
    len: usize,
}

impl DrawBase {
    fn parse(body: &[u8]) -> Option<Self> {
        let surface = read_u32(body, 0)?;
        let area = Rect::parse(body, 4)?;
        let mut len = 21;
        let clip = if *body.get(20)? == CLIP_TYPE_RECTS {
            let count = read_u32(body, len)? as usize;
            len += 4;
            if count > body.len() / 16 {
                return None;
            }
            let rects = (0..count)
                .map(|index| Rect::parse(body, len + index * 16))
                .collect::<Option<Vec<_>>>()?;
            len += count * 16;
            Some(rects)
        } else {
            None
        };
        Some(Self {
            surface,
            area,
            clip,
            len,
        })
    }

    fn regions(&self) -> Vec<Rect> {
        match &self.clip {
            Some(rects) => rects
                .iter()
                .map(|rect| rect.intersect(&self.area))
                .collect(),
            None => vec![self.area],
        }
    }
}

struct DecodedImage {
    id: u64,
    cache: bool,
    pixels: CachedImage,
}

fn decode_image(
    body: &[u8],
    offset: usize,
    cache: &HashMap<u64, CachedImage>,
) -> Option<DecodedImage> {
    if offset == 0 {
        return None;
    }
    let image = body.get(offset..)?;
    let id = u64_le(image.get(..8)?);
    let kind = *image.get(8)?;
    let flags = *image.get(9)?;
    if matches!(kind, IMAGE_TYPE_FROM_CACHE | IMAGE_TYPE_FROM_CACHE_LOSSLESS) {
        return cache.get(&id).map(|cached| DecodedImage {
            id,
            cache: false,
            pixels: cached.clone(),
        });
    }
    if kind != IMAGE_TYPE_BITMAP {
        return None;
    }
    Some(DecodedImage {
        id,
        cache: flags & (IMAGE_FLAG_CACHE_ME | IMAGE_FLAG_CACHE_REPLACE_ME) != 0,
        pixels: decode_bitmap(image.get(18..)?)?,
    })
}

/// Decode `BitmapData`: format, flags, width, height, stride, a palette
/// reference, then the pixel rows inline.
fn decode_bitmap(bitmap: &[u8]) -> Option<CachedImage> {
    let format = *bitmap.first()?;
    let flags = *bitmap.get(1)?;
    let width = read_u32(bitmap, 2)?;
    let height = read_u32(bitmap, 6)?;
    let stride = read_u32(bitmap, 10)? as usize;
    let palette_bytes = if flags & BITMAP_PAL_FROM_CACHE != 0 {
        8
    } else {
        4
    };
    let data = bitmap.get(14 + palette_bytes..)?;
    let pixel_bytes = match format {
        6 => 2,     // 16-bit 0555
        7 => 3,     // 24-bit BGR
        8 | 9 => 4, // 32-bit BGRX / BGRA
        _ => return None,
    };
    let row_bytes = (width as usize).checked_mul(pixel_bytes)?;
    if width == 0 || height == 0 || stride < row_bytes {
        return None;
    }
    // Every row must be present before allocating the decoded image.
    if data.len()
        < stride
            .checked_mul(height as usize - 1)?
            .checked_add(row_bytes)?
    {
        return None;
    }
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for row in 0..height as usize {
        let source = if flags & BITMAP_TOP_DOWN != 0 {
            row
        } else {
            height as usize - 1 - row
        };
        for pixel in data[source * stride..][..row_bytes].chunks_exact(pixel_bytes) {
            let [r, g, b] = if pixel_bytes == 2 {
                let value = u16::from_le_bytes([pixel[0], pixel[1]]);
                let widen = |shift: u16| {
                    let channel = ((value >> shift) & 0x1f) as u8;
                    (channel << 3) | (channel >> 2)
                };
                [widen(10), widen(5), widen(0)]
            } else {
                [pixel[2], pixel[1], pixel[0]]
            };
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    Some(CachedImage {
        width,
        height,
        rgba,
    })
}

/// Draw the part of `image` selected by `source` into `target`, a clipped
/// region of `area`. Scaled copies are drawn unscaled.
fn blit_image(
    frame: &mut ConsoleFrame,
    area: &Rect,
    target: &Rect,
    source: &Rect,
    image: &CachedImage,
) {
    for y in target.top.max(0)..target.bottom.min(frame.height as i32) {
        for x in target.left.max(0)..target.right.min(frame.width as i32) {
            let sx = i64::from(source.left) + i64::from(x) - i64::from(area.left);
            let sy = i64::from(source.top) + i64::from(y) - i64::from(area.top);
            if sx < 0 || sy < 0 || sx >= i64::from(image.width) || sy >= i64::from(image.height) {
                continue;
            }
            let src = (sy as usize * image.width as usize + sx as usize) * 4;
            let pixel = &image.rgba[src..src + 3];
            put_pixel(frame, x as u32, y as u32, pixel[0], pixel[1], pixel[2]);
        }
    }
    frame.generation = frame.generation.wrapping_add(1);
}

fn fill_rect(frame: &mut ConsoleFrame, target: &Rect, [r, g, b]: [u8; 3]) {
    for y in target.top.max(0)..target.bottom.min(frame.height as i32) {
        for x in target.left.max(0)..target.right.min(frame.width as i32) {
            put_pixel(frame, x as u32, y as u32, r, g, b);
        }
    }
    frame.generation = frame.generation.wrapping_add(1);
}

fn copy_bits_rect(
    frame: &mut ConsoleFrame,
    source: &ConsoleFrame,
    area: &Rect,
    target: &Rect,
    src_x: i32,
    src_y: i32,
) {
    for y in target.top.max(0)..target.bottom.min(frame.height as i32) {
        for x in target.left.max(0)..target.right.min(frame.width as i32) {
            let sx = i64::from(src_x) + i64::from(x) - i64::from(area.left);
            let sy = i64::from(src_y) + i64::from(y) - i64::from(area.top);
            if sx < 0 || sy < 0 || sx >= i64::from(source.width) || sy >= i64::from(source.height) {
                continue;
            }
            let src = (sy as usize * source.width as usize + sx as usize) * 4;
            let pixel = &source.rgba[src..src + 3];
            put_pixel(frame, x as u32, y as u32, pixel[0], pixel[1], pixel[2]);
        }
    }
    frame.generation = frame.generation.wrapping_add(1);
}

fn put_pixel(frame: &mut ConsoleFrame, x: u32, y: u32, r: u8, g: u8, b: u8) {
    if x >= frame.width || y >= frame.height {
        return;
    }
    let index = ((y * frame.width + x) * 4) as usize;
    if index + 3 >= frame.rgba.len() {
        return;
    }
    frame.rgba[index] = r;
    frame.rgba[index + 1] = g;
    frame.rgba[index + 2] = b;
    frame.rgba[index + 3] = 255;
}

/// Left, middle, and right have the same bits in SPICE and in `ConsoleInput`.
/// The wheel is sent as presses of its own.
fn spice_buttons(mask: u8) -> u16 {
    u16::from(mask & 7)
}

fn u32_le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().unwrap_or([0; 4]))
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    Some(u16::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    Some(u32::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn read_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    read_u32(bytes, offset).map(|value| value as i32)
}

fn u64_le(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().unwrap_or([0; 8]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::vm::console::ConsoleProtocol;

    #[test]
    fn password_protected_spice_is_refused_without_secrets() {
        let endpoint = ConsoleEndpoint {
            protocol: ConsoleProtocol::Spice,
            host: Some("127.0.0.1".into()),
            port: Some(1),
            tls_port: None,
            socket: None,
            password_protected: true,
        };
        let error = SpiceClient::connect(&endpoint, None)
            .err()
            .expect("password-protected SPICE must be refused");
        let message = error.to_string();
        assert!(message.contains("password"));
        assert!(!message.contains("secret"));
    }

    #[test]
    fn tls_only_spice_falls_back() {
        let endpoint = ConsoleEndpoint {
            protocol: ConsoleProtocol::Spice,
            host: Some("127.0.0.1".into()),
            port: None,
            tls_port: Some(5901),
            socket: None,
            password_protected: false,
        };
        let error = SpiceClient::connect(&endpoint, None)
            .err()
            .expect("TLS-only SPICE must fall back");
        assert!(error.to_string().contains("TLS-only"));
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    #[test]
    fn link_message_matches_the_wire_layout() {
        let packet = link_message(0x0403_0201, CHANNEL_DISPLAY, 7);
        assert_eq!(&packet[0..4], b"REDQ");
        assert_eq!(&packet[4..16], words(&[2, 2, 26]));
        assert_eq!(&packet[16..22], &[1, 2, 3, 4, CHANNEL_DISPLAY, 7]);
        assert_eq!(&packet[22..], words(&[1, 1, 18, 0b1011, 1 << 6]));
    }

    #[test]
    fn main_init_fields_are_read_from_their_own_offsets() {
        let init = MainInit::parse(&words(&[9, 1, 3, 1, 0, 10, 77, 0])).unwrap();
        assert_eq!(
            init,
            MainInit {
                session_id: 9,
                supported_mouse_modes: 3,
                current_mouse_mode: 1,
                agent_connected: false,
                agent_tokens: 10,
            }
        );
        assert!(MainInit::parse(&[0; 31]).is_none());
    }

    #[test]
    fn only_permission_denied_is_reported_as_authentication_failure() {
        let denied = link_result_error(LINK_ERR_PERMISSION_DENIED, CHANNEL_MAIN).to_string();
        assert!(denied.contains("authentication failed"));
        for code in [1, LINK_ERR_NEED_SECURED, LINK_ERR_BAD_CONNECTION_ID, 9] {
            let message = link_result_error(code, CHANNEL_DISPLAY).to_string();
            assert!(!message.contains("authentication"), "{message}");
        }
    }

    #[test]
    fn input_payloads_match_the_wire_layout() {
        assert_eq!(key_payload(0x1c, true), [0x1c, 0, 0, 0]);
        assert_eq!(key_payload(0x1c, false), [0x9c, 0, 0, 0]);
        assert_eq!(key_payload(0xe048, true), [0xe0, 0x48, 0, 0]);
        assert_eq!(key_payload(0xe048, false), [0xe0, 0xc8, 0, 0]);
        // F1 to F12 are single bytes.
        for scancode in (0x3b..=0x44).chain(0x57..=0x58) {
            let code = scancode as u8;
            assert_eq!(key_payload(scancode, true), [code, 0, 0, 0]);
            assert_eq!(key_payload(scancode, false), [code | 0x80, 0, 0, 0]);
        }
        assert_eq!(
            mouse_position_payload(258, 3, 4),
            [2, 1, 0, 0, 3, 0, 0, 0, 4, 0, 0]
        );
        assert_eq!(mouse_motion_payload(-1, 2, 1).len(), 10);
        assert_eq!(mouse_button_payload(3, 4), [3, 4, 0]);
        assert_eq!(display_init_payload().len(), 14);
        assert_eq!(
            parse_mouse_mode(&[3, 0, 2, 0]),
            Some((3, MOUSE_MODE_CLIENT))
        );
    }

    #[test]
    fn inline_bitmap_is_drawn_through_clip_and_source_area() {
        // surface 0, box top=1 left=1 bottom=3 right=3, two clip rectangles
        let mut body = words(&[0, 1, 1, 3, 3]);
        body.push(CLIP_TYPE_RECTS);
        body.extend(words(&[2, 1, 1, 2, 2, 2, 2, 9, 9]));
        let image_offset = body.len() + 4 + 16 + 2 + 1 + 13;
        body.extend(words(&[image_offset as u32]));
        body.extend(words(&[0, 1, 2, 3])); // source area starts at x=1
        body.resize(image_offset, 0);
        body.extend_from_slice(&5u64.to_le_bytes());
        body.extend_from_slice(&[IMAGE_TYPE_BITMAP, IMAGE_FLAG_CACHE_ME]);
        body.extend(words(&[3, 2]));
        body.extend_from_slice(&[8, BITMAP_TOP_DOWN]);
        body.extend(words(&[3, 2, 12, 0]));
        for pixel in 0..6u8 {
            body.extend_from_slice(&[pixel, 10 + pixel, 20 + pixel, 0]);
        }

        let base = DrawBase::parse(&body).unwrap();
        let image = decode_image(&body, image_offset, &HashMap::new()).unwrap();
        assert!(image.cache);
        let source = Rect::parse(&body, base.len + 4).unwrap();
        let mut frame = ConsoleFrame::new(4, 4);
        for target in base.regions() {
            blit_image(&mut frame, &base.area, &target, &source, &image.pixels);
        }
        let pixel = |x: usize, y: usize| frame.rgba[(y * 4 + x) * 4..][..3].to_vec();
        assert_eq!(pixel(1, 1), [21, 11, 1]); // source (1, 0)
        assert_eq!(pixel(2, 2), [25, 15, 5]); // source (2, 1)
        assert_eq!(pixel(2, 1), [0, 0, 0]); // clipped out
        assert_eq!(pixel(1, 2), [0, 0, 0]);
    }

    #[test]
    fn malformed_bitmaps_are_ignored_without_large_allocations() {
        let mut bitmap = vec![8, BITMAP_TOP_DOWN];
        bitmap.extend(words(&[u32::MAX, u32::MAX, u32::MAX, 0]));
        assert!(decode_bitmap(&bitmap).is_none());
        assert!(DrawBase::parse(&[0; 12]).is_none());
        let mut body = vec![0u8; 20];
        body.push(CLIP_TYPE_RECTS);
        body.extend(words(&[u32::MAX]));
        assert!(DrawBase::parse(&body).is_none());
    }

    /// Minimal server: real link, ticket, and channel setup for three channels.
    /// Returns the decrypted passwords and the main-channel message types.
    fn serve_spice(listener: std::net::TcpListener, agent: bool) -> (Vec<String>, Vec<u16>) {
        use rsa::pkcs8::EncodePublicKey;
        use std::io::{Read, Write};

        let key = rsa::RsaPrivateKey::new(&mut OsRng, 1024).unwrap();
        let public = key.to_public_key().to_public_key_der().unwrap();
        assert_eq!(public.as_bytes().len(), 162);
        let mut passwords = Vec::new();
        let mut link = |connection: u32| {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 42];
            stream.read_exact(&mut request).unwrap();
            assert_eq!(u32_le(&request[16..20]), connection);
            let mut reply = words(&[0]);
            reply.extend_from_slice(public.as_bytes());
            reply.extend(words(&[1, 1, 178, 0b1011, 0]));
            stream.write_all(b"REDQ").unwrap();
            stream
                .write_all(&words(&[2, 2, reply.len() as u32]))
                .unwrap();
            stream.write_all(&reply).unwrap();
            let mut ticket = [0u8; 132];
            stream.read_exact(&mut ticket).unwrap();
            assert_eq!(u32_le(&ticket[0..4]), AUTH_SPICE);
            let secret = key.decrypt(Oaep::new::<Sha1>(), &ticket[4..]).unwrap();
            let secret = secret.strip_suffix(&[0]).unwrap();
            passwords.push(String::from_utf8(secret.to_vec()).unwrap());
            stream.write_all(&words(&[0])).unwrap();
            stream
        };
        let send = |stream: &mut std::net::TcpStream, kind: u16, body: &[u8]| {
            stream.write_all(&kind.to_le_bytes()).unwrap();
            stream.write_all(&words(&[body.len() as u32])).unwrap();
            stream.write_all(body).unwrap();
        };

        let mut main = link(0);
        send(
            &mut main,
            MSG_MAIN_INIT,
            &words(&[42, 1, 1, 1, u32::from(agent), 10, 0, 0]),
        );
        send(
            &mut main,
            MSG_MAIN_CHANNELS_LIST,
            &[2, 0, 0, 0, CHANNEL_DISPLAY, 0, CHANNEL_INPUTS, 0],
        );
        let display = link(42);
        let inputs = link(42);
        main.set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let mut received = Vec::new();
        let mut header = [0u8; 6];
        while main.read_exact(&mut header).is_ok() {
            let mut body = vec![0; u32_le(&header[2..6]) as usize];
            main.read_exact(&mut body).unwrap();
            received.push(u16::from_le_bytes([header[0], header[1]]));
        }
        drop((display, inputs));
        (passwords, received)
    }

    #[test]
    fn agent_messages_are_sent_only_when_the_server_reports_an_agent() {
        for agent in [false, true] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || serve_spice(listener, agent));
            let endpoint = ConsoleEndpoint {
                protocol: ConsoleProtocol::Spice,
                host: Some("127.0.0.1".into()),
                port: Some(port),
                tls_port: None,
                socket: None,
                password_protected: true,
            };
            let client = SpiceClient::connect(&endpoint, Some("ticket")).unwrap();
            assert!(!client.guest_agent_ready());
            let (passwords, received) = server.join().unwrap();
            assert_eq!(passwords, ["ticket", "ticket", "ticket"]);
            let mut expected = vec![MSGC_MAIN_ATTACH_CHANNELS];
            if agent {
                expected.extend([MSGC_MAIN_AGENT_START, MSGC_MAIN_AGENT_DATA]);
            }
            assert_eq!(received, expected);
        }
    }

    /// A client whose main and inputs channels end in the returned streams.
    fn linked_client() -> (SpiceClient, std::net::TcpStream, std::net::TcpStream) {
        let channel = || {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let near = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (far, _) = listener.accept().unwrap();
            far.set_read_timeout(Some(Duration::from_millis(200)))
                .unwrap();
            let stream = ConsoleStream::Tcp(near);
            stream.set_nonblocking_poll();
            let channel = SpiceChannel {
                stream,
                channel_caps: 0,
                ack_window: 0,
                ack_count: 0,
            };
            (channel, far)
        };
        let (main, main_far) = channel();
        let (inputs, inputs_far) = channel();
        let client = SpiceClient {
            main,
            display: None,
            inputs: Some(inputs),
            cursor: None,
            pointer: PointerState::default(),
            frame: ConsoleFrame::new(64, 64),
            cache: HashMap::new(),
            mouse_mode: 1,
            buttons: 0,
            motion: (0, 0),
            pending_motion: 0,
            primary_surface: 0,
            agent: AgentLink::new(0),
            clipboard: None,
            dirty: false,
            closed: false,
        };
        (client, main_far, inputs_far)
    }

    fn message(kind: u16, body: &[u8]) -> Vec<u8> {
        let mut bytes = kind.to_le_bytes().to_vec();
        bytes.extend((body.len() as u32).to_le_bytes());
        bytes.extend(body);
        bytes
    }

    fn next_message(stream: &mut std::net::TcpStream) -> Option<(u16, Vec<u8>)> {
        use std::io::Read;
        let mut header = [0u8; 6];
        stream.read_exact(&mut header).ok()?;
        let mut body = vec![0; u32_le(&header[2..6]) as usize];
        stream.read_exact(&mut body).unwrap();
        Some((u16::from_le_bytes([header[0], header[1]]), body))
    }

    #[test]
    fn absolute_positions_are_requested_when_the_guest_starts_its_tablet() {
        use std::io::Write;
        let (mut client, mut main, mut inputs) = linked_client();
        // Only relative movement while the firmware runs.
        main.write_all(&message(MSG_MAIN_MOUSE_MODE, &[1, 0, 1, 0]))
            .unwrap();
        client.poll().unwrap();
        assert!(!client.absolute_pointer());
        assert_eq!(next_message(&mut main), None);
        let at = |x, y, buttons| ConsoleInput::Pointer { x, y, buttons };
        client.send_input(&at(5, 6, 0)).unwrap();
        assert_eq!(next_message(&mut inputs), None);

        main.write_all(&message(MSG_MAIN_MOUSE_MODE, &[3, 0, 1, 0]))
            .unwrap();
        client.poll().unwrap();
        assert_eq!(
            next_message(&mut main),
            Some((MSGC_MAIN_MOUSE_MODE_REQUEST, vec![2, 0]))
        );
        main.write_all(&message(MSG_MAIN_MOUSE_MODE, &[3, 0, 2, 0]))
            .unwrap();
        client.poll().unwrap();
        assert!(client.absolute_pointer());
        assert_eq!(next_message(&mut main), None);
        client.send_input(&at(5, 6, 0)).unwrap();
        assert_eq!(
            next_message(&mut inputs),
            Some((MSGC_INPUTS_MOUSE_POSITION, mouse_position_payload(5, 6, 0)))
        );
    }

    #[test]
    fn right_and_middle_buttons_are_not_confused() {
        let (mut client, _main, mut inputs) = linked_client();
        client.mouse_mode = MOUSE_MODE_CLIENT;
        // SPICE: middle is button 2 with mask 2, right is button 3 with mask 4.
        for (mask, button) in [(1, 1), (2, 2), (4, 3)] {
            let at = |buttons| ConsoleInput::Pointer {
                x: 0,
                y: 0,
                buttons,
            };
            client.send_input(&at(mask)).unwrap();
            client.send_input(&at(0)).unwrap();
            let mut received = Vec::new();
            while let Some(message) = next_message(&mut inputs) {
                received.push(message);
            }
            assert!(received.contains(&(MSGC_INPUTS_MOUSE_PRESS, vec![button, mask, 0])));
            assert!(received.contains(&(MSGC_INPUTS_MOUSE_RELEASE, vec![button, 0, 0])));
        }
    }

    #[test]
    fn relative_movement_is_never_lost() {
        use std::io::Write;
        let (mut client, _main, mut inputs) = linked_client();
        for _ in 0..100 {
            let motion = ConsoleInput::Motion {
                dx: 3,
                dy: -1,
                buttons: 0,
            };
            client.send_input(&motion).unwrap();
        }
        let mut total = (0, 0);
        let mut receive = |inputs: &mut std::net::TcpStream| {
            let mut count = 0;
            while let Some((kind, body)) = next_message(inputs) {
                assert_eq!(kind, MSGC_INPUTS_MOUSE_MOTION);
                total.0 += read_i32(&body, 0).unwrap();
                total.1 += read_i32(&body, 4).unwrap();
                count += 1;
            }
            count
        };
        assert_eq!(receive(&mut inputs), MAX_PENDING_MOTION);
        inputs
            .write_all(&message(MSG_INPUTS_MOUSE_MOTION_ACK, &[]))
            .unwrap();
        client.poll().unwrap();
        assert_eq!(receive(&mut inputs), 1);
        assert_eq!(total, (300, -100));
    }

    #[test]
    fn the_pointer_follows_the_cursor_channel() {
        let mut pointer = PointerState::default();
        let set = |visible: u8, flags: u16, id: u64, kind: u8, data: &[u8]| {
            let mut body = vec![7, 0, 9, 0, visible];
            body.extend(flags.to_le_bytes());
            body.extend(id.to_le_bytes());
            body.push(kind);
            // Two pixels with the hot spot on the second one.
            body.extend([2, 0, 1, 0, 1, 0, 0, 0]);
            body.extend(data);
            body
        };
        let pixels = |pointer: &PointerState| match pointer.cursor() {
            GuestCursor::Shape(shape) => {
                assert_eq!((shape.width, shape.height, shape.hot_x), (2, 1, 1));
                shape.rgba.to_vec()
            }
            other => panic!("{other:?}"),
        };
        // A plain VGA guest draws its own, whatever the server says first.
        pointer.handle(MSG_CURSOR_INIT, &[0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0]);
        assert_eq!(pointer.cursor(), GuestCursor::InPicture);
        pointer.handle(MSG_CURSOR_HIDE, &[]);
        assert_eq!(pointer.cursor(), GuestCursor::InPicture);

        let data = [1, 2, 3, 4, 5, 6, 7, 8];
        let body = set(1, CURSOR_FLAG_CACHE_ME, 5, CURSOR_TYPE_ALPHA, &data);
        pointer.handle(MSG_CURSOR_SET, &body);
        assert_eq!(pixels(&pointer), [3, 2, 1, 4, 7, 6, 5, 8]);
        assert_eq!(pointer.position, (7, 9));
        let changes = pointer.changes;
        pointer.handle(MSG_CURSOR_MOVE, &[0xff, 0xff, 3, 0]);
        assert_eq!((pointer.position, pointer.changes), ((-1, 3), changes));
        pointer.handle(MSG_CURSOR_HIDE, &[]);
        assert_eq!(pointer.cursor(), GuestCursor::Hidden);
        assert!(pointer.changes > changes);

        // White and transparent, then the first pixel transparent.
        let mono = set(1, 0, 6, CURSOR_TYPE_MONO, &[0x40, 0x80]);
        pointer.handle(MSG_CURSOR_SET, &mono);
        assert_eq!(pixels(&pointer), [255, 255, 255, 255, 0, 0, 0, 0]);
        let colour = [1, 2, 3, 0, 4, 5, 6, 0, 0x80];
        pointer.handle(MSG_CURSOR_SET, &set(1, 0, 7, CURSOR_TYPE_COLOR32, &colour));
        assert_eq!(pixels(&pointer), [0, 0, 0, 0, 6, 5, 4, 255]);

        pointer.handle(MSG_CURSOR_SET, &set(1, CURSOR_FLAG_FROM_CACHE, 5, 0, &[]));
        assert_eq!(pixels(&pointer), [3, 2, 1, 4, 7, 6, 5, 8]);
        // Not decoded, too short, or forgotten: never a wrong picture.
        for body in [
            set(1, 0, 8, 2, &data),
            set(1, 0, 8, CURSOR_TYPE_ALPHA, &data[..3]),
            set(1, CURSOR_FLAG_FROM_CACHE, 99, 0, &[]),
        ] {
            pointer.handle(MSG_CURSOR_SET, &body);
            assert_eq!(pointer.cursor(), GuestCursor::Unknown);
        }
        pointer.handle(MSG_CURSOR_RESET, &[]);
        assert_eq!(pointer.cursor(), GuestCursor::InPicture);
    }
}
