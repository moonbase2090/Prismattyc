// SPDX-License-Identifier: MIT
use prismattyc_core::{xterm_extended_rgb, MAX_HYPERLINK_URI_BYTES};

use super::{parse_osc7_location, PointerShape, ScreenPerformer};

pub(super) const MAX_PAYLOAD_BYTES: usize = 1024 * 1024;
pub(super) const MAX_ATTENTION_BYTES: usize = 512;
const MAX_TITLE_BYTES: usize = 1024;
/// Largest whole OSC 7577 report, including introducer and terminator.
pub const MAX_RESUME_REPORT_BYTES: usize = 2048;
/// Capacity for callers collecting raw reports without a receiver.
const MAX_PENDING_RESUME_REPORTS: usize = 8;

/// Palette supplied by the presenter for read-only color queries.
#[derive(Clone, Copy)]
pub struct ColorQueryPalette {
    pub ansi: [[u8; 3]; 16],
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub cursor: [u8; 3],
}

impl Default for ColorQueryPalette {
    fn default() -> Self {
        Self {
            ansi: [
                [0, 0, 0],
                [205, 0, 0],
                [0, 205, 0],
                [205, 205, 0],
                [0, 0, 238],
                [205, 0, 205],
                [0, 205, 205],
                [229, 229, 229],
                [127, 127, 127],
                [255, 0, 0],
                [0, 255, 0],
                [255, 255, 0],
                [92, 92, 255],
                [255, 0, 255],
                [0, 255, 255],
                [255, 255, 255],
            ],
            foreground: [208; 3],
            background: [18, 18, 20],
            cursor: [208; 3],
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Terminator {
    Bell,
    EscapeSt,
    C1St,
}

impl Terminator {
    fn len(self) -> usize {
        self.bytes().len()
    }

    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Bell => b"\x07",
            Self::EscapeSt => b"\x1b\\",
            Self::C1St => b"\x9c",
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
            b"4" => self.osc_indexed_color_queries(body, terminator),
            b"7" => self.osc7(body),
            // A shell prompt starts: whatever command was running has ended.
            b"133" if body.split(|byte| *byte == b';').next() == Some(b"A") => {
                self.program_status.end_command();
            }
            b"8" => self.osc8(body),
            b"9" => self.osc9(body),
            b"10" => self.osc_default_color_queries(0, body, terminator),
            b"11" => self.osc_default_color_queries(1, body, terminator),
            b"12" => self.osc_default_color_queries(2, body, terminator),
            b"22" => self.osc_pointer(body),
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
    fn osc_indexed_color_queries(&mut self, body: &[u8], terminator: Terminator) {
        let palette = self.color_query_palette;
        let mut fields = body.split(|byte| *byte == b';');
        let colors =
            std::iter::from_fn(|| fields.next().zip(fields.next())).filter_map(|(index, spec)| {
                if spec != b"?" || !index.iter().all(u8::is_ascii_digit) {
                    return None;
                }
                let index: u8 = std::str::from_utf8(index).ok()?.parse().ok()?;
                let rgb =
                    xterm_extended_rgb(index).unwrap_or_else(|| palette.ansi[usize::from(index)]);
                Some((4, Some(index), rgb))
            });
        self.reply_osc_colors(colors, terminator);
    }

    fn osc_default_color_queries(&mut self, start: usize, body: &[u8], terminator: Terminator) {
        let palette = self.color_query_palette;
        let colors = [palette.foreground, palette.background, palette.cursor];
        let queries = colors
            .into_iter()
            .enumerate()
            .skip(start)
            .zip(body.split(|b| *b == b';'))
            .filter_map(|((offset, rgb), spec)| (spec == b"?").then_some((10 + offset, None, rgb)));
        self.reply_osc_colors(queries, terminator);
    }

    fn reply_osc_colors(
        &mut self,
        queries: impl Iterator<Item = (usize, Option<u8>, [u8; 3])>,
        terminator: Terminator,
    ) {
        use std::io::Write as _;
        const MAX_REPLIES: usize = 256;
        if self.pending_replies.len() >= MAX_REPLIES {
            return;
        }
        // A complete palette fits in one slot of the bounded PTY write queue.
        let mut reply = Vec::new();
        for (number, index, [r, g, b]) in queries.take(MAX_REPLIES) {
            let _ = write!(reply, "\x1b]{number};");
            if let Some(index) = index {
                let _ = write!(reply, "{index};");
            }
            let _ = write!(reply, "rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}");
            reply.extend_from_slice(terminator.bytes());
        }
        if !reply.is_empty() {
            self.pending_replies.push(reply);
        }
    }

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
