//! Blocking RFB/VNC client used by the embedded console.
//!
//! The client requests Raw and CopyRect encodings so QEMU can always answer,
//! and it keeps clipboard and desktop-size messages on the same connection.

use std::os::fd::{AsFd, BorrowedFd};
use std::time::Duration;

use veyron_core::error::{Error, Result};
use veyron_core::vm::console::ConsoleEndpoint;
use veyron_core::vm::display::{ConsoleFrame, ConsoleInput, CursorShape, GuestCursor};

use crate::console_io::{read_exact_deadline, set_timeouts, write_all, ConsoleStream};

const RFB_VERSION: &[u8] = b"RFB 003.008\n";
const SEC_NONE: u8 = 1;
const SEC_VNC: u8 = 2;
const ENC_RAW: i32 = 0;
const ENC_COPY_RECT: i32 = 1;
const ENC_DESKTOP_SIZE: i32 = -223;
const ENC_EXTENDED_DESKTOP_SIZE: i32 = -308;
/// The shape of a pointer that is not part of the picture.
const ENC_CURSOR: i32 = -239;
/// QEMU: the guest changed between absolute and relative pointing.
const ENC_POINTER_TYPE: i32 = -257;
/// QEMU: keys may be sent with their scancodes.
const ENC_EXTENDED_KEY: i32 = -258;
const MSG_FRAMEBUFFER_UPDATE: u8 = 0;
const MSG_SET_COLOUR_MAP: u8 = 1;
const MSG_BELL: u8 = 2;
const MSG_SERVER_CUT_TEXT: u8 = 3;
const CLIENT_SET_PIXEL_FORMAT: u8 = 0;
const CLIENT_SET_ENCODINGS: u8 = 2;
const CLIENT_UPDATE_REQUEST: u8 = 3;
const CLIENT_KEY: u8 = 4;
const CLIENT_POINTER: u8 = 5;
const CLIENT_CUT_TEXT: u8 = 6;
const CLIENT_SET_DESKTOP_SIZE: u8 = 251;
const CLIENT_QEMU: u8 = 255;
/// The centre that relative movement is added to.
const MOTION_ORIGIN: i32 = 0x7fff;

/// Live VNC console session.
pub struct VncClient {
    stream: ConsoleStream,
    frame: ConsoleFrame,
    bytes_per_pixel: usize,
    red_shift: u8,
    green_shift: u8,
    blue_shift: u8,
    big_endian: bool,
    clipboard: Option<String>,
    closed: bool,
    dirty: bool,
    absolute: bool,
    extended_keys: bool,
    cursor: GuestCursor,
    cursor_changes: u64,
    /// The server has said that it accepts other sizes.
    resizable: bool,
    /// Asked for before the server said so.
    wanted_size: Option<(u32, u32)>,
}

impl VncClient {
    pub fn connect(endpoint: &ConsoleEndpoint, password: Option<&str>) -> Result<Self> {
        if endpoint.password_protected && password.unwrap_or("").is_empty() {
            return Err(Error::ConsoleUnavailable(
                "this VNC console requires a password; enter it to connect".into(),
            ));
        }
        let mut stream = ConsoleStream::connect(endpoint)?;
        set_timeouts(&stream, Duration::from_secs(5), Duration::from_secs(5));
        handshake(&mut stream, password)?;
        let (width, height) = read_server_init(&mut stream)?;
        write_pixel_format(&mut stream)?;
        write_encodings(&mut stream)?;
        stream.set_nonblocking_poll();
        request_update(
            &mut stream,
            false,
            0,
            0,
            u16::try_from(width).unwrap_or(u16::MAX),
            u16::try_from(height).unwrap_or(u16::MAX),
        )?;
        Ok(Self {
            stream,
            frame: ConsoleFrame::new(width, height),
            bytes_per_pixel: 4,
            red_shift: 16,
            green_shift: 8,
            blue_shift: 0,
            big_endian: false,
            clipboard: None,
            closed: false,
            dirty: false,
            // Servers that never say anything else only know positions.
            absolute: true,
            extended_keys: false,
            cursor: GuestCursor::InPicture,
            cursor_changes: 0,
            resizable: false,
            wanted_size: None,
        })
    }

    pub fn frame(&self) -> &ConsoleFrame {
        &self.frame
    }

    pub fn cursor(&self) -> (u64, GuestCursor) {
        (self.cursor_changes, self.cursor.clone())
    }

    pub fn file(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }

    pub fn absolute_pointer(&self) -> bool {
        self.absolute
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
        let mut progressed = false;
        while self.stream.has_data() {
            let mut kind = [0u8; 1];
            if let Err(error) =
                read_exact_deadline(&mut self.stream, &mut kind, Duration::from_secs(5))
            {
                self.closed = true;
                return Err(error);
            }
            progressed = true;
            match kind[0] {
                MSG_FRAMEBUFFER_UPDATE => {
                    self.read_framebuffer_update()?;
                    // Show it and send waiting input before reading on.
                    break;
                }
                MSG_SET_COLOUR_MAP => self.skip_colour_map()?,
                MSG_BELL => {}
                MSG_SERVER_CUT_TEXT => self.read_server_cut_text()?,
                other => {
                    return Err(Error::ConsoleUnavailable(format!(
                        "unsupported VNC server message {other}"
                    )));
                }
            }
        }
        if progressed {
            request_update(
                &mut self.stream,
                true,
                0,
                0,
                self.frame.width as u16,
                self.frame.height as u16,
            )?;
        }
        let dirty = self.dirty;
        self.dirty = false;
        Ok(dirty)
    }

