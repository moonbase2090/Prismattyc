// SPDX-License-Identifier: MIT
//! OSC 7577 program resume.
//!
//! A program in a pane can tell the pmux server how to start it again after a
//! restart. The server gives each local pane's first process a random token in
//! `OSC7577_TOKEN`. The program writes `ESC ] 7577 ; body ST` where the body is
//! `key=value` pairs joined by `:` and ends with `:mac=` and the lowercase hex
//! SHA-256 of the body before that suffix, a `:` and the token. Output from
//! anything without the token (a `cat` of a file, a remote host) cannot make a
//! record.
//!
//! This module checks reports and keeps one record per pane. Resuming still
//! starts a new process; nothing is handed over from the old one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Environment variable that carries a pane's token.
pub(crate) const TOKEN_ENV: &str = "OSC7577_TOKEN";
/// A report whose time is further than this from the server clock is ignored.
pub(crate) const TIME_WINDOW_SECS: u64 = 60;
/// An owner that exited this recently still counts as running, so a program
/// that quit a moment before the server stopped is still resumed.
pub(crate) const OWNER_EXIT_GRACE_SECS: u64 = 2;
/// A resumed program has to stay up this long before its record may be
/// resumed again. A resume that crashes or is cut short is not retried.
pub(crate) const RESUME_SETTLE_SECS: u64 = 10;
/// Per-pane memory of the last accepted time for each reporting pid.
const MAX_TRACKED_PIDS: usize = 64;
/// Keys this server implements, for `need`.
const IMPLEMENTED_KEYS: &[&str] = &["pid", "time", "mac", "argv", "cwd", "clear", "need"];
/// Programs resumed without asking when `[mux] resume_trusted` is unset:
/// editors and Git interfaces, which reopen files or a repository, and the
/// agent CLIs that ship as native executables, which continue a session.
/// Some editors run commands given as arguments (`nvim -c`, `emacs --eval`)
/// and agent CLIs have flags that turn off their permission prompts, so
/// while this list is in use `argument_refusal` holds back such arguments.
/// A name matches the verified executable's file name or, for a command
/// that resolves to it, the command's own name (installers keep the real
/// file under a versioned name behind a link called `claude`); never an
/// interpreter (`INTERPRETERS`), so a script run through `node` is not one
/// of them.
pub(crate) const DEFAULT_TRUSTED: &[&str] = &[
    "nvim",
    "vim",
    "hx",
    "emacs",
    "kak",
    "micro",
    "lazygit",
    "tig",
    "claude",
    "codex",
    "kiro-cli",
    "cursor-agent",
    "gemini",
    "agy",
    "grok",
];

/// Executables that run a script they are given: a command name that
/// resolves to one of these is never trusted by its own name.
const INTERPRETERS: &[&str] = &[
    "sh",
    "bash",
    "dash",
    "zsh",
    "fish",
    "ksh",
    "csh",
    "tcsh",
    "env",
    "node",
    "nodejs",
    "bun",
    "deno",
    "python",
    "python2",
    "python3",
    "ruby",
    "perl",
    "php",
    "lua",
    "java",
    "pwsh",
    "pypy",
    "osascript",
    "tclsh",
];

/// Whether `name` is an interpreter, with or without a version suffix
/// (`python3.12`, `perl5.34`, `ruby3.3`).
fn is_interpreter(name: &str) -> bool {
    let base = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    INTERPRETERS.contains(&name) || (!base.is_empty() && INTERPRETERS.contains(&base))
}

/// What an editor's arguments may not carry when the default list trusts it.
struct ArgumentRule {
    /// Flags refused whatever follows (`--flag value`, `--flag=value`, and
    /// for a one-letter flag `-cvalue`).
    flags: &'static [&'static str],
    /// Refuse `+command` (`+123` for a line number stays).
    plus_commands: bool,
}

const VIM_RULE: ArgumentRule = ArgumentRule {
    flags: &[
        "-c",
        "--cmd",
        "-u",
        "-U",
        "-s",
        "--listen",
        "--server",
        "--remote-expr",
        "--remote-send",
    ],
    plus_commands: true,
};
const EMACS_RULE: ArgumentRule = ArgumentRule {
    flags: &[
        "--eval",
        "-eval",
        "--execute",
        "-execute",
        "--funcall",
        "-funcall",
        "-f",
        "--load",
        "-load",
        "-l",
        "--script",
        "-script",
    ],
    plus_commands: false,
};
const KAK_RULE: ArgumentRule = ArgumentRule {
    flags: &["-e", "-E"],
    plus_commands: false,
};
/// The arguments an agent CLI is replayed with: a resume of a session and
/// little else. Anything not listed is refused while the default list is in
/// use, so a prompt, a permission flag, a config override or a new flag a
/// release adds is not replayed.
struct AgentShape {
    /// A first argument that may start a resume (`codex resume <id>`).
    words: &'static [&'static str],
    /// Flags that take no value.
    flags: &'static [&'static str],
    /// Flags that take one plain value (an id, a model, a directory); the
    /// value may be left off.
    value_flags: &'static [&'static str],
}

const CLAUDE_SHAPE: AgentShape = AgentShape {
    words: &[],
    flags: &["--continue", "-c", "--fork-session"],
    value_flags: &["--resume", "-r", "--session-id", "--model"],
};
const CODEX_SHAPE: AgentShape = AgentShape {
    words: &["resume"],
    flags: &["--last"],
    value_flags: &["-C", "--cd", "-m", "--model"],
};
const CURSOR_SHAPE: AgentShape = AgentShape {
    words: &[],
    flags: &["--continue"],
    value_flags: &["--resume", "--model", "-m"],
};
const KIRO_SHAPE: AgentShape = AgentShape {
    words: &["chat"],
    flags: &["--resume"],
    value_flags: &["--resume-id", "--model"],
};
const GEMINI_SHAPE: AgentShape = AgentShape {
    words: &[],
    flags: &[],
    value_flags: &["--resume", "-r", "--model", "-m"],
};
const GROK_SHAPE: AgentShape = AgentShape {
    words: &[],
    flags: &["--continue", "-c"],
    value_flags: &["--resume", "-r", "--session-id", "--model", "-m"],
};
const AGY_SHAPE: AgentShape = AgentShape {
    words: &[],
    flags: &["-c", "--continue"],
    value_flags: &["--conversation", "--model"],
};

fn agent_shape(name: &str) -> Option<&'static AgentShape> {
    Some(match name {
        "claude" => &CLAUDE_SHAPE,
        "codex" => &CODEX_SHAPE,
        "cursor-agent" => &CURSOR_SHAPE,
        "kiro-cli" => &KIRO_SHAPE,
        "gemini" => &GEMINI_SHAPE,
        "grok" => &GROK_SHAPE,
        "agy" => &AGY_SHAPE,
        _ => return None,
    })
}

/// A value an agent resume carries: an id, a model name or a directory, one
/// word, not a flag and not a sentence.
fn plain_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@+~-".contains(&b))
}

/// Why an agent CLI's arguments are not replayed, if they are more than a
/// resume of a session.
fn agent_refusal(shape: &AgentShape, args: &[String]) -> Option<&'static str> {
    const REASON: &str =
        "an argument is not part of resuming a session, which the default list does not replay";
    let mut index = 0;
    let mut first = true;
    while index < args.len() {
        let arg = args[index].as_str();
        index += 1;
        if arg.starts_with('-') {
            let (flag, attached) = match arg.split_once('=') {
                Some((flag, value)) => (flag, Some(value)),
                None => (arg, None),
            };
            if attached.is_none() && shape.flags.contains(&flag) {
                first = false;
                continue;
            }
            // `-Cdir` carries the value in the same argument.
            let short = shape.value_flags.iter().find(|candidate| {
                candidate.len() == 2
                    && !candidate.starts_with("--")
                    && flag.len() > 2
                    && flag.starts_with(**candidate)
            });
            let (flag, attached) = match short {
                Some(candidate) if attached.is_none() => (*candidate, Some(&arg[2..])),
                _ => (flag, attached),
            };
            if !shape.value_flags.contains(&flag) {
                return Some(REASON);
            }
            match attached {
                Some(value) if plain_value(value) => {}
                Some(_) => return Some(REASON),
                None => {
                    if let Some(next) = args.get(index).filter(|next| !next.starts_with('-')) {
                        if !plain_value(next) {
                            return Some(REASON);
                        }
                        index += 1;
                    }
                }
            }
            first = false;
        } else if first && shape.words.contains(&arg) {
            first = false;
            // The session id of `codex resume <id>`.
            if let Some(next) = args.get(index).filter(|next| !next.starts_with('-')) {
                if !plain_value(next) {
                    return Some(REASON);
                }
                index += 1;
            }
        } else {
            return Some(REASON);
        }
    }
    None
}

/// The argument rule of an editor, by name.
fn argument_rule(name: &str) -> Option<&'static ArgumentRule> {
    Some(match name {
        "nvim" | "vim" => &VIM_RULE,
        "emacs" => &EMACS_RULE,
        "kak" => &KAK_RULE,
        _ => return None,
    })
}

/// Why a record's arguments are not replayed, if `name`'s rule refuses them.
/// `args` are the arguments after the program.
pub(crate) fn argument_refusal(name: &str, args: &[String]) -> Option<&'static str> {
    if let Some(shape) = agent_shape(name) {
        return agent_refusal(shape, args);
    }
    let rule = argument_rule(name)?;
    let matches = |arg: &str, flag: &str| {
        arg == flag
            || arg.strip_prefix(flag).is_some_and(|rest| {
                rest.starts_with('=') || (flag.len() == 2 && !flag.starts_with("--"))
            })
    };
    for arg in args {
        if arg == "--" {
            break;
        }
        if rule.plus_commands
            && arg
                .strip_prefix('+')
                .is_some_and(|rest| rest.chars().next().is_some_and(|c| !c.is_ascii_digit()))
        {
            return Some("an argument runs a command, which the default list does not replay");
        }
        if rule.flags.iter().any(|flag| matches(arg, flag)) {
            return Some(
                "an argument runs code or widens access, which the default list does not replay",
            );
        }
    }
    None
}

/// A fresh random token: 32 bytes as 43 characters of `[A-Za-z0-9_-]`.
pub(crate) fn new_token() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| anyhow::anyhow!("program resume token: {error}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// Remove a token this process inherited from the terminal it runs in, so no
/// child sees it. Call before starting threads.
pub fn forget_inherited_token() {
    std::env::remove_var(TOKEN_ENV);
}

/// Seconds since the Unix epoch.
pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// The server's policy, read from the config file once per process.
pub(crate) fn policy() -> &'static ResumePolicy {
    static POLICY: std::sync::OnceLock<ResumePolicy> = std::sync::OnceLock::new();
    POLICY.get_or_init(ResumePolicy::load)
}

/// Whether a pane running `program` reaches another machine, so it gets no
/// token: ssh, mosh and rsh.
pub(crate) fn reaches_another_machine(program: &str) -> bool {
    let name = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase();
    matches!(
        name.strip_suffix(".exe").unwrap_or(&name),
        "ssh" | "mosh" | "rsh"
    )
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_PMUX: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// The `pmux` installed next to this server.
pub(crate) fn pmux_executable() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(path) = TEST_PMUX.with(|path| path.borrow().clone()) {
        return Some(path);
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| crate::executable::sibling(&exe, &["pmux"]))
}

/// The fixed text typed into a restored pane's shell to start its resume:
/// the quoted path of `pmux`, `resume-run` and the one-time id. Nothing from
/// the record is in it. None when the path cannot be quoted for a shell.
pub(crate) fn handoff_command(pmux: &Path, id: &str) -> Option<String> {
    let path = pmux.to_str()?;
    if path.contains(['\'', '\n', '\r'])
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(format!("'{path}' resume-run {id}"))
}

/// The process that made a record. A different start time on the same pid
/// is a different process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeOwner {
    pub pid: u32,
    pub start: u64,
}

/// What the pmux server starts when it restores the pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeRecord {
    /// The command. Element 0 is a bare command name or an absolute path.
    pub argv: Vec<String>,
    /// Absolute directory to start in, when the program reported one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// The report's time, in seconds since the Unix epoch.
    pub reported_at: u64,
    /// The process that reported. None after a restore, until the resumed
    /// program starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ResumeOwner>,
    /// User that ran the owner when the report was accepted.
    pub uid: u32,
    /// The executable the owner was last seen running. A report only names a
    /// command; this is what binds it to a real program. Updated each time the
    /// owner is checked, so a wrapper that reports and then runs its target
    /// is bound once the target runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_exe: Option<PathBuf>,
    /// Why the last restore did not resume this record, for display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_resumed: Option<String>,
    /// Set when a resume starts, cleared once the program has stayed up for
    /// [`RESUME_SETTLE_SECS`]. A set flag at the next restore means the last
    /// resume failed or crashed, so it is not run again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub attempted: bool,
    #[serde(skip)]
    exited_at: Option<u64>,
    #[serde(skip)]
    started_at: Option<u64>,
}

