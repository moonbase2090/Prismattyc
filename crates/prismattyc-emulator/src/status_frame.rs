// SPDX-License-Identifier: MIT
//! Count actual wire bytes before VTE can discard controls or split OSC fields.
//! Only the 7501 payload bypasses VTE; VTE still receives its introducer and terminator.
use super::{stream_parser::StreamParser, ScreenPerformer};

const PREFIX: &[u8] = b"\x1b]7501;";
const MAX_FRAME: usize = 4096;
const MAX_BODY: usize = MAX_FRAME - PREFIX.len() - 1;

#[derive(Default)]
enum Phase {
    #[default]
    Scan,
    Prefix(usize),
    Body,
    Escape,
}

#[derive(Default)]
pub(super) struct StatusFrame {
    phase: Phase,
    body: Vec<u8>,
    overflow: bool,
}

impl StatusFrame {
    pub(super) fn pending(&self) -> bool {
        !matches!(self.phase, Phase::Scan)
    }

    pub(super) fn discard_pending(&mut self) {
        self.overflow = true;
    }

    fn finish(&mut self, performer: &mut ScreenPerformer<'_, '_>, bell: bool) {
        let suffix = if bell { 1 } else { 2 };
        if !self.overflow && PREFIX.len() + self.body.len() + suffix <= MAX_FRAME {
            if self.body == b"?" {
                performer.pending_replies.push(if bell {
                    b"\x1b]7501;?\x07".to_vec()
                } else {
                    b"\x1b]7501;?\x1b\\".to_vec()
                });
            } else {
                performer.program_status.report(&self.body);
            }
        }
        self.phase = Phase::Scan;
    }

    pub(super) fn advance(
        &mut self,
        parser: &mut StreamParser,
        performer: &mut ScreenPerformer<'_, '_>,
        mut bytes: &[u8],
    ) {
        while !bytes.is_empty() {
            match self.phase {
                Phase::Scan => {
                    // Keep ordinary text and CSI sequences on the bulk parser path.
                    let Some(start) = memchr::memchr_iter(0x1b, bytes)
                        .find(|&n| bytes.get(n + 1).is_none_or(|&b| b == b']'))
                    else {
                        parser.advance(performer, bytes);
                        return;
                    };
                    parser.advance(performer, &bytes[..=start]);
                    bytes = &bytes[start + 1..];
                    self.overflow = false;
                    self.phase = Phase::Prefix(1);
                }
                Phase::Prefix(n) => {
                    let count = PREFIX[n..]
                        .iter()
                        .zip(bytes)
                        .take_while(|(a, b)| a == b)
                        .count();
                    parser.advance(performer, &bytes[..count]);
                    bytes = &bytes[count..];
                    self.phase = if n + count == PREFIX.len() {
                        self.body.clear();
                        if self.body.capacity() == 0 {
                            self.body.reserve_exact(MAX_BODY);
                        }
                        Phase::Body
                    } else if bytes.is_empty() {
                        Phase::Prefix(n + count)
                    } else {
                        Phase::Scan
                    };
                }
                Phase::Body => {
                    let n = bytes
                        .iter()
                        .position(|b| matches!(b, 7 | 0x18 | 0x1a | 0x1b))
                        .unwrap_or(bytes.len());
                    if n > MAX_BODY - self.body.len() {
                        self.overflow = true;
                    }
                    if !self.overflow {
                        self.body.extend_from_slice(&bytes[..n]);
                    }
                    bytes = &bytes[n..];
                    let Some((b, rest)) = bytes.split_first() else {
                        return;
                    };
                    parser.advance(performer, std::slice::from_ref(b));
                    bytes = rest;
                    match b {
                        7 => self.finish(performer, true),
                        0x1b => self.phase = Phase::Escape,
                        _ => self.phase = Phase::Scan,
                    }
                }
                Phase::Escape if bytes[0] == b'\\' => {
                    parser.advance(performer, &bytes[..1]);
                    bytes = &bytes[1..];
                    self.finish(performer, false);
                }
                Phase::Escape => {
                    self.overflow = false;
                    self.phase = Phase::Prefix(1);
                }
            }
        }
    }
}