    pub fn send_input(&mut self, input: &ConsoleInput) -> Result<()> {
        match input {
            ConsoleInput::Key {
                keysym,
                scancode,
                pressed,
            } if self.extended_keys && *scancode != 0 => {
                let mut msg = [0u8; 12];
                msg[0] = CLIENT_QEMU;
                msg[3] = u8::from(*pressed);
                msg[4..8].copy_from_slice(&keysym.to_be_bytes());
                msg[8..12].copy_from_slice(&qemu_keycode(*scancode).to_be_bytes());
                write_all(&mut self.stream, &msg)
            }
            // A key without a symbol cannot be named here.
            ConsoleInput::Key { keysym: 0, .. } => Ok(()),
            ConsoleInput::Key {
                keysym, pressed, ..
            } => {
                let mut msg = [0u8; 8];
                msg[0] = CLIENT_KEY;
                msg[1] = u8::from(*pressed);
                msg[4..8].copy_from_slice(&keysym.to_be_bytes());
                write_all(&mut self.stream, &msg)
            }
            ConsoleInput::Pointer { x, y, buttons } if self.absolute => {
                self.send_pointer(*x, *y, *buttons)
            }
            ConsoleInput::Motion { dx, dy, buttons } if !self.absolute => {
                let field = |delta: &i32| (MOTION_ORIGIN + delta).clamp(0, 0xffff) as u16;
                self.send_pointer(field(dx), field(dy), *buttons)
            }
            // Meant for the kind of pointer that the guest had a moment ago.
            ConsoleInput::Pointer { .. } | ConsoleInput::Motion { .. } => Ok(()),
            ConsoleInput::Clipboard(text) => {
                let bytes = text.as_bytes();
                let mut msg = Vec::with_capacity(8 + bytes.len());
                msg.push(CLIENT_CUT_TEXT);
                msg.extend_from_slice(&[0, 0, 0]);
                msg.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
                msg.extend_from_slice(bytes);
                write_all(&mut self.stream, &msg)
            }
        }
    }

    fn send_pointer(&mut self, x: u16, y: u16, buttons: u8) -> Result<()> {
        let mut msg = [0u8; 6];
        msg[0] = CLIENT_POINTER;
        msg[1] = buttons;
        msg[2..4].copy_from_slice(&x.to_be_bytes());
        msg[4..6].copy_from_slice(&y.to_be_bytes());
        write_all(&mut self.stream, &msg)
    }

    /// Ask for another desktop size. Servers that do not know this message may
    /// close the connection, so it is held until the server offers it.
    pub fn request_desktop_size(&mut self, width: u32, height: u32) -> Result<()> {
        if !self.resizable {
            self.wanted_size = Some((width, height));
            return Ok(());
        }
        let width = width.clamp(640, 7680) as u16;
        let height = height.clamp(480, 4320) as u16;
        let mut msg = Vec::with_capacity(16);
        msg.push(CLIENT_SET_DESKTOP_SIZE);
        msg.push(0);
        msg.extend_from_slice(&width.to_be_bytes());
        msg.extend_from_slice(&height.to_be_bytes());
        msg.push(1);
        msg.push(0);
        msg.extend_from_slice(&0u32.to_be_bytes());
        msg.extend_from_slice(&0u16.to_be_bytes());
        msg.extend_from_slice(&0u16.to_be_bytes());
        msg.extend_from_slice(&width.to_be_bytes());
        msg.extend_from_slice(&height.to_be_bytes());
        msg.extend_from_slice(&0u32.to_be_bytes());
        write_all(&mut self.stream, &msg)
    }