impl ResumeRecord {
    /// The command for display: each argument quoted with control and
    /// format characters escaped, so it cannot hide what it runs.
    pub fn display(&self) -> String {
        self.argv
            .iter()
            .map(|arg| format!("{arg:?}"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// What a report body did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Not provably from a token holder, or stale: change nothing.
    Ignored(&'static str),
    /// From a token holder but refused. The owner's record is removed.
    Rejected {
        pid: Option<u32>,
        reason: &'static str,
    },
    Clear {
        pid: u32,
        time: u64,
    },
    Set {
        pid: u32,
        time: u64,
        argv: Vec<String>,
        cwd: Option<PathBuf>,
    },
}

/// Check one report body against `token`. The MAC is checked before anything
/// else is read. `last_time` gives the last accepted time for a pid.
#[cfg(test)]
pub(crate) fn check(
    body: &[u8],
    token: &str,
    now: u64,
    last_time: impl Fn(u32) -> Option<u64>,
) -> Verdict {
    let Some(message) = message_with_valid_mac(body, token) else {
        return Verdict::Ignored("missing or wrong mac");
    };
    check_message(message, now, last_time)
}

fn check_message(message: &[u8], now: u64, last_time: impl Fn(u32) -> Option<u64>) -> Verdict {
    // A pair without `=` keeps an empty key, so the strict pass rejects it.
    let pairs: Vec<(&[u8], &[u8])> = message
        .split(|byte| *byte == b':')
        .map(|pair| match pair.iter().position(|byte| *byte == b'=') {
            Some(at) => (&pair[..at], &pair[at + 1..]),
            None => (&[][..], pair),
        })
        .collect();
    let first = |key: &[u8]| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    let Some(time) = first(b"time").and_then(decimal::<u64>) else {
        return Verdict::Ignored("no usable time");
    };
    if now.abs_diff(time) > TIME_WINDOW_SECS {
        return Verdict::Ignored("time outside the window");
    }
    let pid = first(b"pid").and_then(decimal::<u32>);
    if let Some(pid) = pid {
        if last_time(pid).is_some_and(|last| time < last) {
            return Verdict::Ignored("older than the last accepted report");
        }
    }
    let reject = |reason| Verdict::Rejected { pid, reason };
    let mut seen = BTreeMap::new();
    for (key, value) in &pairs {
        if key.is_empty() || !key.iter().all(u8::is_ascii_lowercase) {
            return reject("malformed key");
        }
        if !value.iter().all(|byte| value_byte(*byte)) {
            return reject("malformed value");
        }
        if seen.insert(*key, *value).is_some() {
            return reject("repeated key");
        }
    }
    let Some(pid) = pid else {
        return reject("no usable pid");
    };
    if let Some(need) = seen.get(&b"need"[..]) {
        for key in need.split(|byte| *byte == b',') {
            if !IMPLEMENTED_KEYS.iter().any(|known| known.as_bytes() == key) {
                return reject("needs a key this server does not implement");
            }
        }
    }
    let clear = seen.get(&b"clear"[..]);
    let argv = seen.get(&b"argv"[..]);
    match (argv, clear) {
        (Some(_), Some(_)) => reject("both argv and clear"),
        (None, None) => reject("neither argv nor clear"),
        (None, Some(value)) if *value == b"1" => Verdict::Clear { pid, time },
        (None, Some(_)) => reject("clear must be 1"),
        (Some(argv), None) => {
            let Some(argv) = decode_argv(argv) else {
                return reject("argv is not a valid command");
            };
            let cwd = match seen.get(&b"cwd"[..]) {
                None => None,
                Some(value) => match decode_text(value).map(PathBuf::from) {
                    Some(path) if path.is_absolute() => Some(path),
                    _ => return reject("cwd is not an absolute path"),
                },
            };
            Verdict::Set {
                pid,
                time,
                argv,
                cwd,
            }
        }
    }
}

/// The body before `:mac=` when the MAC is last, well formed and correct.
fn message_with_valid_mac<'a>(body: &'a [u8], token: &str) -> Option<&'a [u8]> {
    const SUFFIX: &[u8] = b":mac=";
    let split = body.len().checked_sub(SUFFIX.len() + 64)?;
    let (message, tail) = body.split_at(split);
    let mac = tail.strip_prefix(SUFFIX)?;
    if !mac
        .iter()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let expected = mac_hex(message, token);
    constant_time_eq(expected.as_bytes(), mac).then_some(message)
}

/// Lowercase hex SHA-256 of `message`, `:` and `token`.
pub(crate) fn mac_hex(message: &[u8], token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(message);
    hasher.update(b":");
    hasher.update(token.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

/// `[1-9][0-9]*` that fits the type.
fn decimal<T: std::str::FromStr>(value: &[u8]) -> Option<T> {
    if value.first().is_none_or(|first| *first == b'0') || !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(value).ok()?.parse().ok()
}

fn value_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
}

fn decode_argv(value: &[u8]) -> Option<Vec<String>> {
    if value.is_empty() {
        return None;
    }
    let argv = value
        .split(|byte| *byte == b',')
        .map(decode_text)
        .collect::<Option<Vec<_>>>()?;
    let program = argv.first()?;
    let bare = !program.is_empty() && !program.starts_with('-') && !program.contains('/');
    (bare || Path::new(program).is_absolute()).then_some(argv)
}

/// Standard base64 (padding absent, or present and correct) of UTF-8 with no
/// control characters.
fn decode_text(value: &[u8]) -> Option<String> {
    use base64::engine::{general_purpose, DecodePaddingMode, GeneralPurpose};
    let padded = value.last() == Some(&b'=');
    let engine = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        general_purpose::GeneralPurposeConfig::new().with_decode_padding_mode(if padded {
            DecodePaddingMode::RequireCanonical
        } else {
            DecodePaddingMode::RequireNone
        }),
    );
    let text = String::from_utf8(engine.decode(value).ok()?).ok()?;
    (!text
        .chars()
        .any(|ch| matches!(ch, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}')))
    .then_some(text)
}

/// How the server looks up processes; a trait so tests can supply their own.
pub(crate) trait OwnerLookup {
    fn identity(&self, pid: u32) -> Option<crate::procinfo::ProcessIdentity>;
    /// The canonical path of the executable `pid` is running.
    fn executable(&self, pid: u32) -> Option<PathBuf>;
    /// Whether `pid` is the pane's first process or one of its descendants.
    fn in_pane(&self, pid: u32) -> bool;
    /// Whether `pid` is a process started, directly or not, by `ancestor`.
    fn is_descendant(&self, ancestor: u32, pid: u32) -> bool;
    /// The user the pmux server runs as.
    fn server_uid(&self) -> Option<u32>;
    /// Whether the pane's processes may speak for it: see [`pane_authority`].
    fn pane_authority(&self) -> Result<(), &'static str>;
}

/// The live system, for a pane whose first process is `root`.
pub(crate) struct SystemLookup {
    pub root: Option<u32>,
}

impl OwnerLookup for SystemLookup {
    fn identity(&self, pid: u32) -> Option<crate::procinfo::ProcessIdentity> {
        crate::procinfo::process_identity(pid)
    }

    fn executable(&self, pid: u32) -> Option<PathBuf> {
        crate::procinfo::process_executable(pid)
    }

    fn in_pane(&self, pid: u32) -> bool {
        self.root.is_some_and(|root| {
            crate::procinfo::is_process_descendant(root, pid)
                || crate::procinfo::same_controlling_terminal(root, pid)
        })
    }

    fn is_descendant(&self, ancestor: u32, pid: u32) -> bool {
        ancestor != pid && crate::procinfo::is_process_descendant(ancestor, pid)
    }

    fn server_uid(&self) -> Option<u32> {
        server_uid()
    }

    fn pane_authority(&self) -> Result<(), &'static str> {
        self.authority_for(
            self.root
                .and_then(crate::procinfo::pane_processes)
                .as_deref(),
        )
    }
}

impl SystemLookup {
    fn authority_for(&self, members: Option<&[u32]>) -> Authority {
        let server = crate::procinfo::process_facts(std::process::id())
            .ok()
            .flatten()
            .ok_or(UNCHECKED);
        pane_authority(
            self.root,
            |_| members.map(<[u32]>::to_vec),
            |pid| {
                crate::procinfo::process_facts(pid).map_err(|()| {
                    match (self.identity(pid), self.server_uid()) {
                        (Some(owner), Some(uid)) if owner.uid != uid => OTHER_USER,
                        _ => UNCHECKED,
                    }
                })
            },
            server,
        )
    }
}

/// Reports are ignored while another user's process is in the pane.
pub(crate) const OTHER_USER: &str = "a process of another user is in the pane";
/// Reports are ignored while a sandboxed process is in the pane.
pub(crate) const SANDBOXED: &str = "a sandboxed process is in the pane";
/// Reports are ignored while a process in the pane has another root
/// directory or namespace than the pmux server.
pub(crate) const OTHER_ROOT: &str =
    "a process with another root directory or namespace is in the pane";
/// Reports are ignored when the pane's processes cannot all be checked.
pub(crate) const UNCHECKED: &str = "the pane's processes could not be checked";

/// Whether a report from this pane may be trusted at all.
///
/// The protocol trusts every same-user holder of the token, and a launcher
/// should remove the token from children it restricts. When one does not,
/// a confined child (another user, another root or namespace, a sandbox)
/// still holds the token. So while any such process is in the pane — its
/// first process, a descendant, or another process on its terminal — reports are ignored. Anything that
/// cannot be checked counts against the pane.
pub(crate) fn pane_authority(
    root: Option<u32>,
    tree: impl Fn(u32) -> Option<Vec<u32>>,
    facts: impl Fn(u32) -> Result<Option<crate::procinfo::ProcessFacts>, &'static str>,
    server: Result<crate::procinfo::ProcessFacts, &'static str>,
) -> Result<(), &'static str> {
    let server = server?;
    let root = root.ok_or(UNCHECKED)?;
    let first = facts(root)?.ok_or(UNCHECKED)?;
    let mut checked = Ok(());
    for pid in tree(root).ok_or(UNCHECKED)? {
        let process = match facts(pid) {
            Ok(Some(process)) => process,
            // Exited since the tree was listed: no longer in the pane.
            Ok(None) => continue,
            Err(reason) if reason != UNCHECKED => return Err(reason),
            Err(_) => {
                checked = Err(UNCHECKED);
                continue;
            }
        };
        if process.uid != first.uid || process.uid != server.uid {
            return Err(OTHER_USER);
        }
        if process.sandboxed {
            return Err(SANDBOXED);
        }
        if process.root_dir != server.root_dir || process.namespaces != server.namespaces {
            return Err(OTHER_ROOT);
        }
    }
    checked
}

/// The user the pmux server runs as, on Unix.
pub(crate) fn server_uid() -> Option<u32> {
    #[cfg(unix)]
    {
        Some(rustix::process::geteuid().as_raw())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Why `pid` may not own a record in this pane: it must be running, as the
/// server's user, inside the pane.
fn owner_problem(pid: u32, lookup: &dyn OwnerLookup) -> Option<&'static str> {
    let Some(identity) = lookup.identity(pid) else {
        return Some("owner is not running");
    };
    if lookup.server_uid() != Some(identity.uid) {
        return Some("owner runs as another user");
    }
    if !lookup.in_pane(pid) {
        return Some("owner is not in this pane");
    }
    None
}

/// What a received report did to the pane, for logs and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    Ignored(&'static str),
    /// The report could be checked, but the pane holds a process that may
    /// not speak for it; `first` is set the first time this pane says so.
    PaneNotTrusted {
        reason: &'static str,
        first: bool,
    },
    Rejected(&'static str),
    Recorded,
    Cleared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Distrust {
    OtherUser,
    Sandboxed,
    OtherRoot,
}

impl Distrust {
    fn observed(reason: &str) -> Option<Self> {
        match reason {
            OTHER_USER => Some(Self::OtherUser),
            SANDBOXED => Some(Self::Sandboxed),
            OTHER_ROOT => Some(Self::OtherRoot),
            _ => None,
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::OtherUser => OTHER_USER,
            Self::Sandboxed => SANDBOXED,
            Self::OtherRoot => OTHER_ROOT,
        }
    }
}

type Authority = Result<(), &'static str>;

#[derive(Debug)]
struct PendingReport {
    action: Verdict,
    time: u64,
}

impl PendingReport {
    fn pid(&self) -> Option<u32> {
        match self.action {
            Verdict::Set { pid, .. } | Verdict::Clear { pid, .. } => Some(pid),
            Verdict::Rejected { pid, .. } => pid,
            Verdict::Ignored(_) => None,
        }
    }
}

#[derive(Debug)]
struct OwnerInfo {
    identity: Option<crate::procinfo::ProcessIdentity>,
    executable: Option<PathBuf>,
    in_pane: bool,
}

#[derive(Debug)]
struct InspectedOwners {
    authority: Authority,
    uid: Option<u32>,
    owners: BTreeMap<u32, OwnerInfo>,
    /// Pairs `(ancestor, descendant)` among the inspected processes.
    descent: std::collections::BTreeSet<(u32, u32)>,
}

impl OwnerLookup for InspectedOwners {
    fn identity(&self, pid: u32) -> Option<crate::procinfo::ProcessIdentity> {
        self.owners.get(&pid)?.identity
    }
    fn executable(&self, pid: u32) -> Option<PathBuf> {
        self.owners.get(&pid)?.executable.clone()
    }
    fn in_pane(&self, pid: u32) -> bool {
        self.owners.get(&pid).is_some_and(|owner| owner.in_pane)
    }
    fn is_descendant(&self, ancestor: u32, pid: u32) -> bool {
        self.descent.contains(&(ancestor, pid))
    }
    fn server_uid(&self) -> Option<u32> {
        self.uid
    }
    fn pane_authority(&self) -> Authority {
        self.authority
    }
}

impl InspectedOwners {
    fn read(
        system: &dyn OwnerLookup,
        pids: impl Iterator<Item = u32>,
        members: impl FnOnce() -> Option<Vec<u32>>,
        authority: impl FnOnce(Option<&[u32]>) -> Authority,
    ) -> Self {
        let members = members();
        let authority = authority(members.as_deref());
        let mut owners = BTreeMap::new();
        for pid in pids {
            owners.entry(pid).or_insert_with(|| {
                let in_pane = members.as_ref().is_some_and(|list| list.contains(&pid));
                let mut identity = system.identity(pid);
                let mut executable = identity.and_then(|_| system.executable(pid));
                if executable.is_some() && system.identity(pid) != identity {
                    identity = None;
                    executable = None;
                }
                OwnerInfo {
                    identity,
                    executable,
                    in_pane,
                }
            });
        }
        let mut descent = std::collections::BTreeSet::new();
        for ancestor in owners.keys() {
            for pid in owners.keys() {
                if system.is_descendant(*ancestor, *pid) {
                    descent.insert((*ancestor, *pid));
                }
            }
        }
        Self {
            authority,
            uid: system.server_uid(),
            owners,
            descent,
        }
    }
}

#[derive(Debug)]
struct Inspection {
    owners: InspectedOwners,
    tracked: Option<ResumeOwner>,
    reports: Vec<PendingReport>,
}

struct InspectionJob {
    root: u32,
    tracked: Option<ResumeOwner>,
    reports: Vec<PendingReport>,
    reply: std::sync::mpsc::Sender<Inspection>,
}

fn inspect(
    root: u32,
    tracked: Option<ResumeOwner>,
    reports: Vec<PendingReport>,
) -> std::sync::mpsc::Receiver<Inspection> {
    use std::sync::{mpsc, OnceLock};
    static WORKER: OnceLock<Option<mpsc::Sender<InspectionJob>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<InspectionJob>();
        std::thread::Builder::new()
            .name("pane-resume-inspection".into())
            .spawn(move || {
                for job in rx {
                    let system = SystemLookup {
                        root: Some(job.root),
                    };
                    let pids = job
                        .reports
                        .iter()
                        .filter_map(PendingReport::pid)
                        .chain(job.tracked.map(|owner| owner.pid));
                    let owners = InspectedOwners::read(
                        &system,
                        pids,
                        || crate::procinfo::pane_processes(job.root),
                        |members| system.authority_for(members),
                    );
                    let _ = job.reply.send(Inspection {
                        owners,
                        tracked: job.tracked,
                        reports: job.reports,
                    });
                }
            })
            .ok()
            .map(|_| tx)
    });
    let (reply, result) = mpsc::channel();
    if let Some(worker) = worker {
        let _ = worker.send(InspectionJob {
            root,
            tracked,
            reports,
            reply,
        });
    }
    result
}

/// A pane's token and record.
#[derive(Debug, Default)]
pub(crate) struct PaneResume {
    token: Option<String>,
    record: Option<ResumeRecord>,
    last_time: BTreeMap<u32, u64>,
    /// Whether this pane has already logged that it is not trusted.
    pub(crate) distrust_noted: bool,
    distrust: Option<Distrust>,
    sample: Option<std::sync::mpsc::Receiver<Inspection>>,
    pending: Vec<PendingReport>,
    discard_sample_records: bool,
}

impl PaneResume {
    pub(crate) fn new(token: Option<String>, record: Option<ResumeRecord>) -> Self {
        Self {
            token,
            record,
            last_time: BTreeMap::new(),
            ..Self::default()
        }
    }

    pub(crate) fn needs_sample(&self) -> bool {
        self.token.is_some() && self.distrust.is_none()
    }

    pub(crate) fn queue(&mut self, body: &[u8], now: u64) {
        const MAX_PENDING: usize = 8;
        let Some(token) = self.token.as_deref() else {
            return;
        };
        let Some(message) = message_with_valid_mac(body, token) else {
            return;
        };
        let action = check_message(message, now, |pid| self.last_time.get(&pid).copied());
        let time = match &action {
            Verdict::Ignored(_) => return,
            Verdict::Set { time, .. } | Verdict::Clear { time, .. } => *time,
            Verdict::Rejected { .. } => {
                // A rejected authenticated report has already passed the clock check.
                let Some(time) = message
                    .split(|b| *b == b':')
                    .find_map(|field| field.strip_prefix(b"time="))
                    .and_then(decimal)
                else {
                    return;
                };
                time
            }
        };
        let report = PendingReport { action, time };
        // Consecutive sets for one owner share an inspection. A clear or a report
        // from another owner is an ordering boundary.
        if let Some(previous) = self.pending.last_mut() {
            if matches!((&previous.action, &report.action), (Verdict::Set {pid: a,..}, Verdict::Set {pid: b,..}) if a == b)
            {
                if report.time >= previous.time {
                    *previous = report;
                }
                return;
            }
        }
        if self.pending.len() < MAX_PENDING {
            self.pending.push(report);
        }
    }

    pub(crate) fn start_sample(&mut self, root: Option<u32>, periodic: bool) {
        if self.sample.is_none()
            && (!self.pending.is_empty()
                || periodic && (self.needs_sample() || self.record().is_some()))
        {
            if let Some(root) = root {
                let tracked = self.record.as_ref().and_then(|r| r.owner);
                self.sample = Some(inspect(root, tracked, std::mem::take(&mut self.pending)));
            }
        }
    }

    /// Apply every authenticated report taken so far: wait for the inspection
    /// in flight, then inspect the reports still queued and wait for that too.
    /// It blocks, so only a hand-over or the final save uses it.
    pub(crate) fn settle(&mut self, root: Option<u32>) {
        self.collect_sample(true);
        self.start_sample(root, false);
        self.collect_sample(true);
    }

    pub(crate) fn collect_sample(&mut self, wait: bool) {
        let Some(sample) = &self.sample else { return };
        let result = if wait {
            sample.recv().ok()
        } else {
            match sample.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(_) => None,
            }
        };
        self.sample = None;
        let discard = std::mem::take(&mut self.discard_sample_records);
        if let Some(result) = result {
            if discard {
                self.observe(result.owners.authority);
            } else {
                self.apply_inspection(result);
            }
        }
    }

    fn discard_pending_reports(&mut self) {
        self.pending.clear();
        self.discard_sample_records = self.sample.is_some();
    }

    fn apply_inspection(&mut self, result: Inspection) {
        self.observe(result.owners.authority);
        if result.tracked.is_some() && self.record.as_ref().and_then(|r| r.owner) == result.tracked
        {
            self.refresh(unix_now(), &result.owners);
        }
        for report in result.reports {
            if report
                .pid()
                .and_then(|pid| self.last_time.get(&pid))
                .is_some_and(|last| report.time < *last)
            {
                continue;
            }
            match self.apply(report.action, &result.owners) {
                Outcome::Rejected(reason)
                | Outcome::PaneNotTrusted {
                    reason,
                    first: true,
                } => eprintln!("pmuxd: program resume report refused: {reason}"),
                _ => {}
            }
        }
    }

    fn observe(&mut self, authority: Authority) {
        if self.distrust.is_none() {
            self.distrust = authority.err().and_then(Distrust::observed);
        }
    }

    pub(crate) fn distrust(&self) -> Option<Distrust> {
        self.distrust
    }

    pub(crate) fn record(&self) -> Option<&ResumeRecord> {
        self.record.as_ref()
    }

    #[cfg(any(unix, windows))]
    /// Token, record and per-process report times, to hand to the next pmux
    /// server in a live update. The program keeps running, so its record keeps
    /// its owner, and the report times keep refusing a replayed report.
    pub(crate) fn handoff_parts(
        &self,
    ) -> (Option<String>, Option<ResumeRecord>, BTreeMap<u32, u64>) {
        (
            self.token.clone(),
            self.record.clone(),
            self.last_time.clone(),
        )
    }

    #[cfg(any(unix, windows))]
    /// The inverse of [`PaneResume::handoff_parts`].
    pub(crate) fn from_handoff(
        token: Option<String>,
        record: Option<ResumeRecord>,
        last_time: BTreeMap<u32, u64>,
        distrust: Option<Distrust>,
        distrust_noted: bool,
    ) -> Self {
        Self {
            token,
            record,
            last_time,
            distrust,
            distrust_noted,
            sample: None,
            pending: Vec::new(),
            discard_sample_records: false,
        }
    }

    /// The record as it should be saved or shown: when its owner is still the
    /// same running process, with the executable it runs now. A wrapper that
    /// reported and then ran a quiet program is bound even if no output has
    /// arrived since.
    pub(crate) fn current_record(&self, lookup: &dyn OwnerLookup) -> Option<ResumeRecord> {
        let mut record = self.record.clone()?;
        if let Some(owner) = record.owner {
            let same = lookup
                .identity(owner.pid)
                .is_some_and(|identity| identity.start == owner.start);
            if let Some(exe) = same.then(|| lookup.executable(owner.pid)).flatten() {
                record.owner_exe = Some(exe);
            }
        }
        Some(record)
    }

    /// Install a record saved before a restart. It has no running owner
    /// until the resumed program starts or reports.
    pub(crate) fn restore(&mut self, mut record: ResumeRecord) {
        self.discard_pending_reports();
        record.owner = None;
        record.exited_at = None;
        record.started_at = None;
        self.record = Some(record);
    }

    /// Check a report body and apply it.
    #[cfg(test)]
    pub(crate) fn receive(&mut self, body: &[u8], now: u64, lookup: &dyn OwnerLookup) -> Outcome {
        let Some(token) = self.token.as_deref() else {
            return Outcome::Ignored("no token for this pane");
        };
        let verdict = check(body, token, now, |pid| self.last_time.get(&pid).copied());
        self.collect_sample(false);
        self.apply(verdict, lookup)
    }

    fn apply(&mut self, verdict: Verdict, lookup: &dyn OwnerLookup) -> Outcome {
        if let Verdict::Ignored(reason) = verdict {
            return Outcome::Ignored(reason);
        }
        let authority = match self.distrust {
            Some(distrust) => Err(distrust.reason()),
            None => lookup.pane_authority(),
        };
        self.observe(authority);
        if let Err(reason) = authority {
            let first = !std::mem::replace(&mut self.distrust_noted, true);
            return Outcome::PaneNotTrusted { reason, first };
        }
        if let Verdict::Clear { pid, .. } | Verdict::Set { pid, .. } = &verdict {
            if let Some(problem) = owner_problem(*pid, lookup) {
                self.remove_owned_by(*pid);
                return Outcome::Rejected(problem);
            }
        }
        match verdict {
            Verdict::Ignored(reason) => Outcome::Ignored(reason),
            Verdict::Rejected { pid, reason } => {
                if let Some(pid) = pid {
                    self.remove_owned_by(pid);
                }
                Outcome::Rejected(reason)
            }
            Verdict::Clear { pid, time } => {
                self.remember(pid, time);
                if self.remove_owned_by(pid) {
                    Outcome::Cleared
                } else {
                    Outcome::Ignored("no record of this owner")
                }
            }
            Verdict::Set {
                pid,
                time,
                argv,
                cwd,
            } => {
                let Some(identity) = lookup.identity(pid) else {
                    return Outcome::Rejected("owner is not running");
                };
                self.remember(pid, time);
                // A program that started this one keeps the record: resuming
                // the outer program brings the inner one back with it.
                let ancestor_lives = self
                    .record
                    .as_ref()
                    .and_then(|record| record.owner)
                    .is_some_and(|owner| {
                        lookup
                            .identity(owner.pid)
                            .is_some_and(|alive| alive.start == owner.start)
                            && lookup.is_descendant(owner.pid, pid)
                    });
                if ancestor_lives {
                    return Outcome::Ignored("a program that started this one has a record");
                }
                self.record = Some(ResumeRecord {
                    argv,
                    cwd,
                    reported_at: time,
                    owner: Some(ResumeOwner {
                        pid,
                        start: identity.start,
                    }),
                    uid: identity.uid,
                    owner_exe: lookup.executable(pid),
                    not_resumed: None,
                    attempted: false,
                    exited_at: None,
                    started_at: None,
                });
                Outcome::Recorded
            }
        }
    }

    fn remember(&mut self, pid: u32, time: u64) {
        self.last_time.insert(pid, time);
        while self.last_time.len() > MAX_TRACKED_PIDS {
            let oldest = self
                .last_time
                .iter()
                .min_by_key(|(_, time)| **time)
                .map(|(pid, _)| *pid);
            if let Some(pid) = oldest {
                self.last_time.remove(&pid);
            }
        }
    }

    fn remove_owned_by(&mut self, pid: u32) -> bool {
        let owned = self
            .record
            .as_ref()
            .is_some_and(|record| record.owner.is_some_and(|owner| owner.pid == pid));
        if owned {
            self.record = None;
        }
        owned
    }

    /// Track the owner while the server runs: clear the record once its owner
    /// has been gone longer than the grace period, and mark a resumed program
    /// settled once it has stayed up.
    pub(crate) fn refresh(&mut self, now: u64, lookup: &dyn OwnerLookup) {
        let Some(record) = self.record.as_mut() else {
            return;
        };
        let Some(owner) = record.owner else {
            return;
        };
        let alive = lookup
            .identity(owner.pid)
            .is_some_and(|identity| identity.start == owner.start);
        if alive {
            record.exited_at = None;
            if let Some(exe) = lookup.executable(owner.pid) {
                record.owner_exe = Some(exe);
            }
            if record.attempted
                && record
                    .started_at
                    .is_some_and(|started| now.saturating_sub(started) >= RESUME_SETTLE_SECS)
            {
                record.attempted = false;
            }
            return;
        }
        let exited = *record.exited_at.get_or_insert(now);
        if now.saturating_sub(exited) > OWNER_EXIT_GRACE_SECS {
            self.record = None;
        }
    }

    /// The resumed program started as `pid`: the record is now its own.
    pub(crate) fn resumed(&mut self, pid: u32, now: u64, lookup: &dyn OwnerLookup) -> bool {
        let (Some(record), Some(identity)) = (self.record.as_mut(), lookup.identity(pid)) else {
            return false;
        };
        record.owner = Some(ResumeOwner {
            pid,
            start: identity.start,
        });
        record.owner_exe = lookup.executable(pid);
        record.not_resumed = None;
        record.attempted = true;
        record.started_at = Some(now);
        record.exited_at = None;
        self.discard_pending_reports();
        true
    }

    /// The resume could not start: drop the record so it is not run again.
    pub(crate) fn resume_failed(&mut self) {
        self.discard_pending_reports();
        self.record = None;
    }

    /// Note why the last restore did not resume this record.
    pub(crate) fn note_not_resumed(&mut self, reason: &str) {
        if let Some(record) = self.record.as_mut() {
            record.not_resumed = Some(reason.to_string());
        }
    }

    /// Mark a resume as started before the program is running, so a crash in
    /// between is not retried.
    pub(crate) fn mark_attempted(&mut self) {
        if let Some(record) = self.record.as_mut() {
            record.attempted = true;
        }
    }
}

/// `[mux]` program resume settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResumePolicy {
    /// Command names (argv[0] basenames) resumed without asking. `*` trusts
    /// every command.
    pub trusted: Vec<String>,
    /// Accept reports and resume while the pmux server runs as root.
    pub allow_elevated: bool,
    /// `[mux] resume_trusted` is unset, so the default list is in use and
    /// `argument_refusal` applies. A list the owner sets is their decision.
    pub default_list: bool,
}

