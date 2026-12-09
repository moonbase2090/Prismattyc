// SPDX-License-Identifier: MIT
//! Collect bounded OSC strings and feed the remaining stream to VTE.

use super::osc::{self, Terminator, MAX_PAYLOAD_BYTES};
use super::ParserBoundary;

#[derive(Clone, Copy)]
enum State {
    Text,
    Escape,
    Osc,
    OscEscape,
}

pub(super) struct StreamParser {
    inner: vte::Parser,
    boundary: ParserBoundary,
    continuations: u8,
    state: State,
    osc: Vec<u8>,
    osc_size: usize,
    osc_continuations: u8,
    osc_previous: u8,
}

impl StreamParser {
    pub(super) fn new() -> Self {
        Self {
            inner: vte::Parser::new(),
            boundary: ParserBoundary::default(),
            continuations: 0,
            state: State::Text,
            osc: Vec::new(),
            osc_size: 0,
            osc_continuations: 0,
            osc_previous: 0,
        }
    }

    pub(super) fn is_at_boundary(&self) -> bool {
        matches!(self.state, State::Text) && self.boundary.is_ground()
    }

    pub(super) fn advance<P: osc::Perform>(&mut self, performer: &mut P, mut bytes: &[u8]) {
        while let Some((&byte, rest)) = bytes.split_first() {
            match self.state {
                State::Text => {
                    let end = memchr::memchr(0x1b, bytes).map_or(bytes.len(), |esc| {
                        self.state = State::Escape;
                        esc + 1
                    });
                    self.advance_vte(performer, &bytes[..end]);
                    bytes = &bytes[end..];
                    continue;
                }
                State::Escape if byte == b']' => {
                    // Cancel VTE's pending ESC so it never enters its own OSC collector.
                    self.advance_vte(performer, b"\x18");
                    self.boundary = ParserBoundary::default();
                    self.state = State::Osc;
                }
                State::Escape => {
                    if matches!(byte, 0x20..=0x7e | 0x18 | 0x1a) {
                        self.state = State::Text;
                    }
                    self.advance_vte(performer, &bytes[..1]);
                }
                State::Osc => match byte {
                    0x07 => self.finish_osc(performer, Some(Terminator::Bell)),
                    0x9c if !self.is_osc_continuation(byte) => {
                        self.finish_osc(performer, Some(Terminator::C1St));
                    }
                    0x18 | 0x1a => self.finish_osc(performer, None),
                    0x1b => self.state = State::OscEscape,
                    _ => self.push_osc_byte(byte),
                },
                State::OscEscape if byte == b'\\' => {
                    self.finish_osc(performer, Some(Terminator::EscapeSt));
                }
                State::OscEscape => {
                    self.finish_osc(performer, None);
                    self.advance_vte(performer, b"\x1b");
                    self.state = State::Escape;
                    continue;
                }
            }
            bytes = rest;
        }
    }

    fn is_osc_continuation(&self, byte: u8) -> bool {
        let range = match self.osc_previous {
            0xe0 => 0xa0..=0xbf,
            0xed => 0x80..=0x9f,
            0xf0 => 0x90..=0xbf,
            0xf4 => 0x80..=0x8f,
            _ => 0x80..=0xbf,
        };
        self.osc_continuations != 0 && range.contains(&byte)
    }

    fn push_osc_byte(&mut self, byte: u8) {
        self.osc_continuations = if self.is_osc_continuation(byte) {
            self.osc_continuations - 1
        } else {
            continuation_count(byte)
        };
        self.osc_previous = byte;

        if self.osc_size > MAX_PAYLOAD_BYTES {
            return;
        }
        self.osc_size += 1;
        if self.osc_size > MAX_PAYLOAD_BYTES {
            self.osc = Vec::new();
        } else if byte >= b' ' {
            if self.osc.len() == self.osc.capacity() {
                let capacity = (self.osc.len().max(32) * 2).min(MAX_PAYLOAD_BYTES);
                self.osc.reserve_exact(capacity - self.osc.len());
            }
            self.osc.push(byte);
        }
    }

    fn finish_osc<P: osc::Perform>(&mut self, performer: &mut P, terminator: Option<Terminator>) {
        if let Some(terminator) = terminator.filter(|_| self.osc_size <= MAX_PAYLOAD_BYTES) {
            performer.osc(&self.osc, terminator);
        }
        self.osc.clear();
        self.osc_size = 0;
        self.osc_continuations = 0;
        self.osc_previous = 0;
        self.state = State::Text;
    }

    fn advance_vte<P: vte::Perform>(&mut self, performer: &mut P, mut bytes: &[u8]) {
        self.boundary.push(bytes);
        // VTE 0.15's partial-scalar lookahead can consume an ASCII byte after
        // the completed scalar. Feed only the continuation prefix individually.
        // Tracking raw bytes is conservative in OSC/DCS payloads: splitting
        // those bytes into additional calls does not change their order.
        while self.continuations != 0 {
            let Some((&byte, rest)) = bytes.split_first() else {
                return;
            };
            self.inner.advance(performer, std::slice::from_ref(&byte));
            self.continuations = if (0x80..=0xbf).contains(&byte) {
                self.continuations - 1
            } else {
                continuation_count(byte)
            };
            bytes = rest;
        }
        self.inner.advance(performer, bytes);
        self.continuations = trailing_continuations(bytes);
    }
}