    fn read_framebuffer_update(&mut self) -> Result<()> {
        let mut header = [0u8; 3];
        read_exact_deadline(&mut self.stream, &mut header, Duration::from_secs(5))?;
        let count = u16::from_be_bytes([header[1], header[2]]);
        for _ in 0..count {
            let mut rect = [0u8; 12];
            read_exact_deadline(&mut self.stream, &mut rect, Duration::from_secs(5))?;
            let x = u16::from_be_bytes([rect[0], rect[1]]);
            let y = u16::from_be_bytes([rect[2], rect[3]]);
            let width = u16::from_be_bytes([rect[4], rect[5]]);
            let height = u16::from_be_bytes([rect[6], rect[7]]);
            let encoding = i32::from_be_bytes([rect[8], rect[9], rect[10], rect[11]]);
            match encoding {
                ENC_RAW => self.read_raw(x, y, width, height)?,
                ENC_COPY_RECT => self.read_copy_rect(x, y, width, height)?,
                ENC_DESKTOP_SIZE | ENC_EXTENDED_DESKTOP_SIZE => {
                    if encoding == ENC_EXTENDED_DESKTOP_SIZE {
                        self.skip_extended_desktop_size()?;
                        self.resizable = true;
                    }
                    // QEMU repeats this rectangle in every full update. Asking
                    // for another full update without a change never settles.
                    let size = (u32::from(width.max(1)), u32::from(height.max(1)));
                    if size != (self.frame.width, self.frame.height) {
                        self.frame.resize(size.0, size.1);
                        self.dirty = true;
                        request_update(&mut self.stream, false, 0, 0, width, height)?;
                    }
                    if self.resizable {
                        if let Some((width, height)) = self.wanted_size.take() {
                            self.request_desktop_size(width, height)?;
                        }
                    }
                }
                ENC_CURSOR => self.read_cursor(x, y, width, height)?,
                ENC_POINTER_TYPE => self.absolute = x != 0,
                ENC_EXTENDED_KEY => self.extended_keys = true,
                other => {
                    return Err(Error::ConsoleUnavailable(format!(
                        "unsupported VNC encoding {other}"
                    )));
                }
            }
        }
        Ok(())
    }

    fn read_raw(&mut self, x: u16, y: u16, width: u16, height: u16) -> Result<()> {
        let count = usize::from(width) * usize::from(height) * self.bytes_per_pixel;
        let mut pixels = vec![0u8; count];
        read_exact_deadline(&mut self.stream, &mut pixels, Duration::from_secs(5))?;
        blit_raw(
            &mut self.frame,
            x,
            y,
            width,
            height,
            &pixels,
            self.bytes_per_pixel,
            self.red_shift,
            self.green_shift,
            self.blue_shift,
            self.big_endian,
        );
        self.dirty = true;
        Ok(())
    }

    fn read_copy_rect(&mut self, x: u16, y: u16, width: u16, height: u16) -> Result<()> {
        let mut src = [0u8; 4];
        read_exact_deadline(&mut self.stream, &mut src, Duration::from_secs(5))?;
        let src_x = u16::from_be_bytes([src[0], src[1]]);
        let src_y = u16::from_be_bytes([src[2], src[3]]);
        copy_rect(&mut self.frame, src_x, src_y, x, y, width, height);
        self.dirty = true;
        Ok(())
    }

    /// Pixels in the format of the picture, then one bit for each that is set.
    fn read_cursor(&mut self, hot_x: u16, hot_y: u16, width: u16, height: u16) -> Result<()> {
        let (columns, rows) = (usize::from(width), usize::from(height));
        let stride = columns.div_ceil(8);
        let mut data = vec![0u8; columns * rows * self.bytes_per_pixel + stride * rows];
        read_exact_deadline(&mut self.stream, &mut data, Duration::from_secs(5))?;
        let (pixels, mask) = data.split_at(columns * rows * self.bytes_per_pixel);
        self.cursor_changes += 1;
        self.cursor = if pixels.is_empty() {
            GuestCursor::Hidden
        } else {
            let mut rgba = Vec::with_capacity(columns * rows * 4);
            for (index, pixel) in pixels.chunks_exact(self.bytes_per_pixel).enumerate() {
                let (x, y) = (index % columns, index / columns);
                if mask[y * stride + x / 8] & (0x80 >> (x % 8)) != 0 {
                    rgba.extend([pixel[2], pixel[1], pixel[0], 255]);
                } else {
                    rgba.extend([0; 4]);
                }
            }
            GuestCursor::Shape(CursorShape {
                width: width.into(),
                height: height.into(),
                hot_x: hot_x.into(),
                hot_y: hot_y.into(),
                rgba: rgba.into(),
            })
        };
        Ok(())
    }

    fn skip_colour_map(&mut self) -> Result<()> {
        let mut header = [0u8; 5];
        read_exact_deadline(&mut self.stream, &mut header, Duration::from_secs(5))?;
        let count = u16::from_be_bytes([header[3], header[4]]);
        let mut skip = vec![0u8; usize::from(count) * 6];
        read_exact_deadline(&mut self.stream, &mut skip, Duration::from_secs(5))?;
        Ok(())
    }

    fn read_server_cut_text(&mut self) -> Result<()> {
        let mut header = [0u8; 7];
        read_exact_deadline(&mut self.stream, &mut header, Duration::from_secs(5))?;
        let len = u32::from_be_bytes([header[3], header[4], header[5], header[6]]) as usize;
        if len > 1_048_576 {
            return Err(Error::ConsoleUnavailable(
                "VNC clipboard payload is too large".into(),
            ));
        }
        let mut text = vec![0u8; len];
        read_exact_deadline(&mut self.stream, &mut text, Duration::from_secs(5))?;
        self.clipboard = Some(String::from_utf8_lossy(&text).into_owned());
        Ok(())
    }

