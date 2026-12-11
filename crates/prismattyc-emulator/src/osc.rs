// SPDX-License-Identifier: MIT
use prismattyc_core::MAX_HYPERLINK_URI_BYTES;

use super::{parse_osc7_location, PointerShape, ScreenPerformer};

pub(super) const MAX_PAYLOAD_BYTES: usize = 1024 * 1024;
pub(super) const MAX_ATTENTION_BYTES: usize = 512;
const MAX_TITLE_BYTES: usize = 1024;
/// Largest whole OSC 7577 report, including introducer and terminator.
pub const MAX_RESUME_REPORT_BYTES: usize = 2048;
/// Capacity for callers collecting raw reports without a receiver.
const MAX_PENDING_RESUME_REPORTS: usize = 8;

#[derive(Clone, Copy)]
pub(super) enum Terminator {
    Bell,
    EscapeSt,
    C1St,
}

impl Terminator {
    fn len(self) -> usize {
        match self {
            Self::Bell | Self::C1St => 1,
            Self::EscapeSt => 2,
        }
    }
}

pub(super) trait Perform: vte::Perform {
    fn osc(&mut self, payload: &[u8], terminator: Terminator);
}

impl Perform for ScreenPerformer<'_, '_> {
    fn osc(&mut self, payload: &[u8], terminator: Terminator) {
        let mut fields = payload.splitn(2, |byte| *byte == b';');
        let number = fields.next().unwrap_or_default();
        let body_field = fields.next();
        let body = body_field.unwrap_or_default();
        match number {
            b"0" | b"1" | b"2" => self.osc_title(number, body),
            b"22" => self.osc_pointer(body),
            b"7" => self.osc7(body),
            // A shell prompt starts: whatever command was running has ended.
            b"133" if body.split(|byte| *byte == b';').next() == Some(b"A") => {
                self.program_status.end_command();
            }
            b"8" => self.osc8(body),
            b"9" => self.osc9(body),
            b"99" => self.osc99(body),
            b"777" => self.osc777(body),
            b"7577" => {
                if let Some(body) = body_field {
                    self.osc7577(body, terminator);
                }
            }
            _ => log::debug!("ignoring unknown OSC {}", escaped_preview(number)),
        }
    }
}

impl ScreenPerformer<'_, '_> {
    fn osc_title(&mut self, number: &[u8], body: &[u8]) {
        if let Some(title) = validated_title(body) {
            if number != b"1" {
                *self.window_title = Some(title.to_owned());
                *self.pending_title = true;
            }
            if number != b"2" {
                *self.icon_title = Some(title.to_owned());
            }
        }
    }

    fn osc_pointer(&mut self, body: &[u8]) {
        let Some(name) = limited_utf8(body, 32) else {
            return;
        };
        if !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
        {
            return;
        }
        *self.pointer_shape = match name {
            "arrow" | "left_ptr" | "top_left_arrow" => Some(PointerShape::Default),
            "hand1" | "hand2" => Some(PointerShape::Pointer),
            "cross" | "tcross" => Some(PointerShape::Crosshair),
            "xterm" => Some(PointerShape::Text),
            "watch" => Some(PointerShape::Wait),
            "fleur" => Some(PointerShape::Move),
            "sb_h_double_arrow" => Some(PointerShape::EwResize),
            "sb_v_double_arrow" => Some(PointerShape::NsResize),
            _ => name.parse().ok(),
        };
    }

    fn osc7(&mut self, body: &[u8]) {
        let uri = body.split(|byte| *byte == b';').next().unwrap_or_default();
        if let Some((host, path)) = parse_osc7_location(uri) {
            *self.cwd = Some(path);
            *self.cwd_host = host;
        }
    }

    fn osc8(&mut self, body: &[u8]) {
        let mut fields = body.splitn(2, |byte| *byte == b';');
        let params = fields.next().unwrap_or_default();
        let uri = fields.next().unwrap_or_default();
        match limited_utf8(uri, MAX_HYPERLINK_URI_BYTES) {
            Some(uri) if !uri.is_empty() => {
                let id = params
                    .split(|byte| *byte == b':')
                    .find_map(|param| param.strip_prefix(b"id="))
                    .and_then(|id| std::str::from_utf8(id).ok())
                    .filter(|id| !id.is_empty());
                self.screen.set_hyperlink(id, uri);
            }
            _ => self.screen.clear_hyperlink(),
        }
    }