fn continuation_count(byte: u8) -> u8 {
    match byte {
        0xc2..=0xdf => 1,
        0xe0..=0xef => 2,
        0xf0..=0xf4 => 3,
        _ => 0,
    }
}

fn trailing_continuations(bytes: &[u8]) -> u8 {
    // A pending scalar occupies at most three trailing bytes. An ASCII tail
    // takes one inspection; there is no additional full-buffer UTF-8 scan.
    for (seen, &byte) in bytes.iter().rev().take(3).enumerate() {
        if !(0x80..=0xbf).contains(&byte) {
            return continuation_count(byte).saturating_sub(seen as u8);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sink;
    impl vte::Perform for Sink {}
    impl osc::Perform for Sink {
        fn osc(&mut self, _: &[u8], _: Terminator) {}
    }

    #[derive(Default)]
    struct Capture {
        osc_lengths: Vec<usize>,
        text: String,
    }

    impl vte::Perform for Capture {
        fn print(&mut self, c: char) {
            self.text.push(c);
        }
    }

    impl osc::Perform for Capture {
        fn osc(&mut self, payload: &[u8], _: Terminator) {
            self.osc_lengths.push(payload.len());
        }
    }

    #[test]
    fn osc_discards_overflow_and_recovers_without_retaining_the_stream() {
        let mut parser = StreamParser::new();
        let mut capture = Capture::default();
        let chunk = [b'x'; 8192];
        parser.advance(&mut capture, b"\x1b]");
        for _ in 0..(1024 * 1024 / chunk.len()) {
            parser.advance(&mut capture, &chunk);
        }
        assert!(!parser.is_at_boundary());
        parser.advance(&mut capture, b"\x07");
        assert_eq!(capture.osc_lengths, [1024 * 1024]);

        parser.advance(&mut capture, b"\x1b]");
        for _ in 0..(100 * 1024 * 1024 / chunk.len()) {
            parser.advance(&mut capture, &chunk);
            assert!(parser.osc.capacity() <= 1024 * 1024);
            assert!(capture.text.is_empty());
        }
        assert!(!parser.is_at_boundary());
        parser.advance(&mut capture, b"\x1b]2;restored\x1b\\visible");
        assert_eq!(capture.osc_lengths, [1024 * 1024, 10]);
        assert_eq!(capture.text, "visible");
        assert!(parser.is_at_boundary());

        parser.advance(&mut capture, b"\x1b]");
        for _ in 0..=(1024 * 1024 / chunk.len()) {
            parser.advance(&mut capture, &chunk);
        }
        parser.advance(&mut capture, b"\x07visible");
        assert_eq!(capture.osc_lengths, [1024 * 1024, 10]);
        assert_eq!(capture.text, "visiblevisible");
    }

    #[test]
    fn osc_generated_streams_keep_only_complete_payloads_within_the_limit() {
        let mut rng: u32 = 0x7777577;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            rng
        };
        for size in [0, 1, 97, 4096, 1024 * 1024 - 1, 1024 * 1024 + 1] {
            let mut parser = StreamParser::new();
            let mut capture = Capture::default();
            parser.advance(&mut capture, b"\x1b]");
            let mut chunk = [0; 4096];
            let mut left = size;
            while left > 0 {
                let len = (1 + next() as usize % chunk.len()).min(left);
                for byte in &mut chunk[..len] {
                    *byte = (0x20 + next() % 0xe0) as u8;
                    if *byte == 0x9c {
                        *byte = b';';
                    }
                }
                parser.advance(&mut capture, &chunk[..len]);
                assert!(parser.osc.capacity() <= 1024 * 1024);
                left -= len;
            }
            parser.advance(&mut capture, b"\x07!");
            assert_eq!(capture.text, "!");
            if size <= 1024 * 1024 {
                assert_eq!(capture.osc_lengths, [size]);
            } else {
                assert!(capture.osc_lengths.is_empty());
            }
        }
    }

    #[test]
    fn pending_prefix_returns_to_bulk_at_each_scalar_boundary() {
        for text in ["¢", "߿", "ࠀ", "€", "\u{ffff}", "𐀀", "😀", "\u{10ffff}"] {
            let bytes = text.as_bytes();
            for split in 1..bytes.len() {
                let mut parser = StreamParser::new();
                parser.advance(&mut Sink, &bytes[..split]);
                assert_eq!(parser.continuations as usize, bytes.len() - split);
                parser.advance(&mut Sink, &[]);
                assert_eq!(parser.continuations as usize, bytes.len() - split);
                for (index, byte) in bytes[split..].iter().enumerate() {
                    parser.advance(&mut Sink, std::slice::from_ref(byte));
                    assert_eq!(
                        parser.continuations as usize,
                        bytes.len() - split - index - 1
                    );
                }
                parser.advance(&mut Sink, b"plain ASCII");
                assert_eq!(parser.continuations, 0);
            }
        }
        let mut parser = StreamParser::new();
        for byte in 0..=0x7f {
            parser.advance(&mut Sink, &[byte]);
            assert_eq!(parser.continuations, 0);
        }
    }
}