    fn skip_extended_desktop_size(&mut self) -> Result<()> {
        let mut header = [0u8; 4];
        read_exact_deadline(&mut self.stream, &mut header, Duration::from_secs(5))?;
        let screens = header[0] as usize;
        let mut skip = vec![0u8; screens.saturating_mul(16)];
        if !skip.is_empty() {
            read_exact_deadline(&mut self.stream, &mut skip, Duration::from_secs(5))?;
        }
        Ok(())
    }
}

/// QEMU marks keys with the prefix E0 by the high bit.
fn qemu_keycode(scancode: u32) -> u32 {
    if scancode > 0xff {
        scancode & 0x7f | 0x80
    } else {
        scancode
    }
}

fn handshake(stream: &mut ConsoleStream, password: Option<&str>) -> Result<()> {
    let mut version = [0u8; 12];
    read_exact_deadline(stream, &mut version, Duration::from_secs(5))?;
    if !version.starts_with(b"RFB ") {
        return Err(Error::ConsoleUnavailable(
            "the VNC server did not send an RFB version".into(),
        ));
    }
    write_all(stream, RFB_VERSION)?;
    let mut count = [0u8; 1];
    read_exact_deadline(stream, &mut count, Duration::from_secs(5))?;
    if count[0] == 0 {
        let mut len = [0u8; 4];
        read_exact_deadline(stream, &mut len, Duration::from_secs(5))?;
        let size = u32::from_be_bytes(len) as usize;
        let mut reason = vec![0u8; size.min(1024)];
        read_exact_deadline(stream, &mut reason, Duration::from_secs(5))?;
        return Err(Error::ConsoleUnavailable(format!(
            "VNC security negotiation failed: {}",
            String::from_utf8_lossy(&reason)
        )));
    }
    let mut types = vec![0u8; count[0] as usize];
    read_exact_deadline(stream, &mut types, Duration::from_secs(5))?;
    if types.contains(&SEC_NONE) {
        write_all(stream, &[SEC_NONE])?;
    } else if types.contains(&SEC_VNC) {
        let password = password.filter(|value| !value.is_empty()).ok_or_else(|| {
            Error::ConsoleUnavailable(
                "this VNC console requires a password; enter it to connect".into(),
            )
        })?;
        write_all(stream, &[SEC_VNC])?;
        let mut challenge = [0u8; 16];
        read_exact_deadline(stream, &mut challenge, Duration::from_secs(5))?;
        write_all(stream, &vnc_auth_response(password, &challenge))?;
    } else {
        return Err(Error::ConsoleUnavailable(
            "the VNC server offered no supported security type".into(),
        ));
    }
    let mut result = [0u8; 4];
    read_exact_deadline(stream, &mut result, Duration::from_secs(5))?;
    if u32::from_be_bytes(result) != 0 {
        return Err(Error::ConsoleUnavailable(
            "VNC authentication failed".into(),
        ));
    }
    write_all(stream, &[1])?;
    Ok(())
}

/// Read the size of the screen. The pixel format that the server announces does
/// not matter: `write_pixel_format` makes it send the one this client decodes.
fn read_server_init(stream: &mut ConsoleStream) -> Result<(u32, u32)> {
    let mut header = [0u8; 24];
    read_exact_deadline(stream, &mut header, Duration::from_secs(5))?;
    let width = u16::from_be_bytes([header[0], header[1]]) as u32;
    let height = u16::from_be_bytes([header[2], header[3]]) as u32;
    let name_len = u32::from_be_bytes([header[20], header[21], header[22], header[23]]) as usize;
    if name_len > 4096 {
        return Err(Error::ConsoleUnavailable(
            "VNC desktop name is too large".into(),
        ));
    }
    let mut name = vec![0u8; name_len];
    read_exact_deadline(stream, &mut name, Duration::from_secs(5))?;
    if width == 0 || height == 0 || width > 7680 || height > 4320 {
        return Err(Error::ConsoleUnavailable(
            "VNC framebuffer size is unsupported".into(),
        ));
    }
    Ok((width, height))
}

fn write_pixel_format(stream: &mut ConsoleStream) -> Result<()> {
    let mut msg = [0u8; 20];
    msg[0] = CLIENT_SET_PIXEL_FORMAT;
    msg[4] = 32;
    msg[5] = 24;
    msg[6] = 0;
    msg[7] = 1;
    msg[8..10].copy_from_slice(&255u16.to_be_bytes());
    msg[10..12].copy_from_slice(&255u16.to_be_bytes());
    msg[12..14].copy_from_slice(&255u16.to_be_bytes());
    msg[14] = 16;
    msg[15] = 8;
    msg[16] = 0;
    write_all(stream, &msg)
}

fn write_encodings(stream: &mut ConsoleStream) -> Result<()> {
    let encodings = [
        ENC_RAW,
        ENC_COPY_RECT,
        ENC_DESKTOP_SIZE,
        ENC_EXTENDED_DESKTOP_SIZE,
        ENC_CURSOR,
        ENC_POINTER_TYPE,
        ENC_EXTENDED_KEY,
    ];
    let mut msg = Vec::with_capacity(4 + encodings.len() * 4);
    msg.push(CLIENT_SET_ENCODINGS);
    msg.push(0);
    msg.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
    for encoding in encodings {
        msg.extend_from_slice(&encoding.to_be_bytes());
    }
    write_all(stream, &msg)
}