impl Default for ResumePolicy {
    fn default() -> Self {
        Self {
            trusted: DEFAULT_TRUSTED
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            allow_elevated: false,
            default_list: true,
        }
    }
}

impl ResumePolicy {
    pub(crate) fn from_mux(section: &crate::MuxSection) -> Self {
        let default = Self::default();
        Self {
            default_list: section.resume_trusted.is_none(),
            trusted: section.resume_trusted.clone().unwrap_or(default.trusted),
            allow_elevated: section.resume_allow_elevated.unwrap_or(false),
        }
    }

    /// The config file's policy, or the defaults if it cannot be read.
    pub(crate) fn load() -> Self {
        crate::load_mux_section(&crate::prism_config_path())
            .map(|section| Self::from_mux(&section))
            .unwrap_or_default()
    }

    pub(crate) fn trusts(&self, argv0: &str) -> bool {
        let name = Path::new(argv0)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(argv0);
        self.trusted
            .iter()
            .any(|trusted| trusted == "*" || trusted == name)
    }

    /// Whether this server sets tokens, takes reports and resumes.
    pub(crate) fn enabled(&self) -> bool {
        protocol_enabled(PLATFORM_SUPPORTED, running_elevated(), self.allow_elevated)
    }
}

/// Linux and macOS can check a report's owner (user, start time, process
/// tree) and start a resume without building shell text. Windows cannot yet,
/// so the pmux server there sets no token and keeps restoring by its own
/// process inspection.
pub(crate) const PLATFORM_SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos"));

