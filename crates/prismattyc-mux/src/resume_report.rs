// SPDX-License-Identifier: MIT
//! `pmux resume set`: report a pane's resume command (OSC 7577) for a program
//! that does not implement the protocol itself, such as a hook or a script.
//!
//! The report is the one a program would write: `pid`, `time`, `argv` and an
//! optional `cwd`, or `clear=1`, signed with the pane's `OSC7577_TOKEN` and
//! written to the controlling terminal. The server checks it exactly as it
//! checks any other report, so the owner pid must be a live process of the
//! pane whose executable is the reported program. `pmux` itself exits at
//! once, so the owner is the nearest ancestor that runs that program, or the
//! process named with `--pid`. This runs only when the command is invoked; it
//! adds nothing to the input or render path.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context as _, Result};
use base64::Engine as _;

use crate::program_resume::mac_hex;

/// A longest whole report the server reads, counting `ESC ]`, `7577`, `;` and
/// the terminator.
const MAX_REPORT_BYTES: usize = 2048;

/// How many ancestors are searched for the owner.
const MAX_ANCESTORS: usize = 32;

/// How many ancestors a clear with no program and no `--pid` reports for. The
/// terminal keeps only the newest 8 reports that arrive together, so this must
/// not exceed 8 for every report to count.
const MAX_CLEAR_OWNERS: usize = 8;

/// What `pmux resume set` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The command to resume with; empty with `clear` to remove the record.
    pub argv: Vec<String>,
    /// The directory to resume in; `None` means the current directory.
    pub cwd: Option<PathBuf>,
    /// The process that owns the record; `None` finds it among the ancestors.
    pub pid: Option<u32>,
    /// Remove the record instead of setting it.
    pub clear: bool,
}

/// Parse the arguments after `pmux resume set`.
pub fn parse(args: &[String]) -> Result<Request> {
    let mut request = Request {
        argv: Vec::new(),
        cwd: None,
        pid: None,
        clear: false,
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--" => {
                request.argv = iter.by_ref().cloned().collect();
            }
            "--clear" => request.clear = true,
            "--cwd" => {
                let dir = iter.next().context("--cwd needs a directory")?;
                request.cwd = Some(PathBuf::from(dir));
            }
            "--pid" => {
                let pid = iter.next().context("--pid needs a process id")?;
                request.pid = Some(pid.parse().context("--pid must be a process id")?);
            }
            other => bail!("unknown argument {other:?}; {USAGE}"),
        }
    }
    if request.clear && request.cwd.is_some() {
        bail!("--cwd does not go with --clear; {USAGE}");
    }
    if !request.clear && request.argv.is_empty() {
        bail!("no command to resume; {USAGE}");
    }
    validate(&request)?;
    Ok(request)
}

/// The usage line.
pub const USAGE: &str =
    "usage: pmux resume set [--cwd DIR] [--pid PID] -- COMMAND [ARGS...] | pmux resume set --clear [--pid PID] [-- COMMAND]";