fn request_update(
    stream: &mut ConsoleStream,
    incremental: bool,
    x: u16,
    y: u16,
    width: u16,
    height: u16,
) -> Result<()> {
    let mut msg = [0u8; 10];
    msg[0] = CLIENT_UPDATE_REQUEST;
    msg[1] = u8::from(incremental);
    msg[2..4].copy_from_slice(&x.to_be_bytes());
    msg[4..6].copy_from_slice(&y.to_be_bytes());
    msg[6..8].copy_from_slice(&width.to_be_bytes());
    msg[8..10].copy_from_slice(&height.to_be_bytes());
    write_all(stream, msg.as_slice())
}

fn blit_raw(
    frame: &mut ConsoleFrame,
    x: u16,
    y: u16,
    width: u16,
    height: u16,
    pixels: &[u8],
    bytes_per_pixel: usize,
    red_shift: u8,
    green_shift: u8,
    blue_shift: u8,
    big_endian: bool,
) {
    for row in 0..height {
        for col in 0..width {
            let src = (usize::from(row) * usize::from(width) + usize::from(col)) * bytes_per_pixel;
            if src + bytes_per_pixel > pixels.len() {
                return;
            }
            let value = pixel_value(&pixels[src..src + bytes_per_pixel], big_endian);
            let r = ((value >> red_shift) & 0xff) as u8;
            let g = ((value >> green_shift) & 0xff) as u8;
            let b = ((value >> blue_shift) & 0xff) as u8;
            put_pixel(frame, u32::from(x + col), u32::from(y + row), r, g, b);
        }
    }
    frame.generation = frame.generation.wrapping_add(1);
}