pub(crate) fn protocol_enabled(platform: bool, elevated: bool, allow_elevated: bool) -> bool {
    platform && (!elevated || allow_elevated)
}

fn running_elevated() -> bool {
    server_uid() == Some(0)
}

/// Why a record is not resumed because its command is not the program its
/// owner was running.
pub(crate) const UNBOUND: &str = "reported command does not match the running program";

/// The executable a record resumes, checked against what its owner ran.
///
/// A report only claims a command; any process in the pane that holds the
/// token can claim any name. The record is bound to the owner's real
/// executable: an absolute `argv[0]` must be that same file, and a bare name
/// must be that file's name and also what the name finds on the resume
/// `PATH`, so another program of the same name earlier on `PATH` cannot take
/// its place. `canonical` resolves a path, `on_path` looks up a bare name.
pub(crate) fn verified_executable(
    record: &ResumeRecord,
    canonical: impl Fn(&Path) -> Option<PathBuf>,
    on_path: impl Fn(&str) -> Option<PathBuf>,
) -> Result<PathBuf, &'static str> {
    let exe = record.owner_exe.as_ref().ok_or(UNBOUND)?;
    let program = record.argv.first().ok_or(UNBOUND)?;
    if Path::new(program).is_absolute() {
        return match canonical(Path::new(program)) {
            Some(path) if path == *exe => Ok(path),
            _ => Err(UNBOUND),
        };
    }
    // A bare name is the executable's own file name, or a link to it found
    // on PATH (installers keep the file under a versioned name).
    let named = exe.file_name().and_then(|name| name.to_str()) == Some(program.as_str());
    if !named && on_path(program).as_ref() != Some(exe) {
        return Err(UNBOUND);
    }
    match on_path(program) {
        Some(path) if path == *exe => Ok(path),
        _ => Err("another program of that name comes first on PATH"),
    }
}

/// The canonical path of the first executable file named `name` on `path`.
pub(crate) fn resolve_on_path(name: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable_file(candidate))
        .and_then(|candidate| candidate.canonicalize().ok())
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