fn has_control(text: &str) -> bool {
    text.chars()
        .any(|ch| matches!(ch, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}'))
}

/// Refuse here what the server would refuse after signing, because a refused
/// report also removes the owner's earlier record.
fn validate(request: &Request) -> Result<()> {
    if let Some(program) = request.argv.first() {
        let bare = !program.is_empty() && !program.starts_with('-') && !program.contains('/');
        if !(bare || Path::new(program).is_absolute()) {
            bail!("the program must be a bare name or an absolute path, not {program:?}");
        }
    }
    for arg in &request.argv {
        if has_control(arg) {
            bail!("an argument has a control character (such as a newline), which a resume report cannot carry");
        }
    }
    if let Some(dir) = &request.cwd {
        if has_control(&dir.to_string_lossy()) {
            bail!("the directory has a control character, which a resume report cannot carry");
        }
    }
    Ok(())
}

fn encode(text: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(text)
}

/// The directory a set resumes in: `--cwd` made absolute against `cwd`, or
/// `cwd` itself. It must carry in a report.
pub fn resume_dir(request: &Request, cwd: &Path) -> Result<String> {
    let dir = match request.cwd.as_deref() {
        Some(dir) if dir.is_absolute() => dir.to_path_buf(),
        Some(dir) => cwd.join(dir),
        None => cwd.to_path_buf(),
    };
    if !dir.is_absolute() {
        bail!("the directory {} is not absolute", dir.display());
    }
    let Some(text) = dir.to_str() else {
        bail!("the directory is not valid UTF-8, which a resume report cannot carry");
    };
    if has_control(text) {
        bail!("the directory has a control character, which a resume report cannot carry");
    }
    Ok(text.to_string())
}

/// The report body before the MAC for `pid` at `time`. `dir` comes from
/// [`resume_dir`].
pub fn body(request: &Request, pid: u32, time: u64, dir: &str) -> String {
    if request.clear {
        return format!("pid={pid}:time={time}:clear=1");
    }
    let argv = request
        .argv
        .iter()
        .map(|arg| encode(arg))
        .collect::<Vec<_>>()
        .join(",");
    format!("pid={pid}:time={time}:argv={argv}:cwd={}", encode(dir))
}

/// The escape sequence that carries `body`, signed with `token`.
pub fn sequence(body: &str, token: &str) -> Vec<u8> {
    let mac = mac_hex(body.as_bytes(), token);
    format!("\x1b]7577;{body}:mac={mac}\x07").into_bytes()
}

/// The nearest process from `start` upward (itself first) that runs `program`.
///
/// A bare name matches the executable's file name; an absolute path must be
/// the same file. `parent` and `executable` look processes up.
pub fn find_owner(
    program: &str,
    start: u32,
    parent: impl Fn(u32) -> Option<u32>,
    executable: impl Fn(u32) -> Option<PathBuf>,
) -> Option<u32> {
    let mut pid = start;
    for _ in 0..MAX_ANCESTORS {
        if pid <= 1 {
            return None;
        }
        if let Some(exe) = executable(pid) {
            let matches = if Path::new(program).is_absolute() {
                Path::new(program)
                    .canonicalize()
                    .is_ok_and(|path| path == exe)
            } else {
                exe.file_name().and_then(|name| name.to_str()) == Some(program)
            };
            if matches {
                return Some(pid);
            }
        }
        pid = parent(pid)?;
    }
    None
}

/// The parents of `start`, nearest first, up to `limit`. `start` itself is a
/// short-lived `pmux` and owns no record.
pub fn ancestors(start: u32, parent: impl Fn(u32) -> Option<u32>, limit: usize) -> Vec<u32> {
    let mut found = Vec::new();
    let mut pid = start;
    while found.len() < limit {
        match parent(pid) {
            Some(next) if next > 1 => {
                found.push(next);
                pid = next;
            }
            _ => break,
        }
    }
    found
}

/// The signed sequences that carry `request`, one per owner pid. A set has one;
/// a clear without `--pid` or a program has one per ancestor, because the
/// server only removes the record of the pid that owns it.
pub fn sequences(
    request: &Request,
    token: &str,
    time: u64,
    cwd: &Path,
    start: u32,
    parent: impl Fn(u32) -> Option<u32> + Copy,
    executable: impl Fn(u32) -> Option<PathBuf> + Copy,
) -> Result<Vec<Vec<u8>>> {
    let owners = match (request.pid, request.argv.first()) {
        (Some(pid), _) => vec![pid],
        (None, Some(program)) => {
            let owner = find_owner(program, start, parent, executable).with_context(|| {
                format!(
                    "no running process of {program:?} above this command; start it first or pass --pid"
                )
            })?;
            vec![owner]
        }
        (None, None) => ancestors(start, parent, MAX_CLEAR_OWNERS),
    };
    if owners.is_empty() {
        bail!("no process to report for");
    }
    let dir = if request.clear {
        String::new()
    } else {
        resume_dir(request, cwd)?
    };
    owners
        .into_iter()
        .map(|pid| {
            let sequence = sequence(&body(request, pid, time, &dir), token);
            if sequence.len() > MAX_REPORT_BYTES {
                bail!("the resume command is too long for one report ({MAX_REPORT_BYTES} bytes)");
            }
            Ok(sequence)
        })
        .collect()
}

/// Run `pmux resume set` with the arguments after the verb's `set`.
pub fn run(args: &[String]) -> Result<()> {
    let request = parse(args)?;
    #[cfg(unix)]
    {
        use std::io::Write as _;
        let Ok(token) = std::env::var(crate::program_resume::TOKEN_ENV) else {
            bail!("this terminal does not take resume reports (OSC7577_TOKEN is not set)");
        };
        let cwd = std::env::current_dir().context("cannot read the current directory")?;
        let sequences = sequences(
            &request,
            &token,
            crate::program_resume::unix_now(),
            &cwd,
            std::process::id(),
            crate::procinfo::process_parent,
            crate::procinfo::process_executable,
        )?;
        let mut tty = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/tty")
            .context("no terminal to report to")?;
        for sequence in sequences {
            tty.write_all(&sequence)?;
        }
        tty.flush()?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = request;
        bail!("program resume is not available on this system");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::program_resume::{check, Verdict};

    fn work() -> PathBuf {
        std::env::temp_dir().join("work")
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_string()).collect()
    }

    fn request(list: &[&str]) -> Request {
        parse(&args(list)).unwrap()
    }

    fn verdict_for(request: &Request, token: &str, signed_with: &str) -> Verdict {
        let dir = resume_dir(request, work().as_path()).unwrap();
        let body = body(request, 4242, 1_000, &dir);
        let sequence = sequence(&body, signed_with);
        let text = String::from_utf8(sequence).unwrap();
        let inner = text
            .strip_prefix("\x1b]7577;")
            .and_then(|rest| rest.strip_suffix('\x07'))
            .unwrap();
        check(inner.as_bytes(), token, 1_000, |_| None)
    }

    #[test]
    fn a_set_report_decodes_to_the_command_and_directory_given() {
        let app = work().join("app");
        let request = request(&[
            "--cwd",
            app.to_str().unwrap(),
            "--",
            "nvim",
            "-S",
            "a b.vim",
            "é",
        ]);
        match verdict_for(&request, "tok", "tok") {
            Verdict::Set { pid, argv, cwd, .. } => {
                assert_eq!(pid, 4242);
                assert_eq!(argv, ["nvim", "-S", "a b.vim", "é"]);
                assert_eq!(cwd, Some(app));
            }
            other => panic!("expected a set, got {other:?}"),
        }
    }

    #[test]
    fn a_relative_directory_is_reported_as_an_absolute_one() {
        match verdict_for(&request(&["--cwd", "sub/dir", "--", "nvim"]), "tok", "tok") {
            Verdict::Set { cwd, .. } => {
                assert_eq!(cwd, Some(work().join("sub/dir")));
            }
            other => panic!("expected a set, got {other:?}"),
        }
    }

    #[test]
    fn the_current_directory_is_reported_when_none_is_given() {
        match verdict_for(&request(&["--", "nvim"]), "tok", "tok") {
            Verdict::Set { cwd, .. } => assert_eq!(cwd, Some(work())),
            other => panic!("expected a set, got {other:?}"),
        }
    }

    #[test]
    fn a_clear_report_is_a_clear_for_its_owner() {
        assert!(matches!(
            verdict_for(&request(&["--clear"]), "tok", "tok"),
            Verdict::Clear {
                pid: 4242,
                time: 1_000
            }
        ));
    }

    #[test]
    fn a_report_signed_with_another_token_is_ignored() {
        let request = request(&["--", "nvim"]);
        assert!(matches!(
            verdict_for(&request, "pane-token", "other-token"),
            Verdict::Ignored(_)
        ));
    }

    #[test]
    fn the_owner_is_the_nearest_ancestor_running_the_program() {
        let parents = |pid: u32| match pid {
            10 => Some(20),
            20 => Some(30),
            30 => Some(40),
            _ => None,
        };
        let exe = |pid: u32| match pid {
            10 => Some(PathBuf::from("/usr/bin/pmux")),
            20 => Some(PathBuf::from("/bin/sh")),
            30 => Some(PathBuf::from("/usr/bin/nvim")),
            40 => Some(PathBuf::from("/usr/bin/nvim")),
            _ => None,
        };
        assert_eq!(find_owner("nvim", 10, parents, exe), Some(30));
        assert_eq!(find_owner("emacs", 10, parents, exe), None);
    }

    #[test]
    fn a_set_with_no_such_ancestor_fails_instead_of_guessing() {
        let error = sequences(
            &request(&["--", "nvim"]),
            "tok",
            1_000,
            work().as_path(),
            10,
            |_| None,
            |_| Some(PathBuf::from("/bin/sh")),
        )
        .unwrap_err();
        assert!(error.to_string().contains("no running process"), "{error}");
    }

    #[test]
    fn a_clear_without_a_program_reports_for_every_ancestor() {
        let sequences = sequences(
            &request(&["--clear"]),
            "tok",
            1_000,
            work().as_path(),
            10,
            |pid| (pid < 30).then_some(pid + 10),
            |_| None,
        )
        .unwrap();
        assert_eq!(sequences.len(), 2);
        assert!(String::from_utf8_lossy(&sequences[0]).contains("pid=20:"));
        assert!(String::from_utf8_lossy(&sequences[1]).contains("pid=30:"));
    }

    #[test]
    fn a_directory_that_cannot_be_carried_is_refused_even_when_it_is_the_current_one() {
        let bad = work().join("a\nb");
        let error = sequences(
            &request(&["--", "nvim"]),
            "tok",
            1_000,
            &bad,
            10,
            |_| None,
            |_| Some(PathBuf::from("nvim")),
        )
        .unwrap_err();
        assert!(error.to_string().contains("control character"), "{error}");
        assert!(resume_dir(&request(&["--", "nvim"]), Path::new("relative")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_that_is_not_utf8_is_refused_not_signed_as_another_one() {
        use std::os::unix::ffi::OsStrExt as _;
        let bad = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/bad\xff"));
        let error = resume_dir(&request(&["--", "nvim"]), &bad).unwrap_err();
        assert!(error.to_string().contains("UTF-8"), "{error}");
        let error = sequences(
            &request(&["--", "nvim"]),
            "tok",
            1_000,
            &bad,
            10,
            |_| None,
            |_| Some(PathBuf::from("nvim")),
        )
        .unwrap_err();
        assert!(error.to_string().contains("UTF-8"), "{error}");
    }

    #[test]
    fn a_clear_never_reports_more_than_the_terminal_keeps() {
        let sequences = sequences(
            &request(&["--clear"]),
            "tok",
            1_000,
            work().as_path(),
            100,
            |pid| Some(pid + 1),
            |_| None,
        )
        .unwrap();
        assert_eq!(sequences.len(), 8);
        assert!(String::from_utf8_lossy(&sequences[0]).contains("pid=101:"));
    }

    #[test]
    fn a_command_the_protocol_cannot_carry_is_refused_before_anything_is_signed() {
        for list in [
            &["--", "nvim", "a\nb"][..],
            &["--", "nvim", "a\u{7f}"][..],
            &["--", "./run.sh"][..],
            &["--", "-nvim"][..],
            &["--", ""][..],
            &["--cwd", "a\nb", "--", "nvim"][..],
        ] {
            assert!(parse(&args(list)).is_err(), "{list:?}");
        }
        let absolute = std::env::current_exe().unwrap();
        assert!(parse(&args(&["--", absolute.to_str().unwrap(), "-S", "a b"])).is_ok());
    }

    #[test]
    fn an_explicit_pid_is_the_only_owner() {
        let sequences = sequences(
            &request(&["--pid", "77", "--", "nvim"]),
            "tok",
            1_000,
            work().as_path(),
            10,
            |_| None,
            |_| None,
        )
        .unwrap();
        assert_eq!(sequences.len(), 1);
        assert!(String::from_utf8_lossy(&sequences[0]).contains("pid=77:"));
    }

    #[test]
    fn a_report_over_the_size_limit_is_refused() {
        let long = "x".repeat(2000);
        let error = sequences(
            &request(&["--pid", "77", "--", "nvim", &long]),
            "tok",
            1_000,
            work().as_path(),
            10,
            |_| None,
            |_| None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("too long"), "{error}");
    }

    #[test]
    fn bad_arguments_are_refused() {
        assert!(parse(&args(&[])).is_err());
        assert!(parse(&args(&["--clear", "--cwd", "/x"])).is_err());
        assert!(parse(&args(&["--pid", "abc", "--", "nvim"])).is_err());
        assert!(parse(&args(&["--bogus"])).is_err());
        assert!(parse(&args(&["--cwd"])).is_err());
    }
}