fn pixel_value(bytes: &[u8], big_endian: bool) -> u32 {
    match bytes.len() {
        1 => u32::from(bytes[0]),
        2 if big_endian => u32::from(u16::from_be_bytes([bytes[0], bytes[1]])),
        2 => u32::from(u16::from_le_bytes([bytes[0], bytes[1]])),
        4 if big_endian => u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        4 => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        _ => 0,
    }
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

fn copy_rect(
    frame: &mut ConsoleFrame,
    src_x: u16,
    src_y: u16,
    dst_x: u16,
    dst_y: u16,
    width: u16,
    height: u16,
) {
    let mut tmp = vec![0u8; usize::from(width) * usize::from(height) * 4];
    for row in 0..height {
        for col in 0..width {
            let sx = u32::from(src_x + col);
            let sy = u32::from(src_y + row);
            if sx >= frame.width || sy >= frame.height {
                continue;
            }
            let src = ((sy * frame.width + sx) * 4) as usize;
            let dst = (usize::from(row) * usize::from(width) + usize::from(col)) * 4;
            tmp[dst..dst + 4].copy_from_slice(&frame.rgba[src..src + 4]);
        }
    }
    for row in 0..height {
        for col in 0..width {
            let dst = (usize::from(row) * usize::from(width) + usize::from(col)) * 4;
            put_pixel(
                frame,
                u32::from(dst_x + col),
                u32::from(dst_y + row),
                tmp[dst],
                tmp[dst + 1],
                tmp[dst + 2],
            );
        }
    }
    frame.generation = frame.generation.wrapping_add(1);
}

fn vnc_auth_response(password: &str, challenge: &[u8; 16]) -> [u8; 16] {
    let mut key = [0u8; 8];
    for (index, byte) in password.as_bytes().iter().take(8).enumerate() {
        key[index] = byte.reverse_bits();
    }
    let mut output = [0u8; 16];
    des_encrypt_block(&key, &challenge[..8], &mut output[..8]);
    des_encrypt_block(&key, &challenge[8..], &mut output[8..]);
    output
}

fn des_encrypt_block(key: &[u8; 8], input: &[u8], output: &mut [u8]) {
    let block = u64::from_be_bytes(input.try_into().unwrap_or([0; 8]));
    output.copy_from_slice(&des_crypt(block, key).to_be_bytes());
}

fn des_crypt(block: u64, key: &[u8; 8]) -> u64 {
    let subkeys = des_subkeys(key);
    let state = des_permute(block, &DES_IP, 64);
    let mut left = (state >> 32) as u32;
    let mut right = state as u32;
    for subkey in subkeys {
        let next = left ^ des_feistel(right, subkey);
        left = right;
        right = next;
    }
    des_permute(((right as u64) << 32) | left as u64, &DES_FP, 64)
}

fn des_subkeys(key: &[u8; 8]) -> [u64; 16] {
    let key_bits = des_permute(u64::from_be_bytes(*key), &DES_PC1, 64) >> 8;
    let mut c = ((key_bits >> 28) & 0x0fff_ffff) as u32;
    let mut d = (key_bits & 0x0fff_ffff) as u32;
    let mut subkeys = [0u64; 16];
    for (index, shift) in DES_SHIFTS.iter().enumerate() {
        c = ((c << shift) | (c >> (28 - shift))) & 0x0fff_ffff;
        d = ((d << shift) | (d >> (28 - shift))) & 0x0fff_ffff;
        subkeys[index] = des_permute((((c as u64) << 28) | d as u64) << 8, &DES_PC2, 64) >> 16;
    }
    subkeys
}

fn des_feistel(right: u32, subkey: u64) -> u32 {
    let expanded = des_permute((right as u64) << 32, &DES_E, 64) >> 16;
    let mixed = expanded ^ subkey;
    let mut substituted = 0u32;
    for box_index in 0..8 {
        let six = ((mixed >> (42 - box_index * 6)) & 0x3f) as usize;
        substituted = (substituted << 4) | DES_SBOX[box_index][six] as u32;
    }
    (des_permute((substituted as u64) << 32, &DES_P, 64) >> 32) as u32
}

fn des_permute(input: u64, table: &[u8], input_bits: usize) -> u64 {
    let mut output = 0u64;
    for (index, position) in table.iter().enumerate() {
        let bit = (input >> (input_bits - *position as usize)) & 1;
        output |= bit << (table.len() - 1 - index);
    }
    output << (64 - table.len())
}

const DES_SHIFTS: [u8; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
const DES_IP: [u8; 64] = [
    58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6,
    64, 56, 48, 40, 32, 24, 16, 8, 57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3, 61,
    53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
];
const DES_FP: [u8; 64] = [
    40, 8, 48, 16, 56, 24, 64, 32, 39, 7, 47, 15, 55, 23, 63, 31, 38, 6, 46, 14, 54, 22, 62, 30,
    37, 5, 45, 13, 53, 21, 61, 29, 36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19, 59, 27,
    34, 2, 42, 10, 50, 18, 58, 26, 33, 1, 41, 9, 49, 17, 57, 25,
];
const DES_PC1: [u8; 56] = [
    57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3, 60,
    52, 44, 36, 63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29,
    21, 13, 5, 28, 20, 12, 4,
];
const DES_PC2: [u8; 48] = [
    14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2, 41, 52,
    31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32,
];
const DES_E: [u8; 48] = [
    32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9, 8, 9, 10, 11, 12, 13, 12, 13, 14, 15, 16, 17, 16, 17, 18,
    19, 20, 21, 20, 21, 22, 23, 24, 25, 24, 25, 26, 27, 28, 29, 28, 29, 30, 31, 32, 1,
];
const DES_P: [u8; 32] = [
    16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10, 2, 8, 24, 14, 32, 27, 3, 9, 19,
    13, 30, 6, 22, 11, 4, 25,
];
const DES_SBOX: [[u8; 64]; 8] = [
    [
        14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12,
        11, 9, 5, 3, 8, 4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4, 9,
        1, 7, 5, 11, 3, 14, 10, 0, 6, 13,
    ],
    [
        15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1,
        10, 6, 9, 11, 5, 0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13, 8, 10, 1, 3, 15,
        4, 2, 11, 6, 7, 12, 0, 5, 14, 9,
    ],
    [
        10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5,
        14, 12, 11, 15, 1, 13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6,
        9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12,
    ],
    [
        7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2,
        12, 1, 10, 14, 9, 10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 1,
        13, 8, 9, 4, 5, 11, 12, 7, 2, 14,
    ],
    [
        2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15,
        10, 3, 9, 8, 6, 4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14,
        2, 13, 6, 15, 0, 9, 10, 4, 5, 3,
    ],
    [
        12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13,
        14, 0, 11, 3, 8, 9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6, 4, 3, 2, 12, 9, 5,
        15, 10, 11, 14, 1, 7, 6, 0, 8, 13,
    ],
    [
        4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5,
        12, 2, 15, 8, 6, 1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4,
        10, 7, 9, 5, 0, 15, 14, 2, 3, 12,
    ],
    [
        13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6,
        11, 0, 14, 9, 2, 7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10,
        8, 13, 15, 12, 9, 0, 3, 5, 6, 11,
    ],
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use veyron_core::vm::console::ConsoleProtocol;

    fn spawn_server() -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(b"RFB 003.008\n").unwrap();
            let mut version = [0u8; 12];
            stream.read_exact(&mut version).unwrap();
            stream.write_all(&[1, SEC_NONE]).unwrap();
            let mut selected = [0u8; 1];
            stream.read_exact(&mut selected).unwrap();
            stream.write_all(&0u32.to_be_bytes()).unwrap();
            let mut shared = [0u8; 1];
            stream.read_exact(&mut shared).unwrap();
            let mut init = Vec::new();
            init.extend_from_slice(&2u16.to_be_bytes());
            init.extend_from_slice(&2u16.to_be_bytes());
            // The server's own format is big-endian RGB565, unlike the client's.
            init.extend_from_slice(&[16, 16, 1, 1]);
            init.extend_from_slice(&31u16.to_be_bytes());
            init.extend_from_slice(&63u16.to_be_bytes());
            init.extend_from_slice(&31u16.to_be_bytes());
            init.extend_from_slice(&[11, 5, 0, 0, 0, 0]);
            init.extend_from_slice(&4u32.to_be_bytes());
            init.extend_from_slice(b"demo");
            stream.write_all(&init).unwrap();
            let mut setup = [0u8; 20];
            stream.read_exact(&mut setup).unwrap();
            // The client asks for little-endian BGRX, so that is what it gets.
            assert_eq!(setup[..8], [CLIENT_SET_PIXEL_FORMAT, 0, 0, 0, 32, 24, 0, 1]);
            assert_eq!(setup[8..17], [0, 255, 0, 255, 0, 255, 16, 8, 0]);
            let mut encodings_header = [0u8; 4];
            stream.read_exact(&mut encodings_header).unwrap();
            let count = u16::from_be_bytes([encodings_header[2], encodings_header[3]]);
            let mut encodings = vec![0u8; usize::from(count) * 4];
            stream.read_exact(&mut encodings).unwrap();
            let mut request = [0u8; 10];
            stream.read_exact(&mut request).unwrap();
            let mut update = vec![MSG_FRAMEBUFFER_UPDATE, 0];
            update.extend_from_slice(&1u16.to_be_bytes());
            update.extend_from_slice(&0u16.to_be_bytes());
            update.extend_from_slice(&0u16.to_be_bytes());
            update.extend_from_slice(&2u16.to_be_bytes());
            update.extend_from_slice(&2u16.to_be_bytes());
            update.extend_from_slice(&ENC_RAW.to_be_bytes());
            // little-endian BGRX pixels: red, green, blue, white
            update.extend_from_slice(&[0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]);
            stream.write_all(&update).unwrap();
            let mut key = [0u8; 8];
            let _ = stream.read_exact(&mut key);
            thread::sleep(Duration::from_millis(50));
        });
        (port, handle)
    }

    #[test]
    fn vnc_client_reads_raw_framebuffer_and_sends_keys() {
        let (port, handle) = spawn_server();
        let endpoint = ConsoleEndpoint {
            protocol: ConsoleProtocol::Vnc,
            host: Some("127.0.0.1".into()),
            port: Some(port),
            tls_port: None,
            socket: None,
            password_protected: false,
        };
        let mut client = VncClient::connect(&endpoint, None).expect("connect mock VNC");
        let mut saw_frame = false;
        for _ in 0..50 {
            if client.poll().unwrap_or(false) {
                saw_frame = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(saw_frame);
        assert_eq!(client.frame().width, 2);
        assert_eq!(&client.frame().rgba[0..4], &[255, 0, 0, 255]);
        client
            .send_input(&ConsoleInput::Key {
                keysym: 0xff0d,
                scancode: 0x1c,
                pressed: true,
            })
            .unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn password_protected_vnc_is_refused_without_secrets() {
        let endpoint = ConsoleEndpoint {
            protocol: ConsoleProtocol::Vnc,
            host: Some("127.0.0.1".into()),
            port: Some(1),
            tls_port: None,
            socket: None,
            password_protected: true,
        };
        let error = VncClient::connect(&endpoint, None)
            .err()
            .expect("password-protected VNC must be refused");
        let message = error.to_string();
        assert!(message.contains("password"));
        assert!(!message.contains("passwd"));
    }

    #[test]
    fn repeated_desktop_size_does_not_request_endless_full_updates() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(RFB_VERSION).unwrap();
            stream.read_exact(&mut [0; 12]).unwrap();
            stream.write_all(&[1, SEC_NONE]).unwrap();
            stream.read_exact(&mut [0; 1]).unwrap();
            stream.write_all(&[0; 4]).unwrap();
            stream.read_exact(&mut [0; 1]).unwrap();
            let mut init = [0u8; 24];
            init[1] = 2;
            init[3] = 1;
            stream.write_all(&init).unwrap();
            // SetPixelFormat and SetEncodings with seven entries.
            stream.read_exact(&mut [0; 52]).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_millis(300)))
                .unwrap();
            let mut full = 0;
            let mut request = [0u8; 10];
            while full < 20 && stream.read_exact(&mut request).is_ok() {
                if request[1] == 0 {
                    full += 1;
                    let mut update = vec![MSG_FRAMEBUFFER_UPDATE, 0, 0, 1];
                    update.extend_from_slice(&[0, 0, 0, 0, 0, 4, 0, 3]);
                    update.extend_from_slice(&ENC_EXTENDED_DESKTOP_SIZE.to_be_bytes());
                    update.extend_from_slice(&[1, 0, 0, 0]);
                    update.extend_from_slice(&[0; 16]);
                    stream.write_all(&update).unwrap();
                }
            }
            full
        });
        let endpoint = ConsoleEndpoint {
            protocol: veyron_core::vm::console::ConsoleProtocol::Vnc,
            host: Some("127.0.0.1".into()),
            port: Some(port),
            tls_port: None,
            socket: None,
            password_protected: false,
        };
        let mut client = VncClient::connect(&endpoint, None).unwrap();
        while client.frame().width != 4 {
            client.poll().unwrap();
        }
        client.poll().unwrap();
        // One initial request and one after the size really changed.
        assert_eq!(server.join().unwrap(), 2);
    }

    #[test]
    fn qemu_extensions_select_relative_movement_and_scancodes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let near = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut far, _) = listener.accept().unwrap();
        let stream = ConsoleStream::Tcp(near);
        stream.set_nonblocking_poll();
        let mut client = client(stream);
        let pseudo = |x: u16, encoding: i32| {
            let mut bytes = vec![MSG_FRAMEBUFFER_UPDATE, 0, 0, 1];
            bytes.extend(x.to_be_bytes());
            bytes.extend([0; 6]);
            bytes.extend(encoding.to_be_bytes());
            bytes
        };
        let mut sent = |client: &mut VncClient, input: ConsoleInput, len: usize| {
            client.send_input(&input).unwrap();
            let mut bytes = vec![0; len];
            far.set_read_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            far.read_exact(&mut bytes).ok().map(|()| bytes)
        };
        let key = || ConsoleInput::Key {
            keysym: 0xffeb,
            scancode: 0xe05b,
            pressed: true,
        };
        let motion = || ConsoleInput::Motion {
            dx: -2,
            dy: 3,
            buttons: 1,
        };
        assert_eq!(
            sent(&mut client, key(), 8).unwrap(),
            [CLIENT_KEY, 1, 0, 0, 0, 0, 0xff, 0xeb]
        );
        assert_eq!(sent(&mut client, motion(), 1), None);

        client.stream = {
            let near = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (mut server, _) = listener.accept().unwrap();
            server.write_all(&pseudo(0, ENC_POINTER_TYPE)).unwrap();
            server.write_all(&pseudo(0, ENC_EXTENDED_KEY)).unwrap();
            far = server;
            let stream = ConsoleStream::Tcp(near);
            stream.set_nonblocking_poll();
            stream
        };
        while client.absolute_pointer() || !client.extended_keys {
            client.poll().unwrap();
        }
        assert!(!client.absolute_pointer());
        // One request for the next picture after each of the two updates.
        far.read_exact(&mut [0u8; 20]).unwrap();
        let mut sent = |client: &mut VncClient, input: ConsoleInput, len: usize| {
            client.send_input(&input).unwrap();
            let mut bytes = vec![0; len];
            far.read_exact(&mut bytes).unwrap();
            bytes
        };
        assert_eq!(
            sent(&mut client, key(), 12),
            [CLIENT_QEMU, 0, 0, 1, 0, 0, 0xff, 0xeb, 0, 0, 0, 0xdb]
        );
        assert_eq!(
            sent(&mut client, motion(), 6),
            [CLIENT_POINTER, 1, 0x7f, 0xfd, 0x80, 0x02]
        );
    }

    fn client(stream: ConsoleStream) -> VncClient {
        VncClient {
            stream,
            frame: ConsoleFrame::new(4, 4),
            bytes_per_pixel: 4,
            red_shift: 16,
            green_shift: 8,
            blue_shift: 0,
            big_endian: false,
            clipboard: None,
            closed: false,
            dirty: false,
            absolute: true,
            extended_keys: false,
            cursor: GuestCursor::InPicture,
            cursor_changes: 0,
            resizable: false,
            wanted_size: None,
        }
    }

    #[test]
    fn the_shape_of_a_separate_pointer_is_read() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let near = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut far, _) = listener.accept().unwrap();
        let mut client = client(ConsoleStream::Tcp(near));
        assert_eq!(client.cursor(), (0, GuestCursor::InPicture));
        let mut shape = vec![MSG_FRAMEBUFFER_UPDATE, 0, 0, 1];
        shape.extend([0, 1, 0, 0, 0, 2, 0, 1]);
        shape.extend(ENC_CURSOR.to_be_bytes());
        // Blue and red. Only the second pixel is visible.
        shape.extend([255, 0, 0, 0, 0, 0, 255, 0, 0x40]);
        far.write_all(&shape).unwrap();
        while client.cursor().0 == 0 {
            client.poll().unwrap();
        }
        let GuestCursor::Shape(shape) = client.cursor().1 else {
            panic!("no shape");
        };
        assert_eq!((shape.width, shape.height), (2, 1));
        assert_eq!((shape.hot_x, shape.hot_y), (1, 0));
        assert_eq!(shape.rgba[..], [0, 0, 0, 0, 255, 0, 0, 255]);

        let mut hidden = vec![MSG_FRAMEBUFFER_UPDATE, 0, 0, 1];
        hidden.extend([0; 8]);
        hidden.extend(ENC_CURSOR.to_be_bytes());
        far.write_all(&hidden).unwrap();
        while client.cursor().0 == 1 {
            client.poll().unwrap();
        }
        assert_eq!(client.cursor().1, GuestCursor::Hidden);
    }
}
