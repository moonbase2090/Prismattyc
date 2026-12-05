// SPDX-License-Identifier: MIT
//! Pane-local, untrusted display hints from the Program Status Protocol.

use std::collections::VecDeque;

use base64::{
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
    Engine as _,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Permission,
    Question,
    Auth,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramRecord {
    /// The empty string identifies the root.
    pub id: String,
    pub state: ProgramState,
    pub kind: Option<BlockKind>,
    pub progress: Option<u8>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

/// Oldest update first. Reading a record does not extend its lifetime.
#[derive(Default)]
pub struct ProgramStatus {
    records: VecDeque<ProgramRecord>,
}

const MAX_RECORDS: usize = 256;

impl ProgramStatus {
    pub fn records(&self) -> impl ExactSizeIterator<Item = &ProgramRecord> {
        self.records.iter()
    }

    pub fn get(&self, id: &str) -> Option<&ProgramRecord> {
        self.records.iter().find(|record| record.id == id)
    }

    pub fn effective_app(&self, mut id: &str) -> Option<&str> {
        loop {
            if let Some(app) = self.get(id).and_then(|record| record.app.as_deref()) {
                return Some(app);
            }
            if id.is_empty() {
                return None;
            }
            id = id.rsplit_once('/').map_or("", |(parent, _)| parent);
        }
    }

    pub(crate) fn end_command(&mut self) {
        self.records.retain(|record| {
            !matches!(record.state, ProgramState::Working | ProgramState::Blocked)
        });
    }

    pub(crate) fn report(&mut self, body: &[u8]) {
        match parse(body) {
            Some(Update::Clear("")) => self.records.clear(),
            Some(Update::Clear(id)) => self.records.retain(|record| {
                record.id != id
                    && !record
                        .id
                        .strip_prefix(id)
                        .is_some_and(|rest| rest.starts_with('/'))
            }),
            Some(Update::Set(record)) => {
                if let Some(index) = self
                    .records
                    .iter()
                    .position(|previous| previous.id == record.id)
                {
                    self.records.remove(index);
                } else if self.records.len() == MAX_RECORDS {
                    self.records.pop_front();
                }
                self.records.push_back(record);
            }
            None => {}
        }
    }
}

enum Update<'a> {
    Clear(&'a str),
    Set(ProgramRecord),
}

fn is_segment(text: &str) -> bool {
    (1..=32).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
}

fn decoded(value: &str, max_bytes: usize) -> Option<String> {
    let bytes = if value.ends_with('=') {
        STANDARD.decode(value)
    } else {
        STANDARD_NO_PAD.decode(value)
    }
    .ok()?;
    if bytes.len() > max_bytes {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    (!text.chars().any(char::is_control)).then_some(text)
}

fn parse(body: &[u8]) -> Option<Update<'_>> {
    let body = std::str::from_utf8(body).ok()?;
    let mut state = "";
    let mut id = None;
    let mut kind = "";
    let mut progress = "";
    let mut app = None;
    let mut msg = None;
    let mut title = None;
    for pair in body.split(':') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let key = key.trim_ascii();
        let value = value.trim_ascii();
        if key.len() > 16 {
            return None;
        }
        if !key.bytes().all(|b| b.is_ascii_lowercase()) {
            continue;
        }
        match key {
            "id" if value.len() > 128
                || value.split('/').count() > 8
                || value.split('/').any(|part| part.len() > 32) =>
            {
                return None
            }
            "msg" if value.len() > 2732 => return None,
            "title" if value.len() > 256 => return None,
            "app" if value.len() > 32 => return None,
            _ => {}
        }
        let valid = value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(&b));
        if !valid && !matches!(key, "id" | "msg" | "title") {
            continue;
        }
        match key {
            "state" => state = value,
            "id" => id = Some(value),
            "kind" => kind = value,
            "progress" => progress = value,
            "app" => app = Some(value),
            "msg" => msg = Some(decoded(value, 2048)?),
            "title" => title = Some(decoded(value, 192)?),
            _ => {}
        }
    }
    if id.is_some_and(|id| !id.split('/').all(is_segment)) {
        return None;
    }
    let id = id.unwrap_or("");
    let state = match state {
        "clear" => return Some(Update::Clear(id)),
        "idle" => ProgramState::Idle,
        "working" => ProgramState::Working,
        "done" => ProgramState::Done,
        "blocked" => ProgramState::Blocked,
        "error" => ProgramState::Error,
        _ => return None,
    };
    let kind = match (state, kind) {
        (ProgramState::Blocked, "auth") => Some(BlockKind::Auth),
        (ProgramState::Blocked, "permission") => Some(BlockKind::Permission),
        (ProgramState::Blocked, "question") => Some(BlockKind::Question),
        _ => None,
    };
    let progress = if matches!(state, ProgramState::Working | ProgramState::Blocked)
        && progress.bytes().all(|b| b.is_ascii_digit())
    {
        progress.parse::<u8>().ok().filter(|n| *n <= 100)
    } else {
        None
    };
    Some(Update::Set(ProgramRecord {
        id: id.to_owned(),
        state,
        kind,
        progress,
        app: app.filter(|app| is_segment(app)).map(str::to_owned),
        title,
        msg,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Emulator;

    fn report(terminal: &mut Emulator, body: &str) {
        terminal.feed(format!("\x1b]7501;{body}\x07").as_bytes());
    }

    #[test]
    fn examples_replace_records_and_resolve_app_at_read_time() {
        let mut term = Emulator::new(10, 2, 0);
        for (id, state, kind, progress) in [
            ("", "working", None, Some(50)),
            (
                "build/test",
                "blocked",
                Some(BlockKind::Permission),
                Some(50),
            ),
            ("build/lint", "done", None, None),
            ("docs", "idle", None, None),
            ("jobs", "error", None, None),
        ] {
            let key = if id.is_empty() {
                String::new()
            } else {
                format!("id={id}:")
            };
            report(
                &mut term,
                &format!(
                    "{key}state={state}:kind=permission:progress=50:msg=Y2hlY2s:title=VGVzdA=="
                ),
            );
            let r = term.program_status().get(id).unwrap();
            assert_eq!(
                (r.kind, r.progress, r.msg.as_deref(), r.title.as_deref()),
                (kind, progress, Some("check"), Some("Test"))
            );
        }
        report(
            &mut term,
            " state = working : app = builder : bad : newkey=opaque : progress=20:progress=75",
        );
        assert_eq!(term.program_status().get("").unwrap().progress, Some(75));
        assert_eq!(term.program_status().get("").unwrap().msg, None);
        assert_eq!(
            term.program_status().effective_app("build/test"),
            Some("builder")
        );
        report(&mut term, "id=build:state=idle:app=worker");
        assert_eq!(
            term.program_status().effective_app("build/test"),
            Some("worker")
        );
        report(&mut term, "id=build:state=idle");
        assert_eq!(
            term.program_status().effective_app("build/test"),
            Some("builder")
        );
        report(
            &mut term,
            "id=builder:state=blocked:kind=unknown:progress=101",
        );
        let r = term.program_status().get("builder").unwrap();
        assert_eq!((r.progress, r.kind), (None, None));
        report(&mut term, "id=build:state=clear");
        assert!(term.program_status().get("build/test").is_none());
        assert!(term.program_status().get("build").is_none());
        assert!(term.program_status().get("builder").is_some());
        report(&mut term, "state=clear");
        assert_eq!(term.program_status().records().len(), 0);
    }

    #[test]
    fn rejected_reports_preserve_the_previous_root() {
        let mut term = Emulator::new(10, 2, 0);
        report(&mut term, "state=error:msg=b2xk");
        for bad in [
            "state=clear:id=", "state=done:id=/x", "state=done:id=a//z", "state=done:id=bad%name",
            "state=done:id=bad,name", "state=done:id=a/b/c/d/e/f/g/h/i",
            "state=ready","app=unknown","state=done:msg=12345","state=clear:msg=eA=x",
            "state=done:title=woU=", "state=done:title=fw==", "state=done:msg=AA==",
            "state=done:msg=/w==", "state=done:msg=QQ=Z", "state=clear:msg=Cg==",
            "state=done:msg=Zm9v!", "state=done:a1234567890123456=x",
            "state=done;one;two;three;four;five;six;seven;eight;nine;ten;eleven;twelve;thirteen;fourteen;fifteen;sixteen"
        ] {
            report(&mut term,bad);
            assert_eq!(term.program_status().get("").unwrap().msg.as_deref(),Some("old"),"{bad}");
            assert_eq!(term.program_status().records().len(),1);
        }
        term.feed(b"\x1b]7501;state=done:msg=\xff\x07");
        assert_eq!(
            term.program_status().get("").unwrap().state,
            ProgramState::Error
        );
    }

    #[test]
    fn physical_frame_limits_and_text_limits_are_atomic() {
        for end in ["\x07", "\x1b\\"] {
            let mut term = Emulator::new(10, 2, 0);
            let header = "\x1b]7501;state=done:x=";
            let pad = "a".repeat(4096 - header.len() - end.len());
            term.feed(format!("{header}{pad}{end}").as_bytes());
            assert_eq!(
                term.program_status().get("").unwrap().state,
                ProgramState::Done
            );
            report(&mut term, "state=idle");
            term.feed(format!("{header}{pad}a{end}").as_bytes());
            assert_eq!(
                term.program_status().get("").unwrap().state,
                ProgramState::Idle
            );
        }
        let mut term = Emulator::new(10, 2, 0);
        for (key, cap) in [("msg", 2048), ("title", 192)] {
            let encoded = STANDARD.encode(vec![b'x'; cap]);
            report(&mut term, &format!("state=done:{key}={encoded}"));
            assert_eq!(
                term.program_status().get("").unwrap().state,
                ProgramState::Done
            );
            for bad in [format!("{encoded}A"), STANDARD.encode(vec![b'x'; cap + 1])] {
                report(&mut term, &format!("state=clear:{key}={bad}"));
                assert_eq!(
                    term.program_status().get("").unwrap().state,
                    ProgramState::Done
                );
            }
        }
        let segment = "a".repeat(32);
        let id = format!("{segment}/{segment}/{segment}/{}", "b".repeat(29));
        for valid in [&id, &"a/b/c/d/e/f/g/h".to_string()] {
            report(
                &mut term,
                &format!("state=done:id={valid}:app={segment}:abcdefghijklmnop=value"),
            );
            assert_eq!(
                term.program_status().get(valid).unwrap().app.as_deref(),
                Some(segment.as_str())
            );
        }
        for invalid in [
            format!("id={id}x"),
            format!("id={segment}x"),
            format!("app={segment}x"),
            "abcdefghijklmnopq=x".to_owned(),
        ] {
            report(&mut term, &format!("state=clear:{invalid}"));
            assert!(term.program_status().get("").is_some());
        }
    }

    #[test]
    fn split_queries_reports_and_cancellation_preserve_order() {
        for end in ["\x1b\\", "\x07"] {
            let query = format!("\x1b]7501;?{end}");
            let stream = format!("\x1b]7501;state=done:msg=cHJpdmF0ZQ{end}{query}");
            for stride in [1, 2, 3, 5, 11, stream.len()] {
                let mut term = Emulator::new(10, 2, 0);
                for part in stream.as_bytes().chunks(stride) {
                    term.feed(part);
                }
                assert_eq!(term.take_pending_replies(), vec![query.as_bytes().to_vec()]);
                assert_eq!(
                    term.program_status().get("").unwrap().msg.as_deref(),
                    Some("private")
                );
            }
        }
        let mut term = Emulator::new(10, 2, 0);
        term.feed(b"\x1b]7501;state=done\x1b");
        assert_eq!(term.program_status().records().len(), 0);
        term.feed(b"]7501;state=working\x18\x1b]7501;?\x1a");
        assert_eq!(term.program_status().records().len(), 0);
        assert!(term.take_pending_replies().is_empty());
    }

    #[test]
    fn lifetime_tracks_prompt_exit_and_reset_without_following_screen_switches() {
        let mut term = Emulator::new(10, 2, 0);
        for state in ["working", "blocked", "error", "done", "idle"] {
            report(&mut term, &format!("state={state}:id={state}"));
        }
        term.feed(b"\x1b[?1049h\x1b[!p\x1b[?1049l");
        assert_eq!(term.program_status().records().len(), 5);
        term.feed(b"\x1b]133;A\x1b\\");
        assert_eq!(
            term.program_status()
                .records()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>(),
            ["error", "done", "idle"]
        );
        report(&mut term, "id=working:state=working");
        report(&mut term, "id=blocked:state=blocked");
        term.program_exited();
        assert_eq!(term.program_status().records().len(), 3);
        assert!(term.program_status().get("done").is_some());
        assert!(term.program_status().get("error").is_some());
        let restored = Emulator::import_state(term.export_state().unwrap()).unwrap();
        assert_eq!(restored.program_status().records().len(), 0);
        term.feed(b"\x1bc");
        assert_eq!(term.program_status().records().len(), 0);
    }

    #[test]
    fn legacy_progress_cannot_replace_status_or_raise_attention() {
        let mut term = Emulator::new(10, 2, 0);
        report(&mut term, "state=blocked:kind=question:progress=21");
        term.feed(b"\x1b]9;4;1;80\x07");
        let record = term.program_status().get("").unwrap();
        assert_eq!(
            (record.state, record.kind, record.progress),
            (ProgramState::Blocked, Some(BlockKind::Question), Some(21))
        );
        assert!(term.take_pending_attention().is_none());
        term.feed(b"\x1bc\x1b]9;4;0\x07");
        assert!(term.program_status().get("").is_none());
        assert!(term.take_pending_attention().is_none());
    }

    #[test]
    fn random_partitions_preserve_complete_reports_and_wire_query_order() {
        let wire=b"OK\x1b]7501;state=blocked:kind=auth:progress=100:id=download\x1b\\\x1b]7501;?\x07\x1b]7501;state=done:unknown=too;many;fields;to;fit;in;the;vte;osc;parameter;table;but;the;rest;is;read:msg=cmVhZHk\x07\x1b]7501;?\x1b\\";
        for initial_seed in 0..48 {
            let mut seed = initial_seed as u32;
            let mut term = Emulator::new(16, 2, 0);
            let mut left = &wire[..];
            while !left.is_empty() {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let (chunk, rest) = left.split_at((1 + (seed % 19) as usize).min(left.len()));
                term.feed(chunk);
                left = rest;
            }
            assert_eq!(
                term.take_pending_replies(),
                [b"\x1b]7501;?\x07".to_vec(), b"\x1b]7501;?\x1b\\".to_vec()]
            );
            let download = term.program_status().get("download").unwrap();
            assert_eq!(
                (download.kind, download.progress),
                (Some(BlockKind::Auth), Some(100))
            );
            assert_eq!(
                term.program_status().get("").unwrap().msg.as_deref(),
                Some("ready")
            );
        }
    }

    #[test]
    fn oversized_stream_cannot_commit_a_prefix_or_hide_following_output() {
        let mut term = Emulator::new(16, 2, 0);
        report(&mut term, "state=done:msg=b2xk");
        term.feed(b"\x1b]7501;state=clear:ignored=");
        for _ in 0..100 {
            term.feed(&[b'x'; 1024]);
        }
        term.feed(b"\x1b\\X");
        assert_eq!(
            term.program_status().get("").unwrap().msg.as_deref(),
            Some("old")
        );
        assert_eq!(term.screen().cursor().column, 1);
        report(&mut term, "state=clear");
        assert_eq!(term.program_status().records().len(), 0);
    }

    #[test]
    fn eviction_follows_updates_and_arbitrary_chunking_stays_bounded() {
        let mut term = Emulator::new(10, 2, 0);
        for n in 0..256 {
            report(&mut term, &format!("state=done:id={n}"));
        }
        report(&mut term, "state=error:id=0");
        report(&mut term, "state=idle:id=256");
        assert_eq!(term.program_status().records().len(), 256);
        assert_eq!(
            term.program_status().get("0").unwrap().state,
            ProgramState::Error
        );
        assert!(term.program_status().get("1").is_none());
        let mut seed = 13u32;
        for _ in 0..1500 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let report = format!("\x1b]7501;id={seed}:state=done\x1b\\");
            for chunk in report.as_bytes().chunks((seed % 17 + 1) as usize) {
                term.feed(chunk);
            }
            assert!(term.program_status().get(&seed.to_string()).is_some());
            term.feed(b"\x1b]7501;");
            term.feed(&seed.to_le_bytes());
            term.feed(b"\x07");
            assert!(term.program_status().records().len() <= 256);
        }
    }
}