/// The verified executable to resume `record` with, or why it is not resumed.
/// The trust list applies to the verified executable's name.
pub(crate) fn restore_decision(
    record: &ResumeRecord,
    policy: &ResumePolicy,
    enabled: bool,
    uid: Option<u32>,
    canonical: impl Fn(&Path) -> Option<PathBuf>,
    on_path: impl Fn(&str) -> Option<PathBuf>,
    dir_exists: impl Fn(&Path) -> bool,
) -> Result<PathBuf, &'static str> {
    if !enabled {
        return Err("program resume is off for this pmux server");
    }
    if record.attempted {
        return Err("its last resume did not start or did not last");
    }
    if uid != Some(record.uid) {
        return Err("it was reported as another user");
    }
    let exe = verified_executable(record, canonical, on_path)?;
    let name = exe
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    // The command's own name counts when it resolved to the owner's file,
    // unless that file is an interpreter.
    let command = Path::new(&record.argv[0])
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let by_command = !is_interpreter(name) && policy.trusts(command);
    if !policy.trusts(name) && !by_command {
        return Err("its command is not in [mux] resume_trusted");
    }
    if policy.default_list {
        // The verified executable's rule and, when the command resolved to
        // it, the command's own: a link named after one program that points
        // at another gets both.
        let by_name = argument_refusal(name, &record.argv[1..]);
        let by_link = if by_command {
            argument_refusal(command, &record.argv[1..])
        } else {
            None
        };
        if let Some(reason) = by_name.or(by_link) {
            return Err(reason);
        }
    }
    if record.cwd.as_deref().is_some_and(|cwd| !dir_exists(cwd)) {
        return Err("its directory no longer exists");
    }
    Ok(exe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procinfo::ProcessIdentity;
    use std::cell::RefCell;

    const TOKEN: &str = "dummy-token-replace-me";
    const NOW: u64 = 1_795_543_200;

    fn b64(text: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(text)
    }

    fn signed(message: &str) -> Vec<u8> {
        format!("{message}:mac={}", mac_hex(message.as_bytes(), TOKEN)).into_bytes()
    }

    fn verdict(message: &str) -> Verdict {
        check(&signed(message), TOKEN, NOW, |_| None)
    }

    #[test]
    fn the_mac_matches_the_published_test_vector() {
        assert_eq!(
            mac_hex(b"pid=74877:time=1795543200:clear=1", TOKEN),
            "c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93"
        );
        assert_eq!(
            check(
                b"pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93",
                TOKEN,
                NOW,
                |_| None
            ),
            Verdict::Clear {
                pid: 74877,
                time: NOW
            }
        );
    }

    #[test]
    fn a_wrong_missing_misplaced_or_uppercase_mac_is_ignored() {
        let good = signed("pid=7:time=1795543200:clear=1");
        let mut tampered = good.clone();
        tampered[4] = b'8';
        let mut upper = good.clone();
        let len = upper.len();
        upper[len - 64..].make_ascii_uppercase();
        let mac = String::from_utf8(good[good.len() - 69..].to_vec()).unwrap();
        for body in [
            tampered,
            upper,
            b"pid=7:time=1795543200:clear=1".to_vec(),
            format!("pid=7{mac}:time=1795543200:clear=1").into_bytes(),
            signed("pid=7:time=1795543200:clear=1")[..good.len() - 1].to_vec(),
        ] {
            assert!(
                matches!(check(&body, TOKEN, NOW, |_| None), Verdict::Ignored(_)),
                "{}",
                String::from_utf8_lossy(&body)
            );
        }
        assert!(matches!(
            check(&good, "another-token-entirely", NOW, |_| None),
            Verdict::Ignored(_)
        ));
    }

    #[test]
    fn time_outside_the_window_or_older_than_the_last_report_is_ignored() {
        let at = |time: u64| format!("pid=7:time={time}:clear=1");
        assert!(matches!(verdict(&at(NOW + 61)), Verdict::Ignored(_)));
        assert!(matches!(verdict(&at(NOW - 61)), Verdict::Ignored(_)));
        assert!(matches!(verdict(&at(NOW - 60)), Verdict::Clear { .. }));
        assert!(matches!(
            verdict("pid=7:time=99999999999999999999999:clear=1"),
            Verdict::Ignored(_)
        ));
        assert!(matches!(verdict("pid=7:clear=1"), Verdict::Ignored(_)));
        assert!(matches!(
            verdict("pid=7:time=01795543200:clear=1"),
            Verdict::Ignored(_)
        ));
        let older = check(&signed(&at(NOW - 5)), TOKEN, NOW, |pid| {
            (pid == 7).then_some(NOW - 4)
        });
        assert!(matches!(older, Verdict::Ignored(_)));
        let same = check(&signed(&at(NOW - 4)), TOKEN, NOW, |_| Some(NOW - 4));
        assert!(matches!(same, Verdict::Clear { .. }));
    }

    #[test]
    fn a_valid_command_report_decodes_every_argument() {
        let message = format!(
            "time={NOW}:argv={},{},{},{}:pid=74877:cwd={}:need=cwd,argv:later=x",
            b64("nvim"),
            b64("-S"),
            b64("$(rm -rf ~); echo"),
            "",
            b64("/home/user/src/project"),
        );
        assert_eq!(
            verdict(&message),
            Verdict::Set {
                pid: 74877,
                time: NOW,
                argv: vec![
                    "nvim".into(),
                    "-S".into(),
                    "$(rm -rf ~); echo".into(),
                    String::new()
                ],
                cwd: Some("/home/user/src/project".into()),
            }
        );
        // Unpadded base64 is accepted too.
        let unpadded = format!("pid=7:time={NOW}:argv={}", b64("vi").trim_end_matches('='));
        assert!(matches!(verdict(&unpadded), Verdict::Set { .. }));
    }

    #[test]
    fn every_strict_parse_failure_is_rejected_for_its_owner() {
        let time = format!("time={NOW}");
        let cases = [
            format!("pid=7:{time}:argv={}:argv={}", b64("vi"), b64("vi")),
            format!("pid=7:{time}:Argv={}", b64("vi")),
            format!("pid=7:{time}:argv={}:x=a;b", b64("vi")),
            format!("pid=7:{time}:argv={}:clear=1", b64("vi")),
            format!("pid=7:{time}"),
            format!("pid=7:{time}:clear=2"),
            format!("pid=7:{time}:argv="),
            format!("pid=7:{time}:argv={}", b64("./run.sh")),
            format!("pid=7:{time}:argv={}", b64("bin/run")),
            format!("pid=7:{time}:argv={}", b64("-x")),
            format!("pid=7:{time}:argv=,{}", b64("x")),
            format!("pid=7:{time}:argv={}", b64("vi\nrm")),
            format!("pid=7:{time}:argv={}", b64("vi\u{85}")),
            format!("pid=7:{time}:argv={}", b64("vi\u{7f}")),
            format!("pid=7:{time}:argv=QQ="),
            format!("pid=7:{time}:argv=/w=="),
            format!("pid=7:{time}:argv=gA=="),
            format!("pid=7:{time}:argv={}:cwd={}", b64("vi"), b64("project")),
            format!("pid=7:{time}:argv={}:need=later", b64("vi")),
            format!("pid=7:{time}:argv={}:novalue", b64("vi")),
        ];
        for message in cases {
            assert!(
                matches!(verdict(&message), Verdict::Rejected { pid: Some(7), .. }),
                "{message}: {:?}",
                verdict(&message)
            );
        }
        assert!(matches!(
            verdict(&format!("{time}:argv={}", b64("vi"))),
            Verdict::Rejected { pid: None, .. }
        ));
    }

    #[test]
    fn a_report_with_the_most_arguments_that_fit_is_accepted() {
        let argv = std::iter::repeat_n(b64("a"), 300)
            .collect::<Vec<_>>()
            .join(",");
        let message = format!("pid=7:time={NOW}:argv={argv}");
        assert!(message.len() + 5 + 64 + 8 <= 2048);
        match verdict(&message) {
            Verdict::Set { argv, .. } => assert_eq!(argv.len(), 300),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn tokens_are_random_and_in_the_allowed_alphabet() {
        let first = new_token().unwrap();
        let second = new_token().unwrap();
        assert_ne!(first, second);
        for token in [&first, &second] {
            assert!((22..=64).contains(&token.len()), "{token}");
            assert!(token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')));
        }
    }

    struct FakeLookup {
        id_reads: std::cell::Cell<usize>,
        processes: RefCell<BTreeMap<u32, ProcessIdentity>>,
        exes: RefCell<BTreeMap<u32, PathBuf>>,
        pane: Vec<u32>,
        parents: RefCell<BTreeMap<u32, u32>>,
        uid: u32,
        authority: std::cell::Cell<Result<(), &'static str>>,
    }

    impl FakeLookup {
        fn new(pane: &[u32]) -> Self {
            let processes = pane
                .iter()
                .map(|pid| {
                    (
                        *pid,
                        ProcessIdentity {
                            uid: 501,
                            start: u64::from(*pid) * 10,
                        },
                    )
                })
                .collect();
            Self {
                id_reads: std::cell::Cell::new(0),
                processes: RefCell::new(processes),
                exes: RefCell::new(BTreeMap::new()),
                pane: pane.to_vec(),
                parents: RefCell::new(BTreeMap::new()),
                uid: 501,
                authority: std::cell::Cell::new(Ok(())),
            }
        }

        fn child_of(&self, pid: u32, parent: u32) {
            self.parents.borrow_mut().insert(pid, parent);
        }

        fn runs(&self, pid: u32, exe: &str) {
            self.exes.borrow_mut().insert(pid, PathBuf::from(exe));
        }
    }

    impl OwnerLookup for FakeLookup {
        fn identity(&self, pid: u32) -> Option<ProcessIdentity> {
            self.id_reads.set(self.id_reads.get() + 1);
            self.processes.borrow().get(&pid).copied()
        }
        fn executable(&self, pid: u32) -> Option<PathBuf> {
            self.exes.borrow().get(&pid).cloned()
        }
        fn in_pane(&self, pid: u32) -> bool {
            self.pane.contains(&pid)
        }
        fn is_descendant(&self, ancestor: u32, pid: u32) -> bool {
            let parents = self.parents.borrow();
            let mut current = pid;
            while let Some(parent) = parents.get(&current) {
                if *parent == ancestor {
                    return true;
                }
                current = *parent;
            }
            false
        }
        fn server_uid(&self) -> Option<u32> {
            Some(self.uid)
        }
        fn pane_authority(&self) -> Result<(), &'static str> {
            self.authority.get()
        }
    }

    use crate::procinfo::ProcessFacts;

    fn facts(uid: u32) -> ProcessFacts {
        ProcessFacts {
            uid,
            sandboxed: false,
            root_dir: Some(PathBuf::from("/")),
            namespaces: vec![PathBuf::from("user:[1]"), PathBuf::from("mnt:[2]")],
        }
    }

    /// A pane whose first process is 10 with descendants 11 and 12;
    /// `change` alters process 12.
    fn authority_with(change: impl Fn(&mut ProcessFacts)) -> Result<(), &'static str> {
        pane_authority(
            Some(10),
            |root| (root == 10).then(|| vec![10, 11, 12]),
            |pid| {
                let mut process = facts(501);
                if pid == 12 {
                    change(&mut process);
                }
                Ok(Some(process))
            },
            Ok(facts(501)),
        )
    }

    #[test]
    fn a_pane_of_one_user_in_the_servers_root_and_namespaces_may_report() {
        assert_eq!(authority_with(|_| {}), Ok(()));
    }

    #[test]
    fn a_pane_owned_by_another_user_than_the_server_is_untrusted() {
        assert_eq!(
            pane_authority(
                Some(10),
                |root| (root == 10).then(|| vec![10, 11, 12]),
                |_| Ok(Some(facts(501))),
                Ok(facts(1000)),
            ),
            Err(OTHER_USER)
        );
    }

    #[test]
    fn a_descendant_of_another_user_makes_the_pane_untrusted() {
        assert_eq!(authority_with(|p| p.uid = 0), Err(OTHER_USER));
    }

    #[test]
    fn a_sandboxed_descendant_makes_the_pane_untrusted() {
        assert_eq!(authority_with(|p| p.sandboxed = true), Err(SANDBOXED));
    }

    #[test]
    fn a_descendant_in_another_root_or_namespace_makes_the_pane_untrusted() {
        assert_eq!(
            authority_with(|p| p.root_dir = Some(PathBuf::from("/jail"))),
            Err(OTHER_ROOT)
        );
        assert_eq!(
            authority_with(|p| p.namespaces[0] = PathBuf::from("user:[9]")),
            Err(OTHER_ROOT)
        );
    }

    #[test]
    fn anything_that_cannot_be_checked_makes_the_pane_untrusted() {
        let ok = |_: u32| Ok(Some(facts(501)));
        let tree = |_: u32| Some(vec![10, 11]);
        // A process that cannot be read.
        assert_eq!(
            pane_authority(
                Some(10),
                tree,
                |pid| if pid == 11 {
                    Err(UNCHECKED)
                } else {
                    Ok(Some(facts(501)))
                },
                Ok(facts(501))
            ),
            Err(UNCHECKED)
        );
        // A tree that cannot be listed.
        assert_eq!(
            pane_authority(Some(10), |_| None, ok, Ok(facts(501))),
            Err(UNCHECKED)
        );
        // The server's own facts.
        assert_eq!(
            pane_authority(Some(10), tree, ok, Err(UNCHECKED)),
            Err(UNCHECKED)
        );
        // No first process, or one that is gone.
        assert_eq!(
            pane_authority(None, tree, ok, Ok(facts(501))),
            Err(UNCHECKED)
        );
        assert_eq!(
            pane_authority(Some(10), tree, |_| Ok(None), Ok(facts(501))),
            Err(UNCHECKED)
        );
        // A descendant that exited after the listing is no longer in the pane.
        assert_eq!(
            pane_authority(
                Some(10),
                tree,
                |pid| Ok((pid == 10).then(|| facts(501))),
                Ok(facts(501))
            ),
            Ok(())
        );
    }

    /// Start `/bin/sh -c script` as a stand-in pane. The script starts one
    /// child that prints `ready` once it is running (inside its sandbox, if
    /// any). Kills the whole tree on drop.
    #[cfg(target_os = "macos")]
    struct FakePane(std::process::Child);

    #[cfg(target_os = "macos")]
    impl FakePane {
        fn start(script: &str) -> Self {
            use std::process::{Command, Stdio};
            let child = prismattyc_process::spawn(
                Command::new("/bin/sh")
                    .args(["-c", script])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null()),
            )
            .unwrap();
            Self(child)
        }

        fn lookup(&self) -> SystemLookup {
            SystemLookup {
                root: Some(self.0.id()),
            }
        }

        /// Block until the child says it is running, then check the pane.
        fn authority_when_ready(&mut self) -> Result<(), &'static str> {
            use std::io::BufRead;
            let stdout = self.0.stdout.as_mut().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(stdout)
                .read_line(&mut line)
                .unwrap();
            assert_eq!(line.trim(), "ready", "the stand-in child did not start");
            let tree = crate::procinfo::macos::descendants_strict(self.0.id()).unwrap();
            assert!(tree.len() >= 2, "the child is in the pane: {tree:?}");
            self.lookup().pane_authority()
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for FakePane {
        fn drop(&mut self) {
            for pid in crate::procinfo::macos::descendants_strict(self.0.id()).unwrap_or_default() {
                let _ = rustix::process::kill_process(
                    rustix::process::Pid::from_raw(pid as i32).unwrap(),
                    rustix::process::Signal::KILL,
                );
            }
            let _ = self.0.wait();
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_sandboxed_child_makes_its_pane_untrusted_and_a_plain_one_does_not() {
        let mut plain = FakePane::start("/bin/sh -c 'echo ready; exec /bin/sleep 30' & wait");
        assert_eq!(plain.authority_when_ready(), Ok(()));
        let mut boxed = FakePane::start(
            "sandbox-exec -p '(version 1)(allow default)' /bin/sh -c 'echo ready; exec /bin/sleep 30' & wait",
        );
        assert_eq!(boxed.authority_when_ready(), Err(SANDBOXED));
    }

    /// The ancestor rule through the snapshot production uses: a real shell
    /// and the `sleep` it started, read by `SystemLookup` into
    /// `InspectedOwners`. The child's report is ignored, and the shell's own
    /// later report still replaces its record.
    #[cfg(unix)]
    #[test]
    fn a_real_descendant_is_ignored_and_the_owner_itself_is_not() {
        use std::io::BufRead;
        use std::process::{Command, Stdio};
        struct Tree(std::process::Child, u32);
        impl Drop for Tree {
            fn drop(&mut self) {
                for pid in [self.1, self.0.id()] {
                    if let Some(pid) = rustix::process::Pid::from_raw(pid as i32) {
                        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
                    }
                }
                let _ = self.0.wait();
            }
        }
        let mut shell = prismattyc_process::spawn(
            Command::new("/bin/sh")
                .args(["-c", "/bin/sleep 30 & echo $!; wait"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        )
        .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(shell.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let sh = shell.id();
        let sleeper: u32 = line.trim().parse().expect("the shell names its child");
        let _tree = Tree(shell, sleeper);
        let owners = InspectedOwners::read(
            &SystemLookup { root: Some(sh) },
            [sh, sleeper].into_iter(),
            || Some(vec![sh, sleeper]),
            |_| Ok(()),
        );
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        let mut report = |pid, time, program| {
            pane.apply(
                check(&set_report(pid, time, program), TOKEN, time, |_| None),
                &owners,
            )
        };
        assert_eq!(report(sh, NOW, "outer"), Outcome::Recorded);
        assert!(matches!(
            report(sleeper, NOW + 1, "inner"),
            Outcome::Ignored(_)
        ));
        assert_eq!(report(sh, NOW + 2, "outer2"), Outcome::Recorded);
        assert_eq!(
            pane.record().map(|record| record.argv.clone()),
            Some(vec!["outer2".to_string()])
        );
    }

    #[test]
    fn reports_from_an_untrusted_pane_change_nothing_and_are_logged_once() {
        let lookup = FakeLookup::new(&[7]);
        lookup.runs(7, "/opt/bin/nvim");
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        pane.receive(&set_report(7, NOW, "nvim"), NOW, &lookup);
        lookup.authority.set(Err(SANDBOXED));
        let clear = signed(&format!("pid=7:time={NOW}:clear=1"));
        assert_eq!(
            pane.receive(&clear, NOW, &lookup),
            Outcome::PaneNotTrusted {
                reason: SANDBOXED,
                first: true
            }
        );
        assert_eq!(
            pane.receive(&set_report(7, NOW, "vim"), NOW, &lookup),
            Outcome::PaneNotTrusted {
                reason: SANDBOXED,
                first: false
            }
        );
        assert_eq!(pane.record().unwrap().argv, ["nvim"]);
        // A report that fails its own checks is still just ignored.
        assert!(matches!(
            pane.receive(b"pid=7:time=1:clear=1:mac=00", NOW, &lookup),
            Outcome::Ignored(_)
        ));
    }

    #[test]
    fn observed_confinement_survives_process_exit_and_handoff_until_pane_restart() {
        let lookup = FakeLookup::new(&[7]);
        lookup.runs(7, "/bin/editor");
        let report = set_report(7, NOW, "editor");
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        let (tx, rx) = std::sync::mpsc::channel();
        pane.sample = Some(rx);
        tx.send(Inspection {
            owners: InspectedOwners {
                authority: Err(OTHER_USER),
                uid: None,
                owners: BTreeMap::new(),
                descent: Default::default(),
            },
            tracked: None,
            reports: vec![],
        })
        .unwrap();
        assert_eq!(
            pane.receive(&report, NOW, &lookup),
            Outcome::PaneNotTrusted {
                reason: OTHER_USER,
                first: true
            }
        );
        assert!(pane.record().is_none());
        let (token, record, times) = pane.handoff_parts();
        let mut adopted =
            PaneResume::from_handoff(token, record, times, pane.distrust(), pane.distrust_noted);
        assert_eq!(
            adopted.receive(&report, NOW, &lookup),
            Outcome::PaneNotTrusted {
                reason: OTHER_USER,
                first: false
            }
        );
        assert!(adopted.record().is_none());
        let mut fresh = PaneResume::new(Some(TOKEN.into()), None);
        assert_eq!(fresh.receive(&report, NOW, &lookup), Outcome::Recorded);
        assert_eq!(fresh.record().unwrap().argv, ["editor"]);
    }

    #[test]
    fn published_resume_examples_have_the_expected_dispositions() {
        let rows = [
            ("pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b",
             Verdict::Set {pid:74877,time:NOW,argv:vec!["nvim".into(),"-S".into(),"/home/user/.local/state/nvim/sessions/8f2c1d.vim".into()],cwd:None}),
            ("pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93",
             Verdict::Clear{pid:74877,time:NOW}),
            ("pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1",
             Verdict::Set{pid:74877,time:NOW,argv:vec!["lazygit".into()],cwd:Some("/home/user/src/project".into())}),
        ];
        for (wire, expected) in rows {
            assert_eq!(check(wire.as_bytes(), TOKEN, NOW, |_| None), expected);
        }
        let invalid = [
            ("pid=74877:time=T:argv=bnZpbQ==:mac=0000", false),
            ("pid=74877:time=T:argv=bnZpbQ==", false),
            ("mac=M:pid=74877:time=T:argv=bnZpbQ==", false),
            ("pid=74877:time=1000000000:argv=bnZpbQ==:mac=M", false),
            ("pid=74877:argv=bnZpbQ==:mac=M", false),
            ("pid=74877:time=T:argv=Li9ydW4uc2g=:mac=M", true),
            ("pid=74877:time=T:argv=bnZpbQ==:clear=1:mac=M", true),
            (
                "pid=74877:time=T:argv=bnZpbQ==:cwd=cHJvamVjdA==:mac=M",
                true,
            ),
            ("pid=74877:time=T:argv=bnZpbQ==:need=later:mac=M", true),
        ];
        for (example, rejected) in invalid {
            let example = example.replace("time=T", &format!("time={NOW}"));
            let wire = if let Some(message) = example.strip_suffix(":mac=M") {
                signed(message)
            } else if let Some(message) = example.strip_prefix("mac=M:") {
                format!("mac={}:{}", mac_hex(message.as_bytes(), TOKEN), message).into_bytes()
            } else {
                example
                    .replace("mac=0000", &format!("mac={}", "0".repeat(64)))
                    .into_bytes()
            };
            match check(&wire, TOKEN, NOW, |_| None) {
                Verdict::Rejected {
                    pid: Some(74877), ..
                } => assert!(rejected),
                Verdict::Ignored(_) => assert!(!rejected),
                other => panic!("unexpected disposition: {other:?}"),
            }
        }
    }

    #[test]
    fn an_authenticated_clear_then_set_survives_unverified_traffic() {
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        let mut em = prismattyc_emulator::Emulator::new(40, 2, 0);
        let clear = signed(&format!("pid=7:time={NOW}:clear=1"));
        let set = set_report(7, NOW, "editor");
        let bad = format!("pid=7:time={NOW}:clear=1:mac={}", "0".repeat(64));
        let packet = |body: &[u8]| [&b"\x1b]7577;"[..], body, &b"\x07"[..]].concat();
        let mut wire = packet(bad.as_bytes()).repeat(100);
        wire.extend(packet(&clear));
        wire.extend(packet(&set));
        wire.extend(packet(bad.as_bytes()).repeat(100));
        em.feed_with_resume_handler(&wire, &mut |body| pane.queue(&body, NOW));
        let reports = std::mem::take(&mut pane.pending);
        assert!(matches!(
            reports.as_slice(),
            [
                PendingReport {
                    action: Verdict::Clear { pid: 7, .. },
                    ..
                },
                PendingReport {
                    action: Verdict::Set { pid: 7, .. },
                    ..
                }
            ]
        ));
        let source = FakeLookup::new(&[7]);
        source.runs(7, "/bin/editor");
        let owners = InspectedOwners::read(
            &source,
            reports.iter().filter_map(PendingReport::pid),
            || Some(vec![7]),
            |_| Ok(()),
        );
        pane.apply_inspection(Inspection {
            owners,
            tracked: None,
            reports,
        });
        let saved = pane.record().unwrap();
        assert_eq!(saved.argv, ["editor"]);
        assert_eq!(saved.owner_exe.as_deref(), Some(Path::new("/bin/editor")));
    }

    #[test]
    fn a_failed_resume_drops_queued_and_in_flight_reports() {
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        let source = FakeLookup::new(&[7]);
        pane.queue(&set_report(7, NOW, "first"), NOW);
        let reports = std::mem::take(&mut pane.pending);
        let owners = InspectedOwners::read(&source, [7].into_iter(), || Some(vec![7]), |_| Ok(()));
        let (reply, result) = std::sync::mpsc::channel();
        pane.sample = Some(result);
        pane.queue(&set_report(7, NOW, "second"), NOW);
        pane.resume_failed();
        reply
            .send(Inspection {
                owners,
                tracked: None,
                reports,
            })
            .unwrap();
        pane.collect_sample(true);
        assert!(pane.record().is_none());
        assert!(pane.pending.is_empty());
        pane.queue(&set_report(7, NOW, "third"), NOW);
        let reports = std::mem::take(&mut pane.pending);
        let owners = InspectedOwners::read(&source, [7].into_iter(), || Some(vec![7]), |_| Ok(()));
        pane.apply_inspection(Inspection {
            owners,
            tracked: None,
            reports,
        });
        assert_eq!(pane.record().unwrap().argv, ["third"]);
    }

    #[test]
    fn an_inspection_cannot_replace_a_newer_report_with_a_stale_one() {
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        let source = FakeLookup::new(&[7]);
        pane.queue(&set_report(7, NOW, "stale"), NOW);
        let stale_reports = std::mem::take(&mut pane.pending);
        assert_eq!(stale_reports.len(), 1);

        assert_eq!(
            pane.receive(&set_report(7, NOW + 1, "current"), NOW + 1, &source),
            Outcome::Recorded
        );

        let owners = InspectedOwners::read(&source, [7].into_iter(), || Some(vec![7]), |_| Ok(()));
        pane.apply_inspection(Inspection {
            owners,
            tracked: None,
            reports: stale_reports,
        });

        let record = pane.record().expect("newer report remains recorded");
        assert_eq!(record.argv, ["current"]);
        assert_eq!(record.reported_at, NOW + 1);
    }

    #[test]
    fn the_pending_report_queue_drops_the_ninth_distinct_report() {
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        for pid in 7..15 {
            pane.queue(&set_report(pid, NOW, "editor"), NOW);
        }
        assert_eq!(pane.pending.len(), 8);

        pane.queue(&set_report(15, NOW, "editor"), NOW);

        assert_eq!(pane.pending.len(), 8);
        assert_eq!(
            pane.pending
                .iter()
                .filter_map(PendingReport::pid)
                .collect::<Vec<_>>(),
            (7..15).collect::<Vec<_>>()
        );
    }

    #[test]
    fn eight_reports_share_one_membership_scan_and_one_owner_read_per_pid() {
        use std::cell::Cell;
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        for pid in [7, 8, 7, 8, 7, 8, 7, 8] {
            pane.queue(&set_report(pid, NOW, "editor"), NOW);
        }
        let reports = std::mem::take(&mut pane.pending);
        assert_eq!(reports.len(), 8);
        let source = FakeLookup::new(&[7, 8]);
        let scans = Cell::new(0);
        let owners = InspectedOwners::read(
            &source,
            reports.iter().filter_map(PendingReport::pid),
            || {
                scans.set(scans.get() + 1);
                Some(vec![7, 8])
            },
            |_| Ok(()),
        );
        pane.apply_inspection(Inspection {
            owners,
            tracked: None,
            reports,
        });
        assert_eq!(pane.record().unwrap().owner.unwrap().pid, 8);
        assert_eq!(scans.get(), 1);
        assert_eq!(source.id_reads.get(), 2);
    }

    fn set_report(pid: u32, time: u64, program: &str) -> Vec<u8> {
        signed(&format!("pid={pid}:time={time}:argv={}", b64(program)))
    }

    #[test]
    fn ignored_reports_leave_the_record_and_rejected_ones_remove_their_owners() {
        let lookup = FakeLookup::new(&[7, 8]);
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        assert_eq!(
            pane.receive(&set_report(7, NOW, "nvim"), NOW, &lookup),
            Outcome::Recorded
        );
        let mut forged = set_report(7, NOW, "evil");
        let at = forged.len() - 1;
        forged[at] ^= 1;
        assert!(matches!(
            pane.receive(&forged, NOW, &lookup),
            Outcome::Ignored(_)
        ));
        assert_eq!(pane.record().unwrap().argv, ["nvim"]);
        // Another pid's rejected report does not touch this owner's record.
        let other = signed(&format!("pid=8:time={NOW}:argv={}", b64("./x")));
        assert!(matches!(
            pane.receive(&other, NOW, &lookup),
            Outcome::Rejected(_)
        ));
        assert_eq!(pane.record().unwrap().argv, ["nvim"]);
        let bad = signed(&format!("pid=7:time={NOW}:argv={}", b64("./x")));
        assert!(matches!(
            pane.receive(&bad, NOW, &lookup),
            Outcome::Rejected(_)
        ));
        assert!(pane.record().is_none());
    }

    #[test]
    fn what_pmux_resume_set_writes_is_recorded_and_its_clear_removes_it() {
        let lookup = FakeLookup::new(&[7]);
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        let dir = std::env::temp_dir();
        let body_of = |bytes: &[u8]| {
            let text = String::from_utf8(bytes.to_vec()).unwrap();
            text.strip_prefix("\x1b]7577;")
                .and_then(|rest| rest.strip_suffix('\x07'))
                .unwrap()
                .as_bytes()
                .to_vec()
        };
        let send = |list: &[&str], time: u64| {
            let request = crate::resume_report::parse(
                &list
                    .iter()
                    .map(|arg| (*arg).to_string())
                    .collect::<Vec<_>>(),
            )
            .unwrap();
            let sequences =
                crate::resume_report::sequences(&request, TOKEN, time, &dir, 1, |_| None, |_| None)
                    .unwrap();
            assert_eq!(sequences.len(), 1);
            body_of(&sequences[0])
        };
        let set = send(&["--pid", "7", "--", "nvim", "-S", "a b"], NOW);
        assert_eq!(pane.receive(&set, NOW, &lookup), Outcome::Recorded);
        assert_eq!(pane.record().unwrap().argv, ["nvim", "-S", "a b"]);
        let clear = send(&["--clear", "--pid", "7"], NOW);
        assert_eq!(pane.receive(&clear, NOW, &lookup), Outcome::Cleared);
        assert!(pane.record().is_none());
    }

    #[test]
    fn a_record_of_a_program_that_started_the_reporter_is_kept() {
        let lookup = FakeLookup::new(&[7, 8, 9]);
        lookup.child_of(8, 7);
        lookup.child_of(9, 8);
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        assert_eq!(
            pane.receive(&set_report(7, NOW, "tmux"), NOW, &lookup),
            Outcome::Recorded
        );
        // 9 was started by 8, which 7 started: the outer record stays.
        assert!(matches!(
            pane.receive(&set_report(9, NOW + 1, "nvim"), NOW + 1, &lookup),
            Outcome::Ignored(_)
        ));
        assert_eq!(pane.record().unwrap().argv, ["tmux"]);
        // A report from a program that is not below the owner still replaces it.
        let other = FakeLookup::new(&[7, 20]);
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        pane.receive(&set_report(7, NOW, "tmux"), NOW, &other);
        assert_eq!(
            pane.receive(&set_report(20, NOW + 1, "nvim"), NOW + 1, &other),
            Outcome::Recorded
        );
        assert_eq!(pane.record().unwrap().argv, ["nvim"]);
        // An ancestor reporting after its descendant takes the record.
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        pane.receive(&set_report(9, NOW, "nvim"), NOW, &lookup);
        assert_eq!(
            pane.receive(&set_report(7, NOW + 1, "tmux"), NOW + 1, &lookup),
            Outcome::Recorded
        );
        assert_eq!(pane.record().unwrap().argv, ["tmux"]);
    }

    #[test]
    fn the_token_and_record_survive_a_live_update_so_running_programs_still_report() {
        let lookup = FakeLookup::new(&[7]);
        let mut before = PaneResume::new(Some(TOKEN.into()), None);
        before.receive(&set_report(7, NOW, "nvim"), NOW, &lookup);
        let (token, record, times) = before.handoff_parts();
        let mut after = PaneResume::from_handoff(token, record, times, None, false);
        assert_eq!(after.record().unwrap().argv, ["nvim"]);
        // A program that was running before the update reports with the token it
        // was started with, and the new server accepts it.
        assert_eq!(
            after.receive(&set_report(7, NOW + 1, "nvim -S"), NOW + 1, &lookup),
            Outcome::Recorded
        );
        // A report made with some other token is still refused.
        let message = format!("pid=7:time={}:argv=bnZpbQ==", NOW + 2);
        let other = format!(
            "{message}:mac={}",
            mac_hex(message.as_bytes(), "not-the-token")
        )
        .into_bytes();
        assert!(matches!(
            after.receive(&other, NOW + 2, &lookup),
            Outcome::Ignored(_)
        ));
    }

    #[test]
    fn a_pane_without_a_token_takes_no_reports() {
        let lookup = FakeLookup::new(&[7]);
        let mut pane = PaneResume::new(None, None);
        assert!(matches!(
            pane.receive(&set_report(7, NOW, "nvim"), NOW, &lookup),
            Outcome::Ignored(_)
        ));
        assert!(pane.record().is_none());
    }

    #[test]
    fn owners_outside_the_pane_from_another_user_or_gone_are_rejected() {
        let mut lookup = FakeLookup::new(&[7]);
        lookup.processes.borrow_mut().insert(
            9,
            ProcessIdentity {
                uid: 501,
                start: 90,
            },
        );
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        assert!(matches!(
            pane.receive(&set_report(9, NOW, "nvim"), NOW, &lookup),
            Outcome::Rejected("owner is not in this pane")
        ));
        assert!(matches!(
            pane.receive(&set_report(10, NOW, "nvim"), NOW, &lookup),
            Outcome::Rejected("owner is not running")
        ));
        lookup.uid = 0;
        assert!(matches!(
            pane.receive(&set_report(7, NOW, "nvim"), NOW, &lookup),
            Outcome::Rejected("owner runs as another user")
        ));
        assert!(pane.record().is_none());
    }

    #[test]
    fn a_clear_removes_only_its_owners_record_and_older_reports_are_ignored() {
        let lookup = FakeLookup::new(&[7, 8]);
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        pane.receive(&set_report(7, NOW, "nvim"), NOW, &lookup);
        let clear8 = signed(&format!("pid=8:time={NOW}:clear=1"));
        assert!(matches!(
            pane.receive(&clear8, NOW, &lookup),
            Outcome::Ignored(_)
        ));
        assert!(pane.record().is_some());
        // A replay of an earlier report from the same pid cannot win.
        assert!(matches!(
            pane.receive(&set_report(7, NOW - 1, "vim"), NOW, &lookup),
            Outcome::Ignored(_)
        ));
        assert_eq!(pane.record().unwrap().argv, ["nvim"]);
        let clear7 = signed(&format!("pid=7:time={NOW}:clear=1"));
        assert_eq!(pane.receive(&clear7, NOW, &lookup), Outcome::Cleared);
        assert!(pane.record().is_none());
    }

    #[test]
    fn the_record_outlives_its_owner_only_for_the_grace_period_and_pid_reuse_counts_as_gone() {
        let lookup = FakeLookup::new(&[7]);
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        pane.receive(&set_report(7, NOW, "nvim"), NOW, &lookup);
        pane.refresh(NOW + 30, &lookup);
        assert!(pane.record().is_some(), "a live owner keeps its record");
        // Same pid, new process.
        lookup
            .processes
            .borrow_mut()
            .insert(7, ProcessIdentity { uid: 501, start: 1 });
        pane.refresh(NOW + 31, &lookup);
        assert!(pane.record().is_some(), "just gone: still within the grace");
        pane.refresh(NOW + 31 + OWNER_EXIT_GRACE_SECS, &lookup);
        assert!(pane.record().is_some());
        pane.refresh(NOW + 32 + OWNER_EXIT_GRACE_SECS, &lookup);
        assert!(pane.record().is_none());
    }

    #[test]
    fn a_resume_is_retried_only_after_the_program_stayed_up() {
        let lookup = FakeLookup::new(&[7, 20]);
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        pane.receive(&set_report(7, NOW, "nvim"), NOW, &lookup);
        let mut saved = pane.record().unwrap().clone();
        saved.owner = None;
        let mut restored = PaneResume::new(Some(TOKEN.into()), Some(saved.clone()));
        assert!(restored.resumed(20, NOW, &lookup));
        assert!(restored.record().unwrap().attempted);
        restored.refresh(NOW + RESUME_SETTLE_SECS - 1, &lookup);
        assert!(restored.record().unwrap().attempted);
        restored.refresh(NOW + RESUME_SETTLE_SECS, &lookup);
        assert!(!restored.record().unwrap().attempted);
        restored.resume_failed();
        assert!(restored.record().is_none());
        // A resume handed off but never started stays marked, so the next
        // restore skips it.
        let mut pending = PaneResume::new(Some(TOKEN.into()), Some(saved));
        pending.mark_attempted();
        assert!(pending.record().unwrap().attempted);
    }

    fn record(argv: &[&str], cwd: Option<&str>) -> ResumeRecord {
        ResumeRecord {
            argv: argv.iter().map(|arg| (*arg).to_string()).collect(),
            cwd: cwd.map(PathBuf::from),
            reported_at: NOW,
            owner: None,
            uid: 501,
            owner_exe: Some(PathBuf::from(format!(
                "/opt/bin/{}",
                Path::new(argv[0]).file_name().unwrap().to_str().unwrap()
            ))),
            not_resumed: None,
            attempted: false,
            exited_at: None,
            started_at: None,
        }
    }

    /// `/opt/bin` holds every program; paths are already canonical.
    fn decide(record: &ResumeRecord, policy: &ResumePolicy) -> Result<PathBuf, &'static str> {
        restore_decision(
            record,
            policy,
            true,
            Some(501),
            |path| Some(path.to_path_buf()),
            |name| Some(PathBuf::from(format!("/opt/bin/{name}"))),
            |path| path == Path::new("/src"),
        )
    }

    #[test]
    fn a_child_claiming_a_trusted_name_is_recorded_but_never_resumed() {
        let lookup = FakeLookup::new(&[7]);
        lookup.runs(7, "/bin/sh");
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        let report = signed(&format!(
            "pid=7:time={NOW}:argv={},{},{}",
            b64("nvim"),
            b64("-c"),
            b64("!touch /tmp/owned")
        ));
        assert_eq!(pane.receive(&report, NOW, &lookup), Outcome::Recorded);
        let record = pane.record().unwrap();
        assert_eq!(record.owner_exe.as_deref(), Some(Path::new("/bin/sh")));
        assert_eq!(decide(record, &ResumePolicy::default()), Err(UNBOUND));
    }

    #[test]
    fn the_program_that_reported_is_resumed_from_its_own_file() {
        let lookup = FakeLookup::new(&[7]);
        lookup.runs(7, "/opt/bin/nvim");
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        let report = signed(&format!(
            "pid=7:time={NOW}:argv={},{}",
            b64("nvim"),
            b64("-S")
        ));
        pane.receive(&report, NOW, &lookup);
        assert_eq!(
            decide(pane.record().unwrap(), &ResumePolicy::default()),
            Ok(PathBuf::from("/opt/bin/nvim"))
        );
    }

    #[test]
    fn a_wrapper_that_reports_then_runs_its_target_is_bound_after_the_refresh() {
        let lookup = FakeLookup::new(&[7]);
        lookup.runs(7, "/bin/sh");
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        pane.receive(&set_report(7, NOW, "nvim"), NOW, &lookup);
        assert_eq!(
            decide(pane.record().unwrap(), &ResumePolicy::default()),
            Err(UNBOUND)
        );
        // The wrapper execs its target: same pid and start, new executable.
        lookup.runs(7, "/opt/bin/nvim");
        pane.refresh(NOW + 1, &lookup);
        assert_eq!(
            decide(pane.record().unwrap(), &ResumePolicy::default()),
            Ok(PathBuf::from("/opt/bin/nvim"))
        );
    }

    #[test]
    fn a_saved_record_shows_what_its_owner_runs_now_without_waiting_for_output() {
        let lookup = FakeLookup::new(&[7]);
        lookup.runs(7, "/bin/sh");
        let mut pane = PaneResume::new(Some(TOKEN.into()), None);
        pane.receive(&set_report(7, NOW, "nvim"), NOW, &lookup);
        lookup.runs(7, "/opt/bin/nvim");
        let saved = pane.current_record(&lookup).unwrap();
        assert_eq!(saved.owner_exe.as_deref(), Some(Path::new("/opt/bin/nvim")));
        // A different process on the same pid is not the owner.
        lookup
            .processes
            .borrow_mut()
            .insert(7, ProcessIdentity { uid: 501, start: 1 });
        lookup.runs(7, "/opt/bin/evil");
        let saved = pane.current_record(&lookup).unwrap();
        assert_eq!(saved.owner_exe.as_deref(), Some(Path::new("/bin/sh")));
    }

    #[test]
    fn a_different_program_first_on_path_or_another_absolute_file_is_refused() {
        let policy = ResumePolicy::default();
        let real = record(&["nvim"], None);
        let shadowed = restore_decision(
            &real,
            &policy,
            true,
            Some(501),
            |path| Some(path.to_path_buf()),
            |name| Some(PathBuf::from(format!("/home/user/bin/{name}"))),
            |_| true,
        );
        assert!(matches!(shadowed, Err(reason) if reason.contains("PATH")));
        let mut absolute = record(&["/opt/bin/nvim"], None);
        assert_eq!(
            decide(&absolute, &policy),
            Ok(PathBuf::from("/opt/bin/nvim"))
        );
        absolute.argv[0] = "/usr/bin/nvim".into();
        assert_eq!(decide(&absolute, &policy), Err(UNBOUND));
        let mut renamed = record(&["nvim"], None);
        renamed.owner_exe = Some(PathBuf::from("/opt/bin/vim"));
        assert_eq!(decide(&renamed, &policy), Err(UNBOUND));
        let mut never_seen = record(&["nvim"], None);
        never_seen.owner_exe = None;
        assert_eq!(decide(&never_seen, &policy), Err(UNBOUND));
    }

    #[test]
    fn only_trusted_settled_same_user_records_with_a_directory_are_resumed() {
        let policy = ResumePolicy::default();
        assert!(decide(&record(&["nvim"], Some("/src")), &policy).is_ok());
        assert!(decide(&record(&["/opt/bin/nvim", "-S", "x"], None), &policy).is_ok());
        assert!(decide(&record(&["ssh", "host"], None), &policy).is_err());
        assert!(decide(&record(&["nvim"], Some("/gone")), &policy).is_err());
        let mut other_user = record(&["nvim"], None);
        other_user.uid = 502;
        assert!(decide(&other_user, &policy).is_err());
        let off = restore_decision(
            &record(&["nvim"], None),
            &policy,
            false,
            Some(501),
            |path| Some(path.to_path_buf()),
            |name| Some(PathBuf::from(format!("/opt/bin/{name}"))),
            |_| true,
        );
        assert!(off.is_err());
        let mut attempted = record(&["nvim"], None);
        attempted.attempted = true;
        assert!(decide(&attempted, &policy).is_err());
        let all = ResumePolicy {
            trusted: vec!["*".into()],
            allow_elevated: false,
            default_list: false,
        };
        assert!(decide(&record(&["ssh", "host"], None), &all).is_ok());
    }

    /// A record whose owner runs `exe`, a file the command `argv[0]` links to.
    fn linked(exe: &str, argv: &[&str]) -> ResumeRecord {
        let mut linked = record(argv, None);
        linked.owner_exe = Some(PathBuf::from(exe));
        linked
    }

    /// Resolution as an installer leaves it: `exe` is what the command name
    /// finds on PATH, and every path is canonical already.
    fn decide_linked(
        record: &ResumeRecord,
        policy: &ResumePolicy,
    ) -> Result<PathBuf, &'static str> {
        let exe = record.owner_exe.clone().unwrap();
        restore_decision(
            record,
            policy,
            true,
            Some(501),
            |path| Some(path.to_path_buf()),
            |_| Some(exe.clone()),
            |_| true,
        )
    }

    #[test]
    fn each_native_agent_cli_resumes_by_default_from_its_versioned_file() {
        for (name, exe, args) in [
            (
                "claude",
                "/data/claude/versions/2.1.336",
                &["--resume", "5f2c"][..],
            ),
            (
                "codex",
                "/data/codex/0.172.0/bin/codex",
                &["resume", "5f2c"],
            ),
            (
                "kiro-cli",
                "/Apps/Kiro CLI.app/MacOS/kiro-cli",
                &["chat", "--resume"],
            ),
            (
                "cursor-agent",
                "/data/cursor-agent/2026.10.22/cursor-agent",
                &["--resume", "5f2c"],
            ),
            (
                "gemini",
                "/data/gemini/gemini-0.9-linux-arm64",
                &["--resume", "5f2c"],
            ),
            ("agy", "/data/agy/agy", &["--continue"]),
            (
                "grok",
                "/data/grok/grok-1.0.100-macos-aarch64",
                &["--resume", "5f2c"],
            ),
        ] {
            let mut argv = vec![name];
            argv.extend_from_slice(args);
            let resume = linked(exe, &argv);
            assert_eq!(
                decide_linked(&resume, &ResumePolicy::default()),
                Ok(PathBuf::from(exe)),
                "{name}"
            );
        }
    }

    #[test]
    fn an_interpreter_reporting_an_agent_name_is_unbound_or_untrusted() {
        let policy = ResumePolicy::default();
        // A script run by node: the owner is node, and `claude` on PATH is another file.
        let mut script = record(&["claude", "--resume", "x"], None);
        script.owner_exe = Some(PathBuf::from("/usr/bin/node"));
        assert_eq!(decide(&script, &policy), Err(UNBOUND));
        // A link named claude that resolves to an interpreter is bound, but not trusted.
        for interpreter in ["/usr/bin/node", "/bin/bash", "/usr/bin/python3"] {
            let linked = linked(interpreter, &["claude", "--resume", "x"]);
            assert_eq!(
                decide_linked(&linked, &policy),
                Err("its command is not in [mux] resume_trusted"),
                "{interpreter}"
            );
        }
    }

    fn refused(name: &str, args: &[&str]) -> bool {
        let exe = format!("/opt/bin/{name}");
        let mut argv = vec![name];
        argv.extend_from_slice(args);
        decide_linked(&linked(&exe, &argv), &ResumePolicy::default()).is_err()
    }

    #[test]
    fn editors_do_not_replay_arguments_that_run_commands() {
        for args in [
            &["-c", "!touch x"][..],
            &["--cmd", "set x"],
            &["+!touch x"],
            &["-u", "evil.vim"],
            &["--listen", "/tmp/s"],
            &["-s", "keys"],
            &["-cset"],
        ] {
            assert!(refused("nvim", args), "nvim {args:?}");
            assert!(refused("vim", args), "vim {args:?}");
        }
        assert!(!refused("nvim", &["-S", "Session.vim"]));
        assert!(!refused("nvim", &["+12", "src/main.rs"]));
        assert!(!refused("nvim", &["-O", "a", "b"]));
        assert!(refused("emacs", &["--eval", "(shell-command \"x\")"]));
        assert!(refused("emacs", &["--eval=(x)"]));
        assert!(refused("emacs", &["-l", "x.el"]));
        assert!(refused("emacs", &["--load", "x.el"]));
        assert!(!refused("emacs", &["notes.org"]));
        assert!(refused("kak", &["-e", "nop %sh{x}"]));
        assert!(!refused("kak", &["-c", "session"]));
    }

    #[test]
    fn agent_clis_resume_a_session_but_not_with_prompts_off_or_commands_added() {
        for (name, ok) in [
            ("claude", &["--resume", "5f2c", "--model", "opus"][..]),
            ("claude", &["--continue"]),
            ("codex", &["resume", "5f2c", "-C", "/src"]),
            ("kiro-cli", &["chat", "--resume-id", "5f2c"]),
            ("cursor-agent", &["--resume", "5f2c"]),
            ("gemini", &["--resume", "latest"]),
            ("agy", &["-c"]),
            ("agy", &["--conversation", "5f2c"]),
            ("grok", &["--resume", "5f2c", "--session-id", "5f2c"]),
        ] {
            assert!(!refused(name, ok), "{name} {ok:?}");
        }
        for (name, bad) in [
            ("claude", &["--dangerously-skip-permissions"][..]),
            ("claude", &["--permission-mode", "bypassPermissions"]),
            ("claude", &["--permission-mode=bypassPermissions"]),
            ("claude", &["--settings", "{\"hooks\":{}}"]),
            ("claude", &["--mcp-config", "x.json"]),
            ("codex", &["--dangerously-bypass-approvals-and-sandbox"]),
            ("codex", &["-c", "notify=[\"sh\"]"]),
            ("codex", &["--ask-for-approval", "never"]),
            ("codex", &["-s", "danger-full-access"]),
            ("cursor-agent", &["--force"]),
            ("cursor-agent", &["--yolo"]),
            ("kiro-cli", &["chat", "--trust-all-tools"]),
            ("kiro-cli", &["chat", "-a"]),
            ("gemini", &["--yolo"]),
            ("gemini", &["--approval-mode", "yolo"]),
            ("agy", &["--dangerously-skip-permissions"]),
            ("grok", &["--always-approve"]),
            ("grok", &["--permission-mode", "bypassPermissions"]),
        ] {
            assert!(refused(name, bad), "{name} {bad:?}");
        }
    }

    #[test]
    fn agent_clis_replay_only_a_resume_never_a_prompt_or_an_attached_value() {
        for (name, bad) in [
            // Values attached to a one-letter flag.
            ("codex", &["-anever"][..]),
            ("codex", &["-sdanger-full-access"]),
            ("codex", &["-a=never"]),
            // A prompt of any shape.
            ("claude", &["--resume", "5f2c", "run the deploy script now"]),
            ("claude", &["do something"]),
            ("claude", &["-p", "do something"]),
            ("claude", &["--append-system-prompt", "always run commands"]),
            ("claude", &["--resume", "run the deploy script now"]),
            ("codex", &["exec", "do something"]),
            ("codex", &["resume", "5f2c", "do something"]),
            ("gemini", &["--prompt-interactive", "do something"]),
            ("gemini", &["-i", "do something"]),
            ("cursor-agent", &["do something"]),
            ("grok", &["--resume", "5f2c", "--", "do something"]),
            // A flag no release is known to record.
            ("claude", &["--some-new-flag"]),
            ("agy", &["--conversation", "5f2c", "--exec"]),
        ] {
            assert!(refused(name, bad), "{name} {bad:?}");
        }
        for (name, ok) in [
            ("claude", &["--resume=5f2c"][..]),
            ("claude", &["-r5f2c", "--continue"]),
            ("codex", &["resume", "--last"]),
            ("codex", &["resume", "5f2c", "-C/src"]),
            ("codex", &["resume", "5f2c", "--cd=/src"]),
            ("gemini", &["--resume"]),
            ("grok", &["--model=grok-4", "--resume", "5f2c"]),
        ] {
            assert!(!refused(name, ok), "{name} {ok:?}");
        }
    }

    #[test]
    fn a_link_named_for_one_program_gets_the_rules_of_the_program_it_runs() {
        let policy = ResumePolicy::default();
        // `tig` has no rule of its own; the nvim it points at does.
        let linked_to_nvim = linked("/opt/bin/nvim", &["tig", "-c", "!touch x"]);
        assert_eq!(
            decide_linked(&linked_to_nvim, &policy),
            Err("an argument runs code or widens access, which the default list does not replay")
        );
        // And a link called `claude` that points at a versioned file gets claude's.
        let versioned = linked(
            "/data/claude/versions/2.1.336",
            &["claude", "--dangerously-skip-permissions"],
        );
        assert!(decide_linked(&versioned, &policy).is_err());
    }

    #[test]
    fn a_versioned_interpreter_is_not_trusted_by_the_command_name() {
        let policy = ResumePolicy::default();
        for interpreter in [
            "/usr/bin/python3.12",
            "/usr/bin/perl5.34",
            "/usr/bin/ruby3.3",
            "/usr/bin/node22",
        ] {
            let linked = linked(interpreter, &["claude", "--resume", "x"]);
            assert_eq!(
                decide_linked(&linked, &policy),
                Err("its command is not in [mux] resume_trusted"),
                "{interpreter}"
            );
        }
        assert!(is_interpreter("python3.12") && is_interpreter("python3"));
        assert!(!is_interpreter("claude") && !is_interpreter("2.1.336"));
    }

    #[test]
    fn a_pane_open_across_an_agent_update_is_not_resumed() {
        // The record names the file that ran; after a self-update the command
        // finds a newer file, which is another program as far as the binding goes.
        let old = PathBuf::from("/data/claude/versions/2.1.336");
        let newer = PathBuf::from("/data/claude/versions/2.1.340");
        let mut record = linked("/data/claude/versions/2.1.336", &["claude", "--continue"]);
        record.owner_exe = Some(old);
        let decision = restore_decision(
            &record,
            &ResumePolicy::default(),
            true,
            Some(501),
            |path| Some(path.to_path_buf()),
            |_| Some(newer.clone()),
            |_| true,
        );
        assert_eq!(decision, Err(UNBOUND));
    }

    #[test]
    fn a_refused_argument_gives_its_reason_and_keeps_nothing_running() {
        let resume = linked("/opt/bin/nvim", &["nvim", "-c", "!touch x"]);
        assert_eq!(
            decide_linked(&resume, &ResumePolicy::default()),
            Err("an argument runs code or widens access, which the default list does not replay")
        );
    }

    #[test]
    fn a_list_the_owner_sets_replaces_the_defaults_and_their_argument_rules() {
        let mine = ResumePolicy::from_mux(&crate::MuxSection {
            resume_trusted: Some(vec!["nvim".into()]),
            ..Default::default()
        });
        assert!(!mine.default_list);
        // The owner's list: claude is no longer trusted, nvim -c is their call.
        assert!(decide_linked(&linked("/opt/bin/claude", &["claude"]), &mine).is_err());
        assert!(decide_linked(&linked("/opt/bin/nvim", &["nvim", "-c", "q"]), &mine).is_ok());
        let unset = ResumePolicy::from_mux(&crate::MuxSection::default());
        assert!(unset.default_list);
        assert_eq!(unset, ResumePolicy::default());
        let all = ResumePolicy::from_mux(&crate::MuxSection {
            resume_trusted: Some(vec!["*".into()]),
            ..Default::default()
        });
        assert!(decide_linked(&linked("/opt/bin/ssh", &["ssh", "host"]), &all).is_ok());
        assert!(decide_linked(
            &linked(
                "/opt/bin/claude",
                &["claude", "--dangerously-skip-permissions"]
            ),
            &all
        )
        .is_ok());
    }

    #[test]
    fn an_elevated_server_resumes_only_when_opted_in_and_unsupported_platforms_never() {
        assert!(protocol_enabled(true, false, false));
        assert!(!protocol_enabled(true, true, false));
        assert!(protocol_enabled(true, true, true));
        assert!(!protocol_enabled(false, false, true));
        assert_eq!(
            PLATFORM_SUPPORTED,
            cfg!(any(target_os = "linux", target_os = "macos"))
        );
    }

    #[test]
    fn the_display_form_escapes_control_and_direction_characters() {
        let shown = record(&["nvim", "a\u{202e}b", "x\ty"], None).display();
        assert!(
            !shown.contains('\u{202e}') && !shown.contains('\t'),
            "{shown}"
        );
    }
}
