//! Client side of the SPICE `vdagent` conversation carried by the main channel.
//!
//! This module only builds and parses bytes, so token accounting, chunking,
//! and clipboard negotiation can be tested without a running guest. The server
//! closes the whole client when more chunks are sent than it granted tokens
//! for, so every outgoing chunk must come from [`AgentLink::next_chunk`].

use std::collections::VecDeque;

const PROTOCOL: u32 = 1;
const HEADER_BYTES: usize = 20;
const MAX_CHUNK: usize = 2048;
const MAX_MESSAGE: usize = 16 * 1024 * 1024;

const MONITORS_CONFIG: u32 = 2;
const CLIPBOARD: u32 = 4;
const ANNOUNCE_CAPABILITIES: u32 = 6;
const CLIPBOARD_GRAB: u32 = 7;
const CLIPBOARD_REQUEST: u32 = 8;
const CLIPBOARD_RELEASE: u32 = 9;

const CAP_MONITORS_CONFIG: u32 = 1 << 1;
const CAP_REPLY: u32 = 1 << 2;
const CAP_CLIPBOARD_BY_DEMAND: u32 = 1 << 5;
const CAP_CLIPBOARD_SELECTION: u32 = 1 << 6;
const CLIENT_CAPS: u32 =
    CAP_MONITORS_CONFIG | CAP_REPLY | CAP_CLIPBOARD_BY_DEMAND | CAP_CLIPBOARD_SELECTION;

const SELECTION_CLIPBOARD: u8 = 0;
const CLIPBOARD_UTF8_TEXT: u32 = 1;

/// Agent state for one SPICE main channel.
#[derive(Debug, Default)]
pub(crate) struct AgentLink {
    connected: bool,
    tokens: u32,
    /// Capabilities announced by the guest agent. `None` until it answers,
    /// which is the only evidence that a guest agent is really running.
    peer_caps: Option<u32>,
    incoming: Vec<u8>,
    outgoing: VecDeque<Vec<u8>>,
    local_clipboard: Option<String>,
    desktop_size: Option<(u32, u32)>,
}

impl AgentLink {
    pub(crate) fn new(tokens: u32) -> Self {
        Self {
            tokens,
            ..Self::default()
        }
    }

    /// True after the guest agent itself has announced its capabilities.
    pub(crate) fn guest_agent_ready(&self) -> bool {
        self.connected && self.peer_caps.is_some()
    }

    /// The server attached an agent. `tokens` replaces the send window.
    pub(crate) fn connect(&mut self, tokens: Option<u32>) {
        self.connected = true;
        if let Some(tokens) = tokens {
            self.tokens = tokens;
        }
        self.peer_caps = None;
        self.incoming.clear();
        self.outgoing.clear();
        self.announce(true);
    }

    pub(crate) fn disconnect(&mut self) {
        self.connected = false;
        self.peer_caps = None;
        self.incoming.clear();
        self.outgoing.clear();
    }

    pub(crate) fn grant(&mut self, tokens: u32) {
        self.tokens = self.tokens.saturating_add(tokens);
    }

    /// Next chunk the server is prepared to accept, consuming one token.
    pub(crate) fn next_chunk(&mut self) -> Option<Vec<u8>> {
        if !self.connected || self.tokens == 0 {
            return None;
        }
        let chunk = self.outgoing.pop_front()?;
        self.tokens -= 1;
        Some(chunk)
    }

    /// Offer host text to the guest. The text is sent only when requested.
    pub(crate) fn offer_clipboard(&mut self, text: &str) {
        self.local_clipboard = Some(text.to_string());
        self.grab_clipboard();
    }

    pub(crate) fn request_desktop_size(&mut self, width: u32, height: u32) {
        self.desktop_size = Some((width, height));
        self.send_desktop_size();
    }

    /// Feed one `AGENT_DATA` body. Returns guest clipboard text when complete.
    pub(crate) fn receive(&mut self, body: &[u8]) -> Option<String> {
        self.incoming.extend_from_slice(body);
        let mut clipboard = None;
        while self.incoming.len() >= HEADER_BYTES {
            let protocol = read_u32(&self.incoming, 0);
            let size = read_u32(&self.incoming, 16).unwrap_or(0) as usize;
            if protocol != Some(PROTOCOL) || size > MAX_MESSAGE {
                // The stream has no resynchronization marker.
                self.incoming.clear();
                break;
            }
            if self.incoming.len() < HEADER_BYTES + size {
                break;
            }
            let kind = read_u32(&self.incoming, 4).unwrap_or(0);
            let rest = self.incoming.split_off(HEADER_BYTES + size);
            let message = std::mem::replace(&mut self.incoming, rest);
            if let Some(text) = self.handle(kind, &message[HEADER_BYTES..]) {
                clipboard = Some(text);
            }
        }
        clipboard
    }