    fn osc9(&mut self, body: &[u8]) {
        // ConEmu progress reports have a first field of exactly 4.
        if body == b"4" || body.starts_with(b"4;") {
            return;
        }
        if let Some(message) = validated_attention(body) {
            *self.pending_attention = Some(message);
        }
    }

    fn osc99(&mut self, body: &[u8]) {
        let mut fields = body.rsplitn(2, |byte| *byte == b';');
        let message = fields.next().unwrap_or_default();
        let Some(metadata) = fields.next() else {
            return;
        };
        if !metadata
            .split(|byte| *byte == b';')
            .any(|field| field == b"m=1")
        {
            if let Some(message) = validated_attention(message) {
                *self.pending_attention = Some(message);
            }
        }
    }

    fn osc777(&mut self, body: &[u8]) {
        let Some(notification) = body.strip_prefix(b"notify;") else {
            return;
        };
        let mut fields = notification.splitn(2, |byte| *byte == b';');
        let Some(title) = fields.next().and_then(validated_attention) else {
            return;
        };
        let Some(message) = fields.next().and_then(validated_attention) else {
            return;
        };
        if title.len() + 2 + message.len() <= MAX_ATTENTION_BYTES {
            *self.pending_attention = Some(format!("{title}: {message}"));
        }
    }

    fn osc7577(&mut self, body: &[u8], terminator: Terminator) {
        if body.len() + b"\x1b]7577;".len() + terminator.len() > MAX_RESUME_REPORT_BYTES {
            return;
        }
        // The mux verifies the exact report bytes, including any semicolons.
        let body = body.to_vec();
        if let Some(handler) = self.resume_handler {
            handler(body);
            return;
        }
        let queue = &mut self.pending_resume_reports;
        if queue.len() == MAX_PENDING_RESUME_REPORTS && looks_like_resume_report(&body) {
            if let Some(index) = queue
                .iter()
                .position(|candidate| !looks_like_resume_report(candidate))
            {
                queue.remove(index);
            }
        }
        if queue.len() < MAX_PENDING_RESUME_REPORTS {
            queue.push(body);
        }
    }
}

fn looks_like_resume_report(body: &[u8]) -> bool {
    const MAC_PREFIX: &[u8] = b":mac=";
    let Some(offset) = body.len().checked_sub(MAC_PREFIX.len() + 64) else {
        return false;
    };
    let (message, signature) = body.split_at(offset);
    signature
        .strip_prefix(MAC_PREFIX)
        .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
        && message.split(|byte| *byte == b':').any(|field| {
            field
                .strip_prefix(b"pid=")
                .is_some_and(|pid| !pid.is_empty() && pid.iter().all(u8::is_ascii_digit))
        })
}

fn limited_utf8(bytes: &[u8], limit: usize) -> Option<&str> {
    if bytes.len() > limit {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

/// Validate a title before placing it in an OSC string.
pub fn validated_title(bytes: &[u8]) -> Option<&str> {
    let title = limited_utf8(bytes, MAX_TITLE_BYTES)?;
    (!title.chars().any(|c| c.is_control() && c != '\t')).then_some(title)
}

pub(super) fn validated_attention(bytes: &[u8]) -> Option<String> {
    let text = limited_utf8(bytes, MAX_ATTENTION_BYTES)?;
    (!text.chars().any(char::is_control)).then(|| text.to_owned())
}

fn escaped_preview(bytes: &[u8]) -> String {
    const PREVIEW_BYTES: usize = 24;
    let mut preview = bytes[..bytes.len().min(PREVIEW_BYTES)]
        .escape_ascii()
        .to_string();
    if bytes.len() > PREVIEW_BYTES {
        preview.push_str("...");
    }
    preview
}