    fn handle(&mut self, kind: u32, data: &[u8]) -> Option<String> {
        match kind {
            ANNOUNCE_CAPABILITIES => {
                self.peer_caps = Some(read_u32(data, 4).unwrap_or(0));
                if read_u32(data, 0).unwrap_or(0) != 0 {
                    self.announce(false);
                }
                self.send_desktop_size();
                self.grab_clipboard();
                None
            }
            CLIPBOARD_GRAB => {
                let types = self.selection_payload(data)?;
                // The guest owns the clipboard now.
                self.local_clipboard = None;
                let has_text = types
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|kind| read_u32(kind, 0) == Some(CLIPBOARD_UTF8_TEXT));
                if has_text {
                    let mut request = self.selection_prefix();
                    request.extend_from_slice(&CLIPBOARD_UTF8_TEXT.to_le_bytes());
                    self.queue(CLIPBOARD_REQUEST, &request);
                }
                None
            }
            CLIPBOARD_REQUEST => {
                let wanted = read_u32(self.selection_payload(data)?, 0)?;
                let text = self.local_clipboard.clone().unwrap_or_default();
                let mut reply = self.selection_prefix();
                if wanted == CLIPBOARD_UTF8_TEXT && !text.is_empty() {
                    reply.extend_from_slice(&CLIPBOARD_UTF8_TEXT.to_le_bytes());
                    reply.extend_from_slice(text.as_bytes());
                } else {
                    // A request must be answered; type 0 means "no data".
                    reply.extend_from_slice(&0u32.to_le_bytes());
                }
                self.queue(CLIPBOARD, &reply);
                None
            }
            CLIPBOARD => {
                let payload = self.selection_payload(data)?;
                if read_u32(payload, 0)? != CLIPBOARD_UTF8_TEXT {
                    return None;
                }
                let text = String::from_utf8_lossy(&payload[4..]);
                Some(text.trim_end_matches('\0').to_string())
            }
            CLIPBOARD_RELEASE => None,
            _ => None,
        }
    }

    fn peer_has(&self, capability: u32) -> bool {
        self.peer_caps.is_some_and(|caps| caps & capability != 0)
    }

    fn selection_prefix(&self) -> Vec<u8> {
        if self.peer_has(CAP_CLIPBOARD_SELECTION) {
            vec![SELECTION_CLIPBOARD, 0, 0, 0]
        } else {
            Vec::new()
        }
    }

    /// Strip the selection header. Primary and secondary selections are ignored.
    fn selection_payload<'a>(&self, data: &'a [u8]) -> Option<&'a [u8]> {
        if !self.peer_has(CAP_CLIPBOARD_SELECTION) {
            return Some(data);
        }
        (data.len() >= 4 && data[0] == SELECTION_CLIPBOARD).then(|| &data[4..])
    }

    fn announce(&mut self, request: bool) {
        let mut data = Vec::with_capacity(8);
        data.extend_from_slice(&u32::from(request).to_le_bytes());
        data.extend_from_slice(&CLIENT_CAPS.to_le_bytes());
        self.queue(ANNOUNCE_CAPABILITIES, &data);
    }

    fn grab_clipboard(&mut self) {
        if self.local_clipboard.is_none() || !self.peer_has(CAP_CLIPBOARD_BY_DEMAND) {
            return;
        }
        let mut data = self.selection_prefix();
        data.extend_from_slice(&CLIPBOARD_UTF8_TEXT.to_le_bytes());
        self.queue(CLIPBOARD_GRAB, &data);
    }

    fn send_desktop_size(&mut self) {
        if !self.peer_has(CAP_MONITORS_CONFIG) {
            return;
        }
        // Kept for an agent that starts again, such as after signing in.
        let Some((width, height)) = self.desktop_size else {
            return;
        };
        let mut data = Vec::with_capacity(28);
        for value in [1, 0, height, width, 32, 0, 0] {
            data.extend_from_slice(&u32::to_le_bytes(value));
        }
        self.queue(MONITORS_CONFIG, &data);
    }

    fn queue(&mut self, kind: u32, data: &[u8]) {
        let mut message = Vec::with_capacity(HEADER_BYTES + data.len());
        message.extend_from_slice(&PROTOCOL.to_le_bytes());
        message.extend_from_slice(&kind.to_le_bytes());
        message.extend_from_slice(&0u64.to_le_bytes());
        message.extend_from_slice(&(data.len() as u32).to_le_bytes());
        message.extend_from_slice(data);
        self.outgoing
            .extend(message.chunks(MAX_CHUNK).map(<[u8]>::to_vec));
    }
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    Some(u32::from_le_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT_CAPS: u32 = CAP_MONITORS_CONFIG | CAP_CLIPBOARD_BY_DEMAND | CAP_CLIPBOARD_SELECTION;

    fn message(kind: u32, data: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&PROTOCOL.to_le_bytes());
        bytes.extend_from_slice(&kind.to_le_bytes());
        bytes.extend_from_slice(&[0; 8]);
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(data);
        bytes
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    fn drain(link: &mut AgentLink) -> Vec<(u32, Vec<u8>)> {
        let mut bytes = Vec::new();
        while let Some(chunk) = link.next_chunk() {
            assert!(chunk.len() <= MAX_CHUNK);
            bytes.extend_from_slice(&chunk);
        }
        let mut messages = Vec::new();
        let mut rest = bytes.as_slice();
        while rest.len() >= HEADER_BYTES {
            let end = HEADER_BYTES + read_u32(rest, 16).unwrap() as usize;
            messages.push((read_u32(rest, 4).unwrap(), rest[HEADER_BYTES..end].to_vec()));
            rest = &rest[end..];
        }
        messages
    }

    fn ready(tokens: u32) -> AgentLink {
        let mut link = AgentLink::new(tokens);
        link.connect(None);
        link.receive(&message(ANNOUNCE_CAPABILITIES, &words(&[0, AGENT_CAPS])));
        link
    }

    #[test]
    fn nothing_is_sent_while_no_agent_is_connected() {
        let mut link = AgentLink::new(10);
        link.offer_clipboard("text");
        link.request_desktop_size(1280, 720);
        assert!(link.next_chunk().is_none());
        assert!(!link.guest_agent_ready());
    }

    #[test]
    fn chunks_never_exceed_the_granted_tokens() {
        let mut link = ready(100);
        drain(&mut link);
        link.tokens = 2;
        link.local_clipboard = Some("x".repeat(MAX_CHUNK * 3));
        link.receive(&message(
            CLIPBOARD_REQUEST,
            &words(&[0, CLIPBOARD_UTF8_TEXT]),
        ));
        assert!(link.next_chunk().is_some());
        assert!(link.next_chunk().is_some());
        assert!(link.next_chunk().is_none());
        link.grant(1);
        assert!(link.next_chunk().is_some());
        assert!(link.next_chunk().is_none());
    }

    #[test]
    fn host_clipboard_is_offered_then_sent_on_request() {
        let mut link = ready(50);
        assert!(link.guest_agent_ready());
        drain(&mut link);
        link.offer_clipboard("héllo");
        assert_eq!(
            drain(&mut link),
            vec![(CLIPBOARD_GRAB, words(&[0, CLIPBOARD_UTF8_TEXT]))]
        );
        link.receive(&message(
            CLIPBOARD_REQUEST,
            &words(&[0, CLIPBOARD_UTF8_TEXT]),
        ));
        let mut expected = words(&[0, CLIPBOARD_UTF8_TEXT]);
        expected.extend_from_slice("héllo".as_bytes());
        assert_eq!(drain(&mut link), vec![(CLIPBOARD, expected)]);
    }

    #[test]
    fn guest_clipboard_is_requested_and_reassembled_across_chunks() {
        let mut link = ready(50);
        drain(&mut link);
        assert!(link
            .receive(&message(CLIPBOARD_GRAB, &words(&[0, CLIPBOARD_UTF8_TEXT])))
            .is_none());
        assert_eq!(
            drain(&mut link),
            vec![(CLIPBOARD_REQUEST, words(&[0, CLIPBOARD_UTF8_TEXT]))]
        );
        let text = "guest ".repeat(1000);
        let mut data = words(&[0, CLIPBOARD_UTF8_TEXT]);
        data.extend_from_slice(text.as_bytes());
        let bytes = message(CLIPBOARD, &data);
        let mut received = None;
        for chunk in bytes.chunks(MAX_CHUNK) {
            assert!(received.is_none());
            received = link.receive(chunk);
        }
        assert_eq!(received.as_deref(), Some(text.as_str()));
    }

    #[test]
    fn primary_selection_is_ignored() {
        let mut link = ready(50);
        drain(&mut link);
        link.receive(&message(CLIPBOARD_GRAB, &words(&[1, CLIPBOARD_UTF8_TEXT])));
        assert!(drain(&mut link).is_empty());
    }

    #[test]
    fn desktop_size_waits_for_the_agent_announcement() {
        let mut link = AgentLink::new(50);
        link.connect(None);
        drain(&mut link);
        link.request_desktop_size(1280, 720);
        assert!(drain(&mut link).is_empty());
        link.receive(&message(ANNOUNCE_CAPABILITIES, &words(&[1, AGENT_CAPS])));
        let sent = drain(&mut link);
        assert_eq!(sent[0].0, ANNOUNCE_CAPABILITIES);
        assert_eq!(
            sent[1],
            (MONITORS_CONFIG, words(&[1, 0, 720, 1280, 32, 0, 0]))
        );
        // The guest was restarted, or somebody signed in.
        link.disconnect();
        link.connect(None);
        drain(&mut link);
        link.receive(&message(ANNOUNCE_CAPABILITIES, &words(&[0, AGENT_CAPS])));
        assert_eq!(
            drain(&mut link),
            vec![(MONITORS_CONFIG, words(&[1, 0, 720, 1280, 32, 0, 0]))]
        );
    }
}
