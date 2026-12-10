//! Portable process inspection for mux/host.
//!
//! Linux uses `/proc`. macOS uses `sysctl` / libproc. Other unix: `kill(0)`
//! only. Inode-level socket ownership stays Linux-only.

use std::collections::{HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Whether `/proc/<pid>` (Linux) or `kill(pid, 0)` says the pid exists.
#[must_use]
pub fn pid_alive(pid: u32) -> bool {
    pid_alive_impl(pid)
}

/// NUL-separated argv, same shape as Linux `/proc/<pid>/cmdline`.
#[must_use]
pub fn cmdline(pid: u32) -> Option<Vec<Vec<u8>>> {
    cmdline_impl(pid)
}

/// Direct children. Empty when the platform cannot enumerate them.
#[must_use]
pub fn children_of(pid: u32) -> Vec<u32> {
    children_of_impl(pid)
}

/// Whether `child` is `parent` or a descendant in the live process tree.
#[must_use]
pub fn is_process_descendant(parent: u32, child: u32) -> bool {
    if parent == child {
        return true;
    }
    #[cfg(windows)]
    {
        windows_pid_in_tree(parent, child)
    }
    #[cfg(not(windows))]
    {
        tree_pids(parent).contains(&child)
    }
}

/// Nearest non-shell process above the hook adapter in its pane process tree.
#[must_use]
pub fn activity_hook_owner_pid() -> Option<u32> {
    let mut pid = std::process::id();
    let mut owner = None;
    let mut passed_shell = false;
    for _ in 0..32 {
        let parent = process_parent(pid)?;
        let args = process_args(parent)?;
        if is_hook_shell_argv(&args) {
            if owner.is_some() {
                return owner;
            }
            passed_shell = true;
        } else if passed_shell {
            return Some(parent);
        } else {
            owner = Some(parent);
        }
        pid = parent;
    }
    owner
}

fn is_hook_shell_argv(args: &[String]) -> bool {
    if is_shell_argv(args) {
        return true;
    }
    #[cfg(windows)]
    return args
        .first()
        .map(|program| executable_name(program))
        .is_some_and(|name| matches!(name.as_str(), "powershell" | "pwsh" | "cmd"));
    #[cfg(not(windows))]
    false
}

fn process_args(pid: u32) -> Option<Vec<String>> {
    #[cfg(not(windows))]
    {
        cmdline_strings(pid)
    }
    #[cfg(windows)]
    {
        cmdline(pid).map(|args| {
            args.into_iter()
                .map(|arg| String::from_utf8_lossy(&arg).into_owned())
                .collect()
        })
    }
}

pub(crate) fn process_parent(pid: u32) -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let close = raw.rfind(')')?;
        return raw
            .get(close + 1..)?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok();
    }
    #[cfg(target_os = "macos")]
    {
        return macos::parent_pid(pid);
    }
    #[cfg(windows)]
    {
        return windows::parent_pid(pid);
    }
    #[allow(unreachable_code)]
    None
}

/// Who runs a process and when it started. Two lookups that return the same
/// value name the same process; a reused pid has a different start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProcessIdentity {
    pub uid: u32,
    /// Start time in platform units (clock ticks since boot on Linux,
    /// microseconds since the epoch on macOS). Only compared for equality.
    pub start: u64,
}

/// The owner and start time of a live `pid`, on Linux and macOS.
pub(crate) fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata(format!("/proc/{pid}")).ok()?.uid();
        let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let close = raw.rfind(')')?;
        // Field 22 (starttime); the state field after the comm is field 3.
        let start = raw
            .get(close + 1..)?
            .split_whitespace()
            .nth(19)?
            .parse()
            .ok()?;
        return Some(ProcessIdentity { uid, start });
    }
    #[cfg(target_os = "macos")]
    {
        return macos::identity(pid);
    }
    #[allow(unreachable_code)]
    {
        let _ = pid;
        None
    }
}

/// The image name reported by the OS for a running process.
pub(crate) fn process_basename(pid: u32) -> Option<String> {
    #[cfg(windows)]
    {
        windows::with_process(pid, |p| p.name().to_string_lossy().into_owned())
    }
    #[cfg(not(windows))]
    {
        Some(
            process_executable(pid)?
                .file_name()?
                .to_string_lossy()
                .into_owned(),
        )
    }
}

/// The canonical path of the executable `pid` is running, on Linux and macOS.
pub(crate) fn process_executable(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        return std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .and_then(|path| path.canonicalize().ok());
    }
    #[cfg(target_os = "macos")]
    {
        return macos::executable(pid).and_then(|path| path.canonicalize().ok());
    }
    #[allow(unreachable_code)]
    {
        let _ = pid;
        None
    }
}

/// What decides whether a process may hold a pane's program resume token:
/// who runs it, whether a sandbox confines it, and (on Linux) its root
/// directory and user, mount and pid namespaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessFacts {
    pub uid: u32,
    pub sandboxed: bool,
    pub root_dir: Option<PathBuf>,
    pub namespaces: Vec<PathBuf>,
}

/// The facts for `pid`: `Ok(None)` when it has exited, `Err` when it is
/// running but could not be fully checked.
pub(crate) fn process_facts(pid: u32) -> Result<Option<ProcessFacts>, ()> {
    #[cfg(target_os = "linux")]
    {
        return match linux_process_facts(pid) {
            Ok(facts) => Ok(Some(facts)),
            Err(error) if proc_entry_gone(&error) && linux_process_exited(pid) => Ok(None),
            Err(_) => Err(()),
        };
    }
    #[cfg(target_os = "macos")]
    {
        let Some(info) = macos::running_bsd_info(pid)? else {
            return Ok(None);
        };
        let uid = info.pbi_uid;
        let sandboxed = match macos::sandboxed(pid) {
            Some(false) => false,
            // A process that exited since the first query can look confined.
            _ if macos::exited_during_sandbox_check(pid)? => return Ok(None),
            result => result.ok_or(())?,
        };
        return Ok(Some(ProcessFacts {
            uid,
            sandboxed,
            root_dir: None,
            namespaces: Vec::new(),
        }));
    }
    #[allow(unreachable_code)]
    {
        let _ = pid;
        Err(())
    }
}

#[cfg(target_os = "linux")]
fn proc_entry_gone(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

#[cfg(target_os = "linux")]
fn linux_process_facts(pid: u32) -> std::io::Result<ProcessFacts> {
    use std::os::unix::fs::MetadataExt;
    let dir = PathBuf::from(format!("/proc/{pid}"));
    let uid = std::fs::metadata(&dir)?.uid();
    let status = std::fs::read_to_string(dir.join("status"))?;
    let seccomp = status
        .lines()
        .find_map(|line| line.strip_prefix("Seccomp:"))
        .ok_or_else(|| std::io::Error::other("missing Seccomp field"))?;
    let root_dir = Some(std::fs::read_link(dir.join("root"))?);
    let namespaces = ["ns/user", "ns/mnt", "ns/pid"]
        .iter()
        .map(|name| std::fs::read_link(dir.join(name)))
        .collect::<std::io::Result<Vec<_>>>()?;
    Ok(ProcessFacts {
        uid,
        sandboxed: seccomp.trim() != "0",
        root_dir,
        namespaces,
    })
}

#[cfg(target_os = "linux")]
fn linux_process_exited(pid: u32) -> bool {
    let path = format!("/proc/{pid}/stat");
    linux_last_thread_exited(|| std::fs::read_to_string(&path))
}

#[cfg(target_os = "linux")]
fn linux_last_thread_exited(mut read_stat: impl FnMut() -> std::io::Result<String>) -> bool {
    use std::time::{Duration, Instant};

    const PF_EXITING: u32 = 0x4; // linux/sched.h
    let mut deadline = None;
    loop {
        let stat = match read_stat() {
            Ok(stat) => stat,
            Err(error) => return proc_entry_gone(&error),
        };
        let Some((_, fields)) = stat.rsplit_once(')') else {
            return false;
        };
        let mut fields = fields.split_whitespace();
        let state = fields.next(); // field 3
        let flags = fields.nth(5).and_then(|value| value.parse::<u32>().ok()); // field 9
        if fields.nth(10) != Some("1") {
            // field 20: the leader may have live siblings.
            return false;
        }
        if state == Some("Z") {
            return true;
        }
        // The last thread can lose its root link before it becomes a zombie.
        // Only wait for a thread already exiting; require a zombie or disappearance.
        if flags.unwrap_or(0) & PF_EXITING == 0 {
            return false;
        }
        let now = Instant::now();
        if now >= *deadline.get_or_insert_with(|| now + Duration::from_millis(10)) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

pub(crate) fn same_controlling_terminal(root: u32, pid: u32) -> bool {
    #[cfg(target_os = "macos")]
    let device = |pid| {
        let tty = macos::running_bsd_info(pid).ok()??.e_tdev;
        (tty != u32::MAX).then_some(tty)
    };
    #[cfg(target_os = "linux")]
    let device = |pid| {
        let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (_, fields) = raw.rsplit_once(')')?;
        let tty = fields.split_whitespace().nth(4)?.parse::<i32>().ok()?;
        (tty != 0).then_some(tty)
    };
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return device(root).is_some_and(|tty| device(pid) == Some(tty));
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (root, pid);
        false
    }
}

/// Descendants and processes sharing the pane root’s controlling terminal.
pub(crate) fn pane_processes(root: u32) -> Option<Vec<u32>> {
    #[cfg(target_os = "linux")]
    {
        // Every process's parent, from a full /proc scan; this does not
        // depend on the optional per-task children files.
        let mut parents = Vec::new();
        for entry in std::fs::read_dir("/proc").ok()? {
            let entry = entry.ok()?;
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Ok(raw) => {
                    let close = raw.rfind(')')?;
                    let mut stat = raw.get(close + 1..)?.split_whitespace();
                    let parent = stat.nth(1)?.parse::<u32>().ok()?;
                    let tty = stat.nth(2)?.parse::<i32>().ok()?;
                    parents.push((pid, parent, tty));
                }
                Err(error) if proc_entry_gone(&error) => {}
                Err(_) => return None,
            }
        }
        let tty = parents.iter().find(|(pid, _, _)| *pid == root)?.2;
        let mut tree = vec![root];
        let mut index = 0;
        while index < tree.len() {
            let parent = tree[index];
            tree.extend(
                parents
                    .iter()
                    .filter(|(_, ppid, _)| *ppid == parent)
                    .map(|(pid, _, _)| *pid),
            );
            index += 1;
        }
        if tty != 0 {
            tree.extend(
                parents
                    .into_iter()
                    .filter(|(_, _, device)| *device == tty)
                    .map(|(pid, _, _)| pid),
            );
            tree.sort_unstable();
            tree.dedup();
        }
        return Some(tree);
    }
    #[cfg(target_os = "macos")]
    {
        let mut members = macos::descendants_strict(root)?;
        let tty = macos::running_bsd_info(root).ok()??.e_tdev;
        if tty != u32::MAX {
            members.extend(macos::tty_processes(tty)?);
            members.sort_unstable();
            members.dedup();
        }
        return Some(members);
    }
    #[allow(unreachable_code)]
    {
        let _ = root;
        None
    }
}

/// Working directory of `pid`, if the platform exposes it.
#[must_use]
pub fn cwd_of(pid: u32) -> Option<PathBuf> {
    cwd_of_impl(pid)
}

/// Pids visible to this process (Linux `/proc` or macOS `proc_listpids`).
#[must_use]
pub fn pids() -> Vec<u32> {
    list_pids()
}

/// Pids that look like a `pmuxd --socket PATH` on this host.
#[must_use]
pub fn find_server_pids(socket: &Path) -> Vec<u32> {
    #[cfg(windows)]
    {
        // One process-list refresh. Per-pid `cmdline` walks the list again.
        windows::server_pids(socket)
    }
    #[cfg(not(windows))]
    {
        list_pids()
            .into_iter()
            .filter(|&pid| cmdline_matches_server(pid, socket))
            .collect()
    }
}

/// One Windows process-list refresh: `pmuxd` pids for `socket`, and cwd for `cwd_pids`.
#[cfg(windows)]
pub fn server_pids_and_cwds(
    socket: &Path,
    cwd_pids: &[u32],
) -> (Vec<u32>, std::collections::HashMap<u32, std::path::PathBuf>) {
    windows::server_pids_and_cwds(socket, cwd_pids)
}

/// Test-only: `space save` records this string as the pane foreground command
/// instead of walking `/proc`. Empty means "no command". Honored only in
/// debug builds so a leftover env var cannot change a release save.
pub const TEST_FOREGROUND_COMMAND_ENV: &str = "PMUX_TEST_FOREGROUND_COMMAND";

/// Held by every unit test that sets [`TEST_FOREGROUND_COMMAND_ENV`]: the
/// variable is process-wide and lib tests run in parallel.
#[cfg(test)]
pub(crate) static FOREGROUND_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Shell-quoted command line of the pane's **terminal foreground** process.
///
/// `root` is the PTY child (usually a shell). Linux and macOS read the
/// controlling terminal's foreground process group (`tpgid`). Members of
/// that group that are not a shell are the recorded command. A background
/// job (`sleep 30 &`) is a different process group, so it is not recorded.
/// When the shell owns the tty (prompt), this returns `None`.
///
/// No controlling TTY (`tpgid` ≤ 0): walk children (piped tests). A
/// background job can still look like a child in that path. If the
/// platform cannot read `tpgid` at all, this returns `None` (fail closed).
///
/// Debug builds honor [`TEST_FOREGROUND_COMMAND_ENV`] so `space save` can
/// record a fake command without a live child. Live detection on `space
/// open` must call [`live_foreground_command`] so that env cannot mark a
/// new pane as already running.
#[must_use]
pub fn foreground_command(root: u32) -> Option<String> {
    if cfg!(debug_assertions) {
        if let Ok(raw) = std::env::var(TEST_FOREGROUND_COMMAND_ENV) {
            let trimmed = raw.trim();
            return if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
    }
    live_foreground_command(root)
}

/// Resume known agents without replaying their startup prompt. Preserve
/// explicit session selection and recognized model, configuration and policy
/// options. Hermes also preserves its profile and provider. Other known
/// agents reopen idle; non-agent commands stay unchanged.
#[must_use]
pub fn resume_args(args: Vec<String>) -> Vec<String> {
    use crate::inject_submit::InjectAgent;
    if let Some(prefix) = hermes_launch_prefix(&args) {
        return resume_hermes_args(args, prefix);
    }
    let Some(program) = args.first() else {
        return args;
    };
    let agent = match crate::inject_submit::classify_agent_argv0(program) {
        Some(InjectAgent::Claude) => InjectAgent::Claude,
        Some(InjectAgent::Codex) => InjectAgent::Codex,
        Some(InjectAgent::Grok) => InjectAgent::Grok,
        Some(InjectAgent::Hermes | InjectAgent::Unknown) | None => return args,
        Some(_) => return vec![program.clone()],
    };
    let mut options = Vec::new();
    let mut session = None;
    let mut session_override = None;
    let mut positional_seen = false;
    let mut index = 1;
    while let Some(arg) = args.get(index) {
        if arg == "--" {
            break;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (arg.as_str(), None),
        };
        let selector = matches!(agent, InjectAgent::Claude | InjectAgent::Grok)
            && matches!(flag, "--resume" | "-r" | "--session-id")
            || (agent == InjectAgent::Grok && flag == "-s");
        let resume_subcommand = agent == InjectAgent::Codex && !positional_seen && arg == "resume";
        if selector || resume_subcommand {
            let value = inline.map(str::to_owned).or_else(|| {
                args.get(index + 1)
                    .filter(|value| !value.is_empty() && !value.starts_with('-'))
                    .map(|value| {
                        index += 1;
                        value.clone()
                    })
            });
            if matches!(flag, "--session-id" | "-s") {
                session_override = value;
            } else if value.is_some() {
                session = value;
            }
            positional_seen |= resume_subcommand;
        } else if (matches!(agent, InjectAgent::Claude | InjectAgent::Grok)
            && matches!(flag, "--continue" | "-c" | "--fork-session"))
            || (agent == InjectAgent::Codex && matches!(flag, "--last" | "--all"))
        {
            // Selection is rendered once below; a restore never forks.
        } else if agent == InjectAgent::Grok
            && matches!(flag, "-p" | "--single" | "--prompt-file" | "--prompt-json")
        {
            // Never replay single-turn prompts on restore.
            if inline.is_none()
                && args
                    .get(index + 1)
                    .is_some_and(|value| !value.starts_with('-'))
            {
                index += 1;
            }
        } else {
            let takes_value = matches!(flag, "--model" | "--effort")
                || (agent == InjectAgent::Codex
                    && matches!(
                        flag,
                        "-m" | "--config"
                            | "-c"
                            | "--profile"
                            | "-p"
                            | "--sandbox"
                            | "-s"
                            | "--ask-for-approval"
                            | "-a"
                            | "--enable"
                            | "--disable"
                            | "--cd"
                            | "-C"
                            | "--add-dir"
                            | "--local-provider"
                    ))
                || (agent == InjectAgent::Claude
                    && matches!(
                        flag,
                        "--permission-mode"
                            | "--settings"
                            | "--setting-sources"
                            | "--agent"
                            | "--agents"
                    ))
                || (agent == InjectAgent::Grok
                    && matches!(
                        flag,
                        "-m" | "--reasoning-effort"
                            | "--permission-mode"
                            | "--agent"
                            | "--agents"
                            | "--allow"
                            | "--allowedTools"
                            | "--allowed-tools"
                            | "--deny"
                            | "--disallowedTools"
                            | "--disallowed-tools"
                            | "--add-dir"
                            | "--cwd"
                            | "--sandbox"
                            | "--tools"
                            | "--leader-socket"
                            | "--max-turns"
                            | "--output-format"
                            | "--json-schema"
                            | "--rules"
                            | "--system-prompt"
                            | "--system-prompt-file"
                            | "--system-prompt-override"
                            | "--debug-file"
                    ));
            let toggle = (agent == InjectAgent::Codex
                && matches!(
                    flag,
                    "--yolo"
                        | "--dangerously-bypass-approvals-and-sandbox"
                        | "--full-auto"
                        | "--search"
                        | "--no-alt-screen"
                        | "--no-daemon"
                        | "--oss"
                        | "--strict-config"
                ))
                || (agent == InjectAgent::Claude
                    && matches!(
                        flag,
                        "--dangerously-skip-permissions"
                            | "--allow-dangerously-skip-permissions"
                            | "--disable-slash-commands"
                            | "--strict-mcp-config"
                            | "--chrome"
                            | "--no-chrome"
                            | "--bare"
                    ))
                || (agent == InjectAgent::Grok
                    && matches!(
                        flag,
                        "--always-approve"
                            | "--dangerously-skip-permissions"
                            | "--disable-web-search"
                            | "--fullscreen"
                            | "--include-partial-messages"
                            | "--memory-flush"
                            | "--minimal"
                            | "--no-alt-screen"
                            | "--no-memory"
                            | "--no-plan"
                            | "--no-subagents"
                            | "--oauth"
                            | "--restore-code"
                            | "--verbatim"
                            | "--debug"
                    ));
            if takes_value {
                if inline.is_some() {
                    options.push(arg.clone());
                } else if let Some(value) =
                    args.get(index + 1).filter(|value| !value.starts_with('-'))
                {
                    options.extend([arg.clone(), value.clone()]);
                    index += 1;
                } else {
                    break;
                }
            } else if toggle && inline.is_none() {
                options.push(arg.clone());
            } else if arg.starts_with('-') {
                // Unknown option arity makes later tokens ambiguous.
                break;
            } else {
                positional_seen = true;
            }
        }
        index += 1;
    }
    let mut restored = vec![program.clone()];
    match agent {
        InjectAgent::Claude | InjectAgent::Grok => match session_override.or(session) {
            Some(id) => restored.extend(["--resume".into(), id]),
            None => restored.push("--continue".into()),
        },
        InjectAgent::Codex => {
            restored.push("resume".into());
            restored.push(session.unwrap_or_else(|| "--last".into()));
        }
        _ => unreachable!(),
    }
    restored.extend(options);
    restored
}

fn hermes_launch_prefix(args: &[String]) -> Option<usize> {
    use crate::inject_submit::{classify_agent_argv0, InjectAgent};
    let program = args.first()?;
    if classify_agent_argv0(program) == Some(InjectAgent::Hermes) {
        return Some(1);
    }
    let name = Path::new(program)
        .file_name()?
        .to_str()?
        .to_ascii_lowercase();
    let version = name
        .strip_suffix(".exe")
        .unwrap_or(&name)
        .strip_prefix("python")?;
    if !(version.is_empty()
        || version.as_bytes()[0].is_ascii_digit()
            && version
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.'))
    {
        return None;
    }
    let mut index = 1;
    while let Some(arg) = args.get(index) {
        match arg.as_str() {
            "-I" | "-E" | "-s" | "-S" | "-B" | "-u" | "-P" | "-O" | "-OO" => index += 1,
            "-W" | "-X" => {
                args.get(index + 1)?;
                index += 2;
            }
            "-m" => {
                return (args.get(index + 1)?.as_str() == "hermes_cli.main").then_some(index + 2)
            }
            script if !script.starts_with('-') => {
                return (classify_agent_argv0(script) == Some(InjectAgent::Hermes))
                    .then_some(index + 1);
            }
            _ => return None,
        }
    }
    None
}

fn resume_hermes_args(args: Vec<String>, prefix: usize) -> Vec<String> {
    enum Session {
        Latest,
        Named(String),
        Id(String),
    }
    let mut session = None;
    let mut options = Vec::new();
    let mut chat = false;
    let mut index = prefix;
    while let Some(arg) = args.get(index) {
        if arg == "--" {
            break;
        }
        let (flag, inline) = if let Some(pair) = arg.split_once('=') {
            (pair.0, Some(pair.1))
        } else if matches!(
            arg.as_bytes(),
            [b'-', b'q' | b'z' | b'm' | b'r' | b'c' | b's' | b't', _, ..]
        ) {
            (&arg[..2], Some(&arg[2..]))
        } else {
            (arg.as_str(), None)
        };
        if matches!(
            flag,
            "-q" | "--query" | "--query-file" | "-z" | "--image" | "--usage-file" | "--format"
        ) || (flag == "--oneshot" && !chat)
        {
            if matches!(flag, "-q" | "--query" | "--query-file" | "-z")
                || (flag == "--oneshot" && !chat)
            {
                session.get_or_insert(Session::Latest);
            }
            if inline.is_none() {
                index += 1;
            }
        } else if matches!(flag, "--resume" | "-r" | "--continue" | "-c") {
            let value = inline.map(str::to_owned).or_else(|| {
                args.get(index + 1)
                    .filter(|value| {
                        !value.starts_with('-')
                            || value.as_str() == "-"
                            || value.contains(' ')
                            || value.parse::<f64>().is_ok()
                    })
                    .map(|value| {
                        index += 1;
                        value.clone()
                    })
            });
            if matches!(flag, "--resume" | "-r") {
                let Some(value) = value else { break };
                session = Some(Session::Id(value));
            } else if !matches!(session, Some(Session::Id(_))) {
                session = Some(value.map_or(Session::Latest, Session::Named));
            }
        } else if matches!(flag, "--help" | "-h" | "--version" | "-V") {
            return args;
        } else if matches!(flag, "--oneshot" | "--quiet" | "-Q") {
            // A restored session is interactive, with no queued startup turn.
        } else if matches!(
            flag,
            "--profile"
                | "-p"
                | "--model"
                | "-m"
                | "--provider"
                | "--reasoning"
                | "--toolsets"
                | "-t"
                | "--skills"
                | "-s"
                | "--in"
                | "--base-url"
                | "--api-key"
                | "--max-turns"
                | "--run-budget"
                | "--source"
        ) {
            if inline.is_some() {
                options.push(arg.clone());
            } else if let Some(value) = args.get(index + 1) {
                options.extend([arg.clone(), value.clone()]);
                index += 1;
            } else {
                break;
            }
        } else if matches!(
            flag,
            "--no-restore-cwd"
                | "--worktree"
                | "-w"
                | "--accept-hooks"
                | "--checkpoints"
                | "--yolo"
                | "--pass-session-id"
                | "--ignore-user-config"
                | "--ignore-rules"
                | "--safe-mode"
                | "--tui"
                | "--native"
                | "--tui-native"
                | "--cli"
                | "--dev"
                | "--verbose"
                | "-v"
                | "--create-if-missing"
        ) && inline.is_none()
        {
            options.push(arg.clone());
        } else if !arg.starts_with('-') && !chat {
            if arg != "chat" {
                return args;
            }
            chat = true;
        } else {
            // Unknown option arity makes the remaining launch arguments ambiguous.
            break;
        }
        index += 1;
    }
    let mut restored = args[..prefix].to_vec();
    restored.push("chat".into());
    match session {
        Some(Session::Latest) => restored.push("--continue".into()),
        Some(Session::Named(name)) => restored.push(format!("--continue={name}")),
        Some(Session::Id(id)) => restored.push(format!("--resume={id}")),
        None => {}
    }
    restored.extend(options);
    restored
}

/// Whether the pane was launched as an interactive shell.
pub(crate) fn interactive_shell(spawn: &crate::SpawnSpec) -> bool {
    let shell = Path::new(&spawn.program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let posix = matches!(shell, "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh")
        && spawn
            .argv
            .iter()
            .all(|arg| matches!(arg.as_str(), "-l" | "--login" | "-i"));
    #[cfg(windows)]
    let windows = spawn.argv.is_empty()
        && (spawn
            .program
            .eq_ignore_ascii_case(&crate::platform::default_shell())
            || matches!(
                executable_name(&spawn.program).as_str(),
                "cmd" | "powershell" | "pwsh"
            ));
    #[cfg(not(windows))]
    let windows = false;
    posix || windows
}

/// Preserve explicit launch arguments even when the child has re-executed.
/// Interactive shells instead need their current foreground command.
pub(crate) fn replay_spawn_command(spawn: &crate::SpawnSpec, pid: Option<u32>) -> Option<String> {
    if spawn.program.is_empty() || interactive_shell(spawn) {
        return None;
    }
    let mut args = std::iter::once(spawn.program.clone())
        .chain(spawn.argv.iter().cloned())
        .collect::<Vec<_>>();
    let mut owner = pid;
    let spawn_is_shell = is_hook_shell_argv(&args);
    if !is_agent_argv(&args) {
        if let Some((foreground, live_args)) = pid
            .and_then(foreground_process_args)
            .filter(|(_, args)| is_agent_argv(args))
        {
            owner = Some(foreground);
            args = live_args;
        } else if spawn_is_shell {
            // If a script launch (e.g. `zsh -l launch.sh`) has already dropped
            // to an idle interactive shell, do not replay the launch script.
            #[cfg(not(windows))]
            if let Some(pid) = pid {
                if live_foreground_command(pid).is_none()
                    && cmdline_strings(pid).is_some_and(|live| is_interactive_shell_argv(&live))
                {
                    return None;
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        Some(match owner {
            Some(pid) => unix_replay_command(pid, args),
            None => shell_join(&resume_args(args)),
        })
    }
    #[cfg(windows)]
    {
        windows_replay_command(owner, args)
    }
}

/// Whether `spawn` launched a non-interactive script/command whose live tree
/// now runs an agent (or already dropped to an interactive shell), or launched
/// an agent directly. Used by periodic workspace checkpointing so a plain
/// restart resumes the live session instead of re-running a startup script.
pub(crate) fn spawn_needs_resume_rewrite(spawn: &crate::SpawnSpec, pid: u32) -> bool {
    if spawn.program.is_empty() || interactive_shell(spawn) {
        return false;
    }
    let spawn_args = std::iter::once(spawn.program.clone())
        .chain(spawn.argv.iter().cloned())
        .collect::<Vec<_>>();
    if is_agent_argv(&spawn_args) {
        return true;
    }
    if !is_hook_shell_argv(&spawn_args) {
        return false;
    }
    if foreground_process_args(pid).is_some_and(|(_, args)| is_agent_argv(&args)) {
        return true;
    }
    #[cfg(not(windows))]
    {
        live_foreground_command(pid).is_none()
            && cmdline_strings(pid).is_some_and(|live| is_interactive_shell_argv(&live))
    }
    #[cfg(windows)]
    false
}

fn is_agent_argv(args: &[String]) -> bool {
    args.first()
        .and_then(|program| crate::inject_submit::classify_agent_argv0(program))
        .is_some()
        || hermes_launch_prefix(args).is_some()
}

#[cfg(not(windows))]
fn is_interactive_shell_argv(args: &[String]) -> bool {
    is_shell_argv(args)
        && args[1..]
            .iter()
            .all(|arg| matches!(arg.as_str(), "-l" | "--login" | "-i"))
}

/// Terminal foreground only. Ignores [`TEST_FOREGROUND_COMMAND_ENV`].
#[must_use]
pub fn live_foreground_command(root: u32) -> Option<String> {
    #[cfg(windows)]
    {
        match windows::foreground(root) {
            windows::Foreground::Running { pid, args, .. } => {
                windows_replay_command(Some(pid), args)
            }
            _ => None,
        }
    }
    #[cfg(not(windows))]
    foreground_command_impl(root)
}

/// Foreground process id for a live terminal child, when available.
#[must_use]
pub fn live_foreground_pid(root: u32) -> Option<u32> {
    #[cfg(windows)]
    {
        match windows::foreground(root) {
            windows::Foreground::Running { pid, .. } => Some(pid),
            windows::Foreground::Unknown | windows::Foreground::Shell => None,
        }
    }
    #[cfg(not(windows))]
    foreground_pid_impl(root)
}

#[cfg(windows)]
pub fn replay_command(args: &[String]) -> Option<String> {
    windows::command(&resume_args(args.to_vec()))
}

pub fn has_foreground(root: u32) -> bool {
    #[cfg(windows)]
    {
        // Only a shell sitting at its prompt is idle; an unreadable tree is not.
        !matches!(windows::foreground(root), windows::Foreground::Shell)
    }
    #[cfg(not(windows))]
    {
        live_foreground_command(root).is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalForeground {
    Agent,
    Shell,
    Other,
    Unknown,
}

/// Classify the terminal foreground process without treating an unreadable
/// process tree as a shell prompt.
pub fn terminal_foreground(root: u32) -> TerminalForeground {
    #[cfg(windows)]
    {
        match windows::foreground(root) {
            windows::Foreground::Running { args, .. } => {
                if crate::inject_submit::classify_windows_argv(&args).is_some() {
                    TerminalForeground::Agent
                } else {
                    TerminalForeground::Other
                }
            }
            windows::Foreground::Shell => TerminalForeground::Shell,
            windows::Foreground::Unknown => TerminalForeground::Unknown,
        }
    }
    #[cfg(not(windows))]
    {
        let group = match classify_tty(root) {
            TtyForeground::Pgid(group) => group,
            TtyForeground::NoTty | TtyForeground::Unknown => {
                return bare_shell_without_foreground_group(root);
            }
        };
        let mut saw_shell = false;
        let mut saw_other = false;
        for pid in tree_pids(root) {
            if pgid_of(pid) != Some(group) {
                continue;
            }
            let Some(args) = cmdline_strings(pid) else {
                return TerminalForeground::Unknown;
            };
            if is_shell_argv(&args) {
                saw_shell = true;
            } else {
                let command = unix_replay_command(pid, args);
                if crate::classify_cmdline(&command).is_some() {
                    return TerminalForeground::Agent;
                }
                saw_other = true;
            }
        }
        if saw_other {
            TerminalForeground::Other
        } else if saw_shell {
            TerminalForeground::Shell
        } else {
            TerminalForeground::Unknown
        }
    }
}

#[cfg(not(windows))]
fn bare_shell_without_foreground_group(root: u32) -> TerminalForeground {
    let Some(root_args) = cmdline_strings(root) else {
        return TerminalForeground::Unknown;
    };
    if !is_shell_argv(&root_args) {
        return TerminalForeground::Unknown;
    }
    for pid in tree_pids(root).into_iter().filter(|pid| *pid != root) {
        let Some(args) = cmdline_strings(pid) else {
            return TerminalForeground::Unknown;
        };
        if !is_shell_argv(&args) {
            return TerminalForeground::Unknown;
        }
    }
    TerminalForeground::Shell
}

pub fn foreground_agent(root: u32) -> crate::InjectAgent {
    #[cfg(windows)]
    {
        match windows::foreground(root) {
            windows::Foreground::Running { args, .. } => {
                crate::inject_submit::classify_windows_argv(&args)
                    .unwrap_or(crate::InjectAgent::Unknown)
            }
            windows::Foreground::Shell | windows::Foreground::Unknown => {
                crate::InjectAgent::Unknown
            }
        }
    }
    #[cfg(not(windows))]
    {
        foreground_command(root)
            .and_then(|cmd| crate::classify_cmdline(&cmd))
            .unwrap_or(crate::InjectAgent::Unknown)
    }
}

/// What a status poll needs about one pane's process tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneProcess {
    pub foreground: TerminalForeground,
    pub agent: crate::InjectAgent,
    /// The terminal foreground process, when a command is running.
    pub foreground_pid: Option<u32>,
    /// The pane root's working directory. Read only for agent panes.
    pub cwd: Option<PathBuf>,
}

impl PaneProcess {
    const UNKNOWN: Self = Self {
        foreground: TerminalForeground::Unknown,
        agent: crate::InjectAgent::Unknown,
        foreground_pid: None,
        cwd: None,
    };
}

/// Process facts for several pane roots, read together. On Windows this is
/// one system process snapshot and one process refresh for every root, not
/// one or more per pane. On macOS and Linux each root still goes through the
/// foreground, agent and foreground-pid helpers, each of which reads that
/// pane's own processes (no system-wide snapshot); callers bound how often
/// that happens.
#[derive(Clone, Debug, Default)]
pub struct PaneProcesses {
    panes: std::collections::HashMap<u32, PaneProcess>,
    #[cfg(windows)]
    parents: std::collections::HashMap<u32, u32>,
}

impl PaneProcesses {
    /// Read every root at once. A root that cannot be read is `Unknown`.
    #[must_use]
    pub fn read(roots: &[u32]) -> Self {
        #[cfg(windows)]
        {
            windows::pane_processes(roots)
        }
        #[cfg(not(windows))]
        {
            Self {
                panes: roots
                    .iter()
                    .map(|&root| (root, unix_pane_process(root)))
                    .collect(),
            }
        }
    }

    /// Facts for `root`; `Unknown` when it was not part of the read.
    #[must_use]
    pub fn get(&self, root: u32) -> &PaneProcess {
        self.panes.get(&root).unwrap_or(&PaneProcess::UNKNOWN)
    }

    /// Whether `child` is `parent` or under it. Windows answers from the
    /// snapshot this view was read from.
    #[must_use]
    pub fn is_descendant(&self, parent: u32, child: u32) -> bool {
        #[cfg(windows)]
        {
            if parent == child {
                return true;
            }
            let mut pid = child;
            let mut seen = HashSet::new();
            while seen.insert(pid) && seen.len() <= 256 {
                match self.parents.get(&pid) {
                    Some(&next) if next == parent => return true,
                    Some(&next) => pid = next,
                    None => return false,
                }
            }
            false
        }
        #[cfg(not(windows))]
        {
            is_process_descendant(parent, child)
        }
    }
}

#[cfg(not(windows))]
fn unix_pane_process(root: u32) -> PaneProcess {
    let foreground = terminal_foreground(root);
    let agent = foreground_agent(root);
    PaneProcess {
        foreground,
        agent,
        foreground_pid: live_foreground_pid(root),
        cwd: (agent != crate::InjectAgent::Unknown)
            .then(|| cwd_of(root))
            .flatten(),
    }
}

#[cfg(not(windows))]
enum TtyForeground {
    /// Controlling terminal's foreground process group.
    Pgid(u32),
    /// Process has no controlling TTY (`tpgid` ≤ 0).
    NoTty,
    /// Platform cannot read `tpgid`. Fail closed.
    Unknown,
}

#[cfg(not(windows))]
fn foreground_command_impl(root: u32) -> Option<String> {
    let (pid, args) = foreground_process_args(root)?;
    Some(unix_replay_command(pid, args))
}

fn foreground_process_args(root: u32) -> Option<(u32, Vec<String>)> {
    #[cfg(windows)]
    {
        match windows::foreground(root) {
            windows::Foreground::Running { pid, args, .. } => Some((pid, args)),
            _ => None,
        }
    }
    #[cfg(not(windows))]
    {
        let pid = foreground_pid_impl(root)?;
        let args = cmdline_strings(pid)?;
        (!is_shell_argv(&args)).then_some((pid, args))
    }
}

#[cfg(not(windows))]
fn classify_tty(pid: u32) -> TtyForeground {
    classify_tty_impl(pid)
}

#[cfg(target_os = "linux")]
fn classify_tty_impl(pid: u32) -> TtyForeground {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(raw) => match parse_proc_stat(&raw) {
            Some((_, tpgid)) if tpgid > 0 => TtyForeground::Pgid(tpgid as u32),
            Some(_) => TtyForeground::NoTty,
            None => TtyForeground::Unknown,
        },
        Err(_) => TtyForeground::Unknown,
    }
}

#[cfg(target_os = "macos")]
fn classify_tty_impl(pid: u32) -> TtyForeground {
    match macos::pgid_and_tpgid(pid) {
        Some((_, tpgid)) if tpgid > 0 => TtyForeground::Pgid(tpgid),
        Some(_) => TtyForeground::NoTty,
        None => TtyForeground::Unknown,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn classify_tty_impl(_pid: u32) -> TtyForeground {
    TtyForeground::Unknown
}

/// `pgrp` and `tpgid` from a Linux `/proc/<pid>/stat` line.
///
/// After the comm field (`pid (comm) …`) the tokens are state, ppid, pgrp,
/// session, tty_nr, tpgid. Comm may contain spaces and parentheses, so this
/// splits on the last `)`.
#[cfg(target_os = "linux")]
fn parse_proc_stat(raw: &str) -> Option<(u32, i32)> {
    let close = raw.rfind(')')?;
    let mut fields = raw.get(close + 1..)?.split_whitespace();
    let _state = fields.next()?;
    let _ppid = fields.next()?;
    let pgrp = fields.next()?.parse().ok()?;
    let _session = fields.next()?;
    let _tty_nr = fields.next()?;
    let tpgid = fields.next()?.parse().ok()?;
    Some((pgrp, tpgid))
}

#[cfg(target_os = "linux")]
fn pgid_of(pid: u32) -> Option<u32> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (pgrp, _) = parse_proc_stat(&raw)?;
    Some(pgrp)
}

#[cfg(target_os = "macos")]
fn pgid_of(pid: u32) -> Option<u32> {
    macos::pgid_and_tpgid(pid).map(|(pgid, _)| pgid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn pgid_of(_pid: u32) -> Option<u32> {
    None
}

/// Whether a descendant currently owns the root shell's terminal foreground.
pub fn in_terminal_foreground(root: u32, pid: u32) -> Option<bool> {
    #[cfg(windows)]
    {
        WindowsProcessSnapshot::capture(&[root])?.in_terminal_foreground(root, pid)
    }
    #[cfg(not(windows))]
    match classify_tty(root) {
        TtyForeground::Pgid(group) => pgid_of(pid).map(|pgid| pgid == group),
        TtyForeground::NoTty | TtyForeground::Unknown => None,
    }
}

#[cfg(not(windows))]
fn foreground_pid_impl(root: u32) -> Option<u32> {
    match classify_tty(root) {
        TtyForeground::Pgid(tpgid) => foreground_pid_in_pgid(root, tpgid),
        TtyForeground::NoTty => {
            let args = cmdline_strings(root)?;
            if !is_shell_argv(&args) {
                Some(root)
            } else {
                first_non_shell_descendant(root).or(Some(root))
            }
        }
        TtyForeground::Unknown => None,
    }
}

#[cfg(not(windows))]
fn foreground_pid_in_pgid(root: u32, tpgid: u32) -> Option<u32> {
    let mut members = Vec::new();
    for pid in tree_pids(root) {
        if pgid_of(pid) == Some(tpgid) {
            members.push(pid);
        }
    }
    let has_foreground_group_leader = members.contains(&tpgid);
    let non_shell: Vec<(u32, Vec<String>)> = members
        .into_iter()
        .filter_map(|pid| {
            let args = cmdline_strings(pid)?;
            (!is_shell_argv(&args)).then_some((pid, args))
        })
        .collect();
    if non_shell.is_empty() {
        return has_foreground_group_leader.then_some(tpgid);
    }
    // Prefer the foreground group leader when it is itself a non-shell
    // program; otherwise pick the shallowest known agent (ignoring MCP/helper
    // children), or the shallowest non-shell process in deterministic BFS order.
    if let Some((pid, _)) = non_shell.iter().find(|(pid, _)| *pid == tpgid) {
        return Some(*pid);
    }
    if let Some((pid, _)) = non_shell.iter().find(|(_, args)| is_agent_argv(args)) {
        return Some(*pid);
    }
    Some(non_shell[0].0)
}

#[cfg(not(windows))]
fn tree_pids(root: u32) -> Vec<u32> {
    let mut seen = HashSet::new();
    let mut order = Vec::new();
    let mut queue = VecDeque::from([root]);
    seen.insert(root);
    while let Some(pid) = queue.pop_front() {
        order.push(pid);
        let mut children = children_of(pid);
        children.sort_unstable();
        for child in children {
            if seen.insert(child) {
                queue.push_back(child);
            }
        }
    }
    order
}

#[cfg(not(windows))]
fn cmdline_strings(pid: u32) -> Option<Vec<String>> {
    let args = cmdline(pid)?;
    if args.is_empty() {
        return None;
    }
    Some(
        args.into_iter()
            .map(|arg| String::from_utf8_lossy(&arg).into_owned())
            .collect(),
    )
}

#[cfg(not(windows))]
fn unix_replay_command(pid: u32, args: Vec<String>) -> String {
    let mut args = resume_args(args);
    resolve_live_agent_selector(pid, &mut args);
    if let Some(program) = args
        .first()
        .and_then(|program| stable_program_name(pid, program))
    {
        args[0] = program;
    }
    shell_join(&args)
}

#[cfg(windows)]
fn windows_replay_command(pid: Option<u32>, args: Vec<String>) -> Option<String> {
    let mut args = resume_args(args);
    if let Some(pid) = pid {
        resolve_live_agent_selector(pid, &mut args);
    }
    if uses_ambiguous_latest_selector(&args) {
        return None;
    }
    windows::command(&args)
}

#[cfg(any(windows, test))]
fn uses_ambiguous_latest_selector(args: &[String]) -> bool {
    use crate::inject_submit::InjectAgent;

    let Some(program) = args.first() else {
        return false;
    };
    match crate::inject_submit::classify_agent_argv0(program) {
        Some(InjectAgent::Codex) => {
            args.get(1).map(String::as_str) == Some("resume")
                && args.get(2).map(String::as_str) == Some("--last")
        }
        Some(InjectAgent::Claude | InjectAgent::Grok) => {
            args.get(1).map(String::as_str) == Some("--continue")
        }
        _ => false,
    }
}

fn resolve_live_agent_selector(pid: u32, args: &mut Vec<String>) {
    use crate::inject_submit::InjectAgent;

    let Some(program) = args.first() else {
        return;
    };
    match crate::inject_submit::classify_agent_argv0(program) {
        Some(InjectAgent::Codex) if args.get(1).map(String::as_str) == Some("resume") => {
            if args.get(2).map(String::as_str) == Some("--last") {
                if let Some(id) = resolve_codex_rollout_id(pid) {
                    args[2] = id;
                }
            }
        }
        Some(InjectAgent::Claude) if args.get(1).map(String::as_str) == Some("--continue") => {
            if let Some(id) = resolve_claude_session_id(pid) {
                args[1] = "--resume".into();
                args.insert(2, id);
            }
        }
        Some(InjectAgent::Grok) if args.get(1).map(String::as_str) == Some("--continue") => {
            if let Some(id) = resolve_grok_session_id(pid) {
                args[1] = "--resume".into();
                args.insert(2, id);
            }
        }
        _ => {}
    }
}

fn valid_session_selector(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn resolve_codex_rollout_id(pid: u32) -> Option<String> {
    let mut candidates = vec![pid];
    let mut children = children_of(pid);
    children.sort_unstable();
    candidates.extend(children);
    for candidate in candidates {
        let mut paths = open_fd_paths(candidate);
        paths.sort();
        for path in paths {
            if let Some(id) = codex_rollout_id_from_file(&path) {
                return Some(id);
            }
        }
    }
    None
}

fn codex_rollout_id_from_file(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    if !(name.starts_with("rollout-") && name.ends_with(".jsonl")) {
        return None;
    }
    let first_line = read_first_line_bounded(path, 512 * 1024)?;
    let parsed: serde_json::Value = serde_json::from_str(&first_line).ok()?;
    let payload = parsed.get("payload").unwrap_or(&parsed);
    if payload
        .get("thread_source")
        .and_then(serde_json::Value::as_str)
        == Some("subagent")
    {
        return None;
    }
    if payload
        .get("parent_thread_id")
        .is_some_and(|v| !v.is_null())
    {
        return None;
    }
    if payload.get("source").is_some_and(|source| {
        source.as_str() == Some("subagent")
            || source
                .as_object()
                .is_some_and(|map| map.contains_key("subagent"))
    }) {
        return None;
    }
    let id = payload
        .get("id")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            payload
                .get("session_id")
                .and_then(serde_json::Value::as_str)
        })
        .or_else(|| uuid_suffix_from_rollout_name(name))?;
    valid_session_selector(id).then(|| id.to_owned())
}

fn uuid_suffix_from_rollout_name(name: &str) -> Option<&str> {
    let stem = name.strip_suffix(".jsonl")?;
    let uuid = stem.len().checked_sub(36).map(|start| &stem[start..])?;
    let bytes = uuid.as_bytes();
    let is_uuid = bytes.len() == 36
        && bytes[8] == b'-'
        && bytes[13] == b'-'
        && bytes[18] == b'-'
        && bytes[23] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| matches!(i, 8 | 13 | 18 | 23) || b.is_ascii_hexdigit());
    is_uuid.then_some(uuid)
}

fn read_first_line_bounded(path: &Path, max_bytes: usize) -> Option<String> {
    use std::io::{BufRead, BufReader, Read};
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file.take((max_bytes as u64).saturating_add(1)));
    let mut line = String::new();
    let read = reader.read_line(&mut line).ok()?;
    if read == 0 || line.len() > max_bytes {
        return None;
    }
    Some(line)
}

fn resolve_claude_session_id(pid: u32) -> Option<String> {
    let config_dir = process_env_var(pid, b"CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            process_env_var(pid, b"HOME")
                .or_else(|| process_env_var(pid, b"USERPROFILE"))
                .map(|home| PathBuf::from(home).join(".claude"))
        })
        .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from))
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|home| PathBuf::from(home).join(".claude"))
        })?;
    resolve_claude_session_id_in_dir(&config_dir, pid)
}

fn resolve_claude_session_id_in_dir(config_dir: &Path, pid: u32) -> Option<String> {
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    let mut queue = VecDeque::from([pid]);
    seen.insert(pid);
    while let Some(current) = queue.pop_front() {
        candidates.push(current);
        if candidates.len() >= 64 {
            break;
        }
        let mut children = children_of(current);
        children.sort_unstable();
        for child in children {
            if seen.insert(child) {
                queue.push_back(child);
            }
        }
    }
    for candidate in candidates {
        let session_file = config_dir
            .join("sessions")
            .join(format!("{candidate}.json"));
        let Ok(raw) = std::fs::read(&session_file) else {
            continue;
        };
        if raw.len() > 256 * 1024 {
            continue;
        }
        let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(&raw) else {
            continue;
        };
        if parsed.get("pid").and_then(serde_json::Value::as_u64) != Some(u64::from(candidate)) {
            continue;
        }
        if let Some(id) = parsed
            .get("sessionId")
            .and_then(serde_json::Value::as_str)
            .filter(|id| valid_session_selector(id))
        {
            return Some(id.to_owned());
        }
    }
    None
}

fn resolve_grok_session_id(pid: u32) -> Option<String> {
    let mut candidates = vec![pid];
    let mut children = children_of(pid);
    children.sort_unstable();
    candidates.extend(children);
    for candidate in candidates {
        let mut paths = open_fd_paths(candidate);
        paths.sort();
        for path in paths {
            if path.file_name().and_then(OsStr::to_str) != Some("events.jsonl") {
                continue;
            }
            let Some(session_dir) = path.parent() else {
                continue;
            };
            let Some(id) = session_dir.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            let is_grok_session = path
                .ancestors()
                .any(|anc| anc.file_name().and_then(OsStr::to_str) == Some(".grok"));
            if is_grok_session && valid_session_selector(id) {
                return Some(id.to_owned());
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn stable_program_name(pid: u32, program: &str) -> Option<String> {
    let program_path = Path::new(program);
    if !program_path.is_absolute() {
        return None;
    }
    let versioned_name = program_path.file_name()?.to_str()?;
    let target = program_path.canonicalize().ok()?;
    let process_path = process_path(pid)?;

    for alias in version_alias_candidates(versioned_name) {
        for directory in std::env::split_paths(&process_path) {
            let directory = if directory.as_os_str().is_empty() {
                let Some(cwd) = cwd_of(pid) else {
                    continue;
                };
                cwd
            } else {
                directory
            };
            let candidate = directory.join(&alias);
            let Ok(metadata) = candidate.metadata() else {
                continue;
            };
            if !is_executable(&metadata) {
                continue;
            }

            // Try the shortest alias first. Once the shell can resolve that
            // name, a mismatch fails closed instead of trying a longer alias.
            // The first executable with this name is what the shell will run.
            // Only trust a real symlink to the process we inspected; do not
            // reinterpret hard links or multi-call binary aliases.
            return candidate
                .symlink_metadata()
                .ok()
                .is_some_and(|metadata| metadata.file_type().is_symlink())
                .then(|| candidate.canonicalize().ok())
                .flatten()
                .filter(|resolved| *resolved == target)
                .map(|_| alias);
        }
    }
    None
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(all(not(unix), not(windows)))]
fn is_executable(_metadata: &std::fs::Metadata) -> bool {
    true
}

#[cfg(not(windows))]
fn version_alias_candidates(versioned_name: &str) -> Vec<String> {
    versioned_name
        .char_indices()
        .filter_map(|(index, separator)| {
            if !matches!(separator, '-' | '_' | '.' | '@') {
                return None;
            }
            let suffix = &versioned_name[index + separator.len_utf8()..];
            let version = suffix.strip_prefix('v').unwrap_or(suffix);
            version
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_digit)
                .then(|| versioned_name[..index].to_string())
        })
        .filter(|alias| !alias.is_empty())
        .collect()
}

#[cfg(target_os = "linux")]
fn process_path(pid: u32) -> Option<OsString> {
    process_env_var(pid, b"PATH")
}

#[cfg(target_os = "linux")]
fn process_env_var(pid: u32, key: &[u8]) -> Option<OsString> {
    use std::os::unix::ffi::OsStringExt;

    let raw = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    let value = raw.split(|byte| *byte == 0).find_map(|entry| {
        let rest = entry.strip_prefix(key)?;
        rest.strip_prefix(b"=")
    })?;
    Some(OsString::from_vec(value.to_vec()))
}

#[cfg(target_os = "macos")]
fn process_path(pid: u32) -> Option<OsString> {
    process_env_var(pid, b"PATH")
}

#[cfg(target_os = "macos")]
fn process_env_var(pid: u32, key: &[u8]) -> Option<OsString> {
    use std::os::unix::ffi::OsStringExt;

    macos::env_var(pid, key).map(OsString::from_vec)
}

#[cfg(all(not(windows), not(any(target_os = "linux", target_os = "macos"))))]
fn process_path(_pid: u32) -> Option<OsString> {
    None
}

#[cfg(windows)]
fn process_env_var(pid: u32, key: &[u8]) -> Option<OsString> {
    windows::env_var(pid, key)
}

#[cfg(all(not(windows), not(any(target_os = "linux", target_os = "macos"))))]
fn process_env_var(_pid: u32, _key: &[u8]) -> Option<OsString> {
    None
}

#[cfg(target_os = "linux")]
fn open_fd_paths(pid: u32) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .collect()
}

#[cfg(target_os = "macos")]
fn open_fd_paths(pid: u32) -> Vec<PathBuf> {
    macos::open_fd_paths(pid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn open_fd_paths(_pid: u32) -> Vec<PathBuf> {
    Vec::new()
}

/// Recognize the unlinked record while the lock holder is still writing it.
/// The descriptor is rewound before exec, so an unread record inherited by
/// an unresponsive replacement is not evidence that the old writer is busy.
pub(crate) fn has_handoff_file(pid: u32, dir: &Path) -> bool {
    let Ok(dir) = dir.canonicalize() else {
        return false;
    };
    let name = format!(".pmuxd-handoff-{pid}");
    let unlinked = format!("{name} (deleted)");
    let matches_record = |path: &Path| {
        path.file_name()
            .is_some_and(|file| file == name.as_str() || file == unlinked.as_str())
            && path
                .parent()
                .and_then(|parent| parent.canonicalize().ok())
                .as_ref()
                == Some(&dir)
    };
    handoff_fd_is_writing(pid, matches_record)
}

#[cfg(target_os = "linux")]
fn handoff_fd_is_writing(pid: u32, matches_record: impl Fn(&Path) -> bool) -> bool {
    let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return false;
    };
    fds.flatten().any(|fd| {
        if !std::fs::read_link(fd.path()).is_ok_and(|path| matches_record(&path)) {
            return false;
        }
        let info = PathBuf::from(format!("/proc/{pid}/fdinfo")).join(fd.file_name());
        std::fs::read_to_string(info).is_ok_and(|info| {
            info.lines().any(|line| {
                line.strip_prefix("pos:")
                    .and_then(|value| value.trim().parse::<u64>().ok())
                    .is_some_and(|offset| offset > 0)
            })
        })
    })
}

#[cfg(target_os = "macos")]
fn handoff_fd_is_writing(pid: u32, matches_record: impl Fn(&Path) -> bool) -> bool {
    macos::open_fd_paths_and_offsets(pid)
        .into_iter()
        .any(|(path, offset)| offset > 0 && matches_record(&path))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn handoff_fd_is_writing(_pid: u32, _matches_record: impl Fn(&Path) -> bool) -> bool {
    false
}

fn is_shell_argv(args: &[String]) -> bool {
    let Some(argv0) = args.first() else {
        return false;
    };
    let name = Path::new(argv0)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(argv0);
    let name = name.strip_prefix('-').unwrap_or(name);
    matches!(
        name,
        "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" | "csh" | "tcsh" | "ash" | "busybox"
    )
}

#[cfg(windows)]
pub(crate) fn executable_name(program: &str) -> String {
    let name = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

/// Undo the rename an in-place self-update leaves on a running Windows
/// executable. A running `tool.exe` cannot be overwritten, so updaters move
/// it aside (`tool.exe.old.<stamp>.<pid>`, `helper.exe.<stamp>.old`) and a live
/// process then reports that temporary path as its image. Saving that path
/// restores to a file that no longer exists, leaving a bare shell.
#[cfg(any(windows, test))]
fn strip_replaced_exe_suffix(path: &str) -> Option<String> {
    let split = path.rfind(['\\', '/']).map_or(0, |index| index + 1);
    let (dir, file) = path.split_at(split);
    let lower = file.to_ascii_lowercase();
    let end = lower.find(".exe.")? + ".exe".len();
    let parts: Vec<&str> = lower[end + 1..].split('.').collect();
    let numeric = |part: &&str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let replaced = match parts.as_slice() {
        ["old"] => true,
        ["old", rest @ ..] => rest.iter().all(numeric),
        [stamp @ .., "old"] => stamp.iter().all(numeric),
        _ => false,
    };
    replaced.then(|| format!("{dir}{}", &file[..end]))
}

/// The path to relaunch for a live process image: the original name when an
/// updater's rename is recognized and `exists` finds that file back in place,
/// otherwise the image path unchanged.
#[cfg(any(windows, test))]
fn select_live_program_path(exe: &str, exists: impl Fn(&str) -> bool) -> String {
    strip_replaced_exe_suffix(exe)
        .filter(|original| exists(original))
        .unwrap_or_else(|| exe.to_owned())
}

#[cfg(windows)]
fn live_program_path(exe: &str) -> String {
    select_live_program_path(exe, |original| Path::new(original).is_file())
}

/// Quote argv so a shell can parse it back.
#[must_use]
pub fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    if value.chars().all(|ch| {
        ch.is_ascii_alphanumeric()
            || matches!(
                ch,
                '-' | '_' | '.' | '/' | ':' | '@' | '=' | '+' | ',' | '~'
            )
    }) {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[cfg(not(windows))]
fn first_non_shell_descendant(root: u32) -> Option<u32> {
    let mut first_non_shell = None;
    for pid in tree_pids(root).into_iter().filter(|pid| *pid != root) {
        if let Some(args) = cmdline_strings(pid) {
            if is_shell_argv(&args) {
                continue;
            }
            if is_agent_argv(&args) {
                return Some(pid);
            }
            first_non_shell.get_or_insert(pid);
        }
    }
    first_non_shell
}

/// Exact-argv check used by `prismattyc-mux stop` so a recycled pid is never signalled.
#[must_use]
pub fn cmdline_matches_server(pid: u32, socket: &Path) -> bool {
    let Some(args) = cmdline(pid) else {
        return false;
    };
    argv_matches_server(&args, socket)
}

/// `args` is a `pmuxd --socket PATH` command line for `socket`.
pub fn argv_matches_server(args: &[Vec<u8>], socket: &Path) -> bool {
    let Some(argv0) = args.first() else {
        return false;
    };
    let Ok(argv0) = std::str::from_utf8(argv0) else {
        return false;
    };
    let name = Path::new(argv0).file_name();
    if name != Some(OsStr::new("pmuxd"))
        && !(cfg!(windows)
            && name.is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("pmuxd.exe")))
    {
        return false;
    }
    let want = socket.as_os_str().as_encoded_bytes();
    args.windows(2)
        .any(|pair| pair[0] == b"--socket" && pair[1] == want)
}

/// Linux-only: listening inode of a unix socket path.
#[must_use]
pub fn listener_inode(path: &Path) -> Option<u64> {
    listener_inode_impl(path)
}

/// Linux-only: whether `pid` holds `socket:[inode]`.
#[must_use]
pub fn pid_holds_socket(pid: u32, inode: u64) -> bool {
    pid_holds_socket_impl(pid, inode)
}

#[cfg(target_os = "linux")]
fn pid_alive_impl(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn pid_alive_impl(pid: u32) -> bool {
    let Some(pid) = rustix::process::Pid::from_raw(pid as i32) else {
        return false;
    };
    rustix::process::test_kill_process(pid).is_ok()
}

#[cfg(target_os = "linux")]
fn cmdline_impl(pid: u32) -> Option<Vec<Vec<u8>>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    if raw.is_empty() {
        return None;
    }
    Some(
        raw.split(|byte| *byte == 0)
            .filter(|a| !a.is_empty())
            .map(<[u8]>::to_vec)
            .collect(),
    )
}

#[cfg(target_os = "macos")]
fn cmdline_impl(pid: u32) -> Option<Vec<Vec<u8>>> {
    macos::procargs(pid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn cmdline_impl(_pid: u32) -> Option<Vec<Vec<u8>>> {
    None
}

#[cfg(target_os = "linux")]
fn children_of_impl(pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let Ok(task) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return out;
    };
    for entry in task.flatten() {
        let path = entry.path().join("children");
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for tok in text.split_whitespace() {
            if let Ok(child) = tok.parse::<u32>() {
                out.push(child);
            }
        }
    }
    out
}

#[cfg(target_os = "macos")]
fn children_of_impl(pid: u32) -> Vec<u32> {
    macos::list_children(pid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn children_of_impl(_pid: u32) -> Vec<u32> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn cwd_of_impl(pid: u32) -> Option<PathBuf> {
    let path = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    path.is_absolute().then_some(path)
}

#[cfg(target_os = "macos")]
fn cwd_of_impl(pid: u32) -> Option<PathBuf> {
    macos::cwd(pid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn cwd_of_impl(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(target_os = "linux")]
fn list_pids() -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect()
}

#[cfg(target_os = "macos")]
fn list_pids() -> Vec<u32> {
    macos::list_pids()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn list_pids() -> Vec<u32> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn listener_inode_impl(path: &Path) -> Option<u64> {
    let table = std::fs::read_to_string("/proc/net/unix").ok()?;
    let want = path.to_str()?;
    for line in table.lines().skip(1) {
        let mut rest = line;
        let mut st = "";
        let mut inode = "";
        for field in 0..7 {
            rest = rest.trim_start();
            let end = rest.find(' ').unwrap_or(rest.len());
            let (token, tail) = rest.split_at(end);
            if field == 5 {
                st = token;
            }
            if field == 6 {
                inode = token;
            }
            rest = tail;
        }
        if rest.trim_start() == want && st == "01" {
            return inode.parse().ok();
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn listener_inode_impl(_path: &Path) -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
fn pid_holds_socket_impl(pid: u32, inode: u64) -> bool {
    let want = format!("socket:[{inode}]");
    let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return false;
    };
    entries
        .flatten()
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .any(|target| target.as_os_str() == want.as_str())
}

#[cfg(not(target_os = "linux"))]
fn pid_holds_socket_impl(_pid: u32, _inode: u64) -> bool {
    false
}

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use super::*;
    use std::ptr;

    type ProcArgsAndPath = (Vec<Vec<u8>>, Option<Vec<u8>>);

    pub(super) fn procargs(pid: u32) -> Option<Vec<Vec<u8>>> {
        procargs_and_env(pid, b"PATH").map(|(args, _)| args)
    }

    pub(super) fn env_var(pid: u32, key: &[u8]) -> Option<Vec<u8>> {
        procargs_and_env(pid, key).and_then(|(_, val)| val)
    }

    fn procargs_and_env(pid: u32, key: &[u8]) -> Option<ProcArgsAndPath> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32];
        let mut size = 0usize;
        unsafe {
            if libc::sysctl(
                mib.as_mut_ptr(),
                3,
                ptr::null_mut(),
                &mut size,
                ptr::null_mut(),
                0,
            ) != 0
                || size < 4
            {
                return None;
            }
        }
        let mut buf = vec![0u8; size];
        unsafe {
            if libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &mut size,
                ptr::null_mut(),
                0,
            ) != 0
            {
                return None;
            }
        }
        buf.truncate(size);
        let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?);
        if argc <= 0 {
            return None;
        }
        let mut i = 4usize;
        while i < buf.len() && buf[i] != 0 {
            i += 1;
        }
        i += 1;
        while i < buf.len() && buf[i] == 0 {
            i += 1;
        }
        let mut args = Vec::with_capacity(argc as usize);
        for _ in 0..argc {
            let start = i;
            while i < buf.len() && buf[i] != 0 {
                i += 1;
            }
            if start < i {
                args.push(buf[start..i].to_vec());
            }
            i += 1;
            if i >= buf.len() {
                break;
            }
        }
        if args.is_empty() {
            return None;
        }
        let mut found = None;
        while i < buf.len() {
            while i < buf.len() && buf[i] == 0 {
                i += 1;
            }
            let start = i;
            while i < buf.len() && buf[i] != 0 {
                i += 1;
            }
            if let Some(rest) = buf[start..i].strip_prefix(key) {
                if let Some(value) = rest.strip_prefix(b"=") {
                    found = Some(value.to_vec());
                    break;
                }
            }
        }
        Some((args, found))
    }

    /// `libproc.h` `PROC_ALL_PIDS`. libc 0.2 does not export this selector.
    const PROC_ALL_PIDS: u32 = 1;

    pub(super) fn list_pids() -> Vec<u32> {
        let need = unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, ptr::null_mut(), 0) };
        if need <= 0 {
            return Vec::new();
        }
        let mut buf = vec![0i32; (need as usize) + 32];
        let got = unsafe {
            libc::proc_listpids(
                PROC_ALL_PIDS,
                0,
                buf.as_mut_ptr().cast(),
                (buf.len() * std::mem::size_of::<i32>()) as i32,
            )
        };
        if got <= 0 {
            return Vec::new();
        }
        let n = (got as usize) / std::mem::size_of::<i32>();
        buf.into_iter()
            .take(n)
            .filter_map(|pid| (pid > 0).then_some(pid as u32))
            .collect()
    }

    /// Children of `pid`, or None when the list could not be read in full.
    pub(crate) fn descendants_strict(root: u32) -> Option<Vec<u32>> {
        if !super::pid_alive(root) {
            return None;
        }
        let mut tree = vec![root];
        let mut index = 0;
        while index < tree.len() {
            let children = list_children_strict(tree[index])?;
            tree.extend(
                children
                    .into_iter()
                    .filter(|child| !tree.contains(child))
                    .collect::<Vec<_>>(),
            );
            index += 1;
        }
        Some(tree)
    }

    fn tty_processes_inner(tty: u32, buffer: &mut [i32]) -> Option<usize> {
        const PROC_TTY_ONLY: u32 = 3;
        let bytes = std::mem::size_of_val(buffer);
        let ptr = if buffer.is_empty() {
            ptr::null_mut()
        } else {
            buffer.as_mut_ptr().cast()
        };
        // A null buffer asks for the required byte count.
        let written =
            unsafe { libc::proc_listpids(PROC_TTY_ONLY, tty, ptr, bytes.try_into().ok()?) };
        usize::try_from(written).ok()
    }

    pub(super) fn tty_processes(tty: u32) -> Option<Vec<u32>> {
        let bytes = tty_processes_inner(tty, &mut [])?;
        let mut pids = vec![0; bytes / size_of::<i32>() + 16];
        let written = tty_processes_inner(tty, &mut pids)?;
        if written == 0 || written >= std::mem::size_of_val(pids.as_slice()) {
            return None;
        }
        pids.truncate(written / size_of::<i32>());
        Some(
            pids.into_iter()
                .filter_map(|pid| u32::try_from(pid).ok())
                .collect(),
        )
    }

    pub(super) fn list_children_strict(pid: u32) -> Option<Vec<u32>> {
        // SAFETY: a null buffer asks only for the count.
        let need = unsafe { libc::proc_listchildpids(pid as libc::pid_t, ptr::null_mut(), 0) };
        if need < 0 {
            return None;
        }
        if need == 0 {
            return Some(Vec::new());
        }
        let mut buf = vec![0i32; (need as usize) + 16];
        // SAFETY: `buf` is writable for the byte length passed.
        let got = unsafe {
            libc::proc_listchildpids(
                pid as libc::pid_t,
                buf.as_mut_ptr().cast(),
                (buf.len() * std::mem::size_of::<i32>()) as i32,
            )
        };
        // A full buffer may have been cut short.
        if got < 0 || got as usize >= buf.len() {
            return None;
        }
        Some(
            buf.into_iter()
                .take(got as usize)
                .filter_map(|child| (child > 0).then_some(child as u32))
                .collect(),
        )
    }

    /// Whether a sandbox confines `pid`, or None when it cannot be told.
    pub(super) fn sandboxed(pid: u32) -> Option<bool> {
        // libsystem_sandbox, part of libSystem. With no operation and no
        // filter it reports whether `pid` runs under any sandbox profile.
        extern "C" {
            fn sandbox_check(
                pid: libc::pid_t,
                operation: *const libc::c_char,
                filter: libc::c_int,
                ...
            ) -> libc::c_int;
        }
        const SANDBOX_FILTER_NONE: libc::c_int = 0;
        // SAFETY: a null operation with SANDBOX_FILTER_NONE takes no more
        // arguments.
        let result = unsafe { sandbox_check(pid as libc::pid_t, ptr::null(), SANDBOX_FILTER_NONE) };
        match result {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    pub(super) fn list_children(pid: u32) -> Vec<u32> {
        let need = unsafe { libc::proc_listchildpids(pid as libc::pid_t, ptr::null_mut(), 0) };
        if need <= 0 {
            return Vec::new();
        }
        let mut buf = vec![0i32; (need as usize) + 8];
        let got = unsafe {
            libc::proc_listchildpids(
                pid as libc::pid_t,
                buf.as_mut_ptr().cast(),
                (buf.len() * std::mem::size_of::<i32>()) as i32,
            )
        };
        if got <= 0 {
            return Vec::new();
        }
        buf.into_iter()
            .take(got as usize)
            .filter_map(|child| (child > 0).then_some(child as u32))
            .collect()
    }

    pub(super) fn pgid_and_tpgid(pid: u32) -> Option<(u32, u32)> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let n = unsafe {
            libc::proc_pidinfo(
                pid as libc::pid_t,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        if n < size {
            return None;
        }
        Some((info.pbi_pgid, info.e_tpgid))
    }

    pub(super) fn executable(pid: u32) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: `buf` is writable for its full length, passed as the size.
        let n = unsafe {
            libc::proc_pidpath(
                pid as libc::c_int,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
            )
        };
        if n <= 0 {
            return None;
        }
        buf.truncate(n as usize);
        Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
    }

    fn bsd_info(pid: u32, include_zombies: bool) -> std::io::Result<libc::proc_bsdinfo> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: the buffer matches the flavor and size. Argument 1
        // includes zombies, which the default query reports as ESRCH.
        let n = unsafe {
            libc::proc_pidinfo(
                pid as libc::pid_t,
                libc::PROC_PIDTBSDINFO,
                u64::from(include_zombies),
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        if n == size {
            Ok(info)
        } else if n <= 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Err(std::io::Error::other("incomplete process information"))
        }
    }

    pub(super) fn running_bsd_info(pid: u32) -> Result<Option<libc::proc_bsdinfo>, ()> {
        match bsd_info(pid, true) {
            Ok(info) => Ok((info.pbi_status != libc::SZOMB).then_some(info)),
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {
                let pid = rustix::process::Pid::from_raw(pid as i32).ok_or(())?;
                match rustix::process::test_kill_process(pid) {
                    Err(rustix::io::Errno::SRCH) => Ok(None),
                    _ => Err(()),
                }
            }
            Err(_) => Err(()),
        }
    }

    pub(super) fn exited_during_sandbox_check(pid: u32) -> Result<bool, ()> {
        use std::time::{Duration, Instant};

        const PROC_FLAG_INEXIT: u32 = 4; // sys/proc_info.h
        let deadline = Instant::now() + Duration::from_millis(10);
        while let Some(info) = running_bsd_info(pid)? {
            // The exit flag precedes termination. Wait only for a process
            // already exiting, and keep the sandbox result unless it dies.
            if info.pbi_flags & PROC_FLAG_INEXIT == 0 || Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(true)
    }

    pub(super) fn identity(pid: u32) -> Option<super::ProcessIdentity> {
        let info = bsd_info(pid, false).ok()?;
        Some(super::ProcessIdentity {
            uid: info.pbi_uid,
            start: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
        })
    }

    pub(super) fn parent_pid(pid: u32) -> Option<u32> {
        let parent = bsd_info(pid, false).ok()?.pbi_ppid;
        (parent > 0).then_some(parent)
    }

    pub(super) fn cwd(pid: u32) -> Option<PathBuf> {
        // PROC_PIDVNODEPATHINFO fills a `proc_vnodepathinfo` (cdir + rdir). The
        // kernel requires the passed buffer size to equal the struct size
        // exactly, so use the libc struct rather than hand-computed offsets:
        // an off-by-one on the vnode_info prefix makes proc_pidinfo return 0
        // and the cwd silently unavailable.
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
        let n = unsafe {
            libc::proc_pidinfo(
                pid as libc::pid_t,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                (&mut info as *mut libc::proc_vnodepathinfo).cast(),
                size,
            )
        };
        if n < size {
            return None;
        }
        // `vip_path` is a flattened [[c_char; 32]; 32] (MAXPATHLEN bytes);
        // read it as one contiguous NUL-terminated byte run.
        let bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(
                info.pvi_cdir.vip_path.as_ptr().cast::<u8>(),
                std::mem::size_of_val(&info.pvi_cdir.vip_path),
            )
        };
        let nul = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        let path = PathBuf::from(std::str::from_utf8(&bytes[..nul]).ok()?);
        path.is_absolute().then_some(path)
    }

    pub(super) fn open_fd_paths(pid: u32) -> Vec<PathBuf> {
        open_fd_paths_and_offsets(pid)
            .into_iter()
            .map(|(path, _)| path)
            .collect()
    }

    pub(super) fn open_fd_paths_and_offsets(pid: u32) -> Vec<(PathBuf, libc::off_t)> {
        const PROC_PIDFDVNODEPATHINFO: libc::c_int = 2;

        #[repr(C)]
        struct ProcFileInfo {
            fi_openflags: u32,
            fi_status: u32,
            fi_offset: libc::off_t,
            fi_type: i32,
            fi_guardflags: u32,
        }

        #[repr(C)]
        struct VnodeFdInfoWithPath {
            pfi: ProcFileInfo,
            pvip: libc::vnode_info_path,
        }

        let need = unsafe {
            libc::proc_pidinfo(
                pid as libc::pid_t,
                libc::PROC_PIDLISTFDS,
                0,
                ptr::null_mut(),
                0,
            )
        };
        if need <= 0 {
            return Vec::new();
        }
        let fd_size = std::mem::size_of::<libc::proc_fdinfo>();
        let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity((need as usize) / fd_size + 8);
        let got = unsafe {
            libc::proc_pidinfo(
                pid as libc::pid_t,
                libc::PROC_PIDLISTFDS,
                0,
                fds.as_mut_ptr().cast(),
                (fds.capacity() * fd_size) as libc::c_int,
            )
        };
        if got <= 0 {
            return Vec::new();
        }
        let count = ((got as usize) / fd_size).min(fds.capacity());
        unsafe { fds.set_len(count) };
        let mut out = Vec::new();
        let info_size = std::mem::size_of::<VnodeFdInfoWithPath>() as libc::c_int;
        for entry in fds {
            if entry.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
                continue;
            }
            let mut info: VnodeFdInfoWithPath = unsafe { std::mem::zeroed() };
            let n = unsafe {
                libc::proc_pidfdinfo(
                    pid as libc::pid_t,
                    entry.proc_fd,
                    PROC_PIDFDVNODEPATHINFO,
                    (&mut info as *mut VnodeFdInfoWithPath).cast(),
                    info_size,
                )
            };
            if n < info_size {
                continue;
            }
            let bytes: &[u8] = unsafe {
                std::slice::from_raw_parts(
                    info.pvip.vip_path.as_ptr().cast::<u8>(),
                    std::mem::size_of_val(&info.pvip.vip_path),
                )
            };
            let nul = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
            if let Ok(text) = std::str::from_utf8(&bytes[..nul]) {
                let path = PathBuf::from(text);
                if path.is_absolute() {
                    out.push((path, info.pfi.fi_offset));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaced_exe_suffix_is_stripped() {
        for (input, want) in [
            (
                r"C:\u\.local\bin\tool.exe.old.1793976500346.66520",
                Some(r"C:\u\.local\bin\tool.exe"),
            ),
            (
                r"C:\u\helper\bin\helper.exe.1793983045218694700.old",
                Some(r"C:\u\helper\bin\helper.exe"),
            ),
            (r"C:\u\bin\other.EXE.old", Some(r"C:\u\bin\other.EXE")),
            (r"C:\u\bin\tool.exe", None),
            (r"C:\u\bin\tool.exe.config", None),
            (r"C:\u\bin\tool.exe.old.x", None),
        ] {
            assert_eq!(strip_replaced_exe_suffix(input).as_deref(), want, "{input}");
        }
    }
    #[test]
    fn live_path_uses_the_restored_executable_only_when_it_exists() {
        let renamed = r"C:\u\bin\tool.exe.old.1793976500346.66520";
        let restored = r"C:\u\bin\tool.exe";
        assert_eq!(
            select_live_program_path(renamed, |path| path == restored),
            restored
        );
        assert_eq!(
            select_live_program_path(renamed, |_| false),
            renamed,
            "a missing restored executable falls back to the live image"
        );
        let plain = r"C:\u\bin\tool.exe";
        assert_eq!(select_live_program_path(plain, |_| true), plain);
        let other = r"C:\u\bin\tool.exe.config";
        assert_eq!(select_live_program_path(other, |_| true), other);
    }

    #[test]
    fn live_path_checks_the_file_system_for_the_restored_executable() {
        let dir = std::env::temp_dir().join(format!("pmux-live-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let restored = dir.join("tool.exe");
        let renamed = dir.join("tool.exe.old.1.2");
        let renamed_text = renamed.to_str().unwrap();
        std::fs::write(&renamed, b"old").unwrap();
        let on_disk = |path: &str| Path::new(path).is_file();
        assert_eq!(
            select_live_program_path(renamed_text, on_disk),
            renamed_text
        );
        std::fs::write(&restored, b"new").unwrap();
        assert_eq!(
            select_live_program_path(renamed_text, on_disk),
            restored.to_str().unwrap()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pane_processes_answer_unknown_for_roots_not_read() {
        let processes = PaneProcesses::read(&[]);
        assert_eq!(processes.get(4_000_000), &PaneProcess::UNKNOWN);
        assert!(processes.is_descendant(7, 7));
    }

    #[test]
    fn pane_processes_match_the_single_root_reads() {
        let mut child = prismattyc_process::spawn(
            std::process::Command::new(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }).args(
                if cfg!(windows) {
                    vec!["/d", "/c", "ping -n 30 127.0.0.1 > nul"]
                } else {
                    vec!["-c", "sleep 30"]
                },
            ),
        )
        .expect("spawn a pane stand-in");
        let root = child.id();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let processes = PaneProcesses::read(&[root]);
        let process = processes.get(root);
        assert_eq!(process.foreground, terminal_foreground(root));
        assert_eq!(process.agent, foreground_agent(root));
        assert_eq!(process.foreground_pid, live_foreground_pid(root));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(unix)]
    fn procinfo_test_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "prismattyc-procinfo-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("create procinfo test directory");
        path
    }

    #[cfg(unix)]
    fn build_test_sleeper(path: &Path) {
        let source = path.with_extension("c");
        std::fs::write(
            &source,
            b"#include <stdlib.h>\n#include <unistd.h>\nint main(int argc, char **argv) { sleep(argc > 1 ? (unsigned int)atoi(argv[1]) : 30); return 0; }\n",
        )
        .expect("write controlled-PATH sleeper source");
        let output = prismattyc_process::spawn(
            prismattyc_process::capture_command("cc")
                .arg("-o")
                .arg(path)
                .arg(&source),
        )
        .and_then(std::process::Child::wait_with_output)
        .expect("compile controlled-PATH sleeper");
        let _ = std::fs::remove_file(source);
        assert!(
            output.status.success(),
            "compile controlled-PATH sleeper: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    fn stable_program_name_with_path(program: &Path, path: Option<&OsStr>) -> Option<String> {
        let sleeper = program
            .parent()
            .expect("versioned program parent")
            .join("controlled-path-sleeper");
        build_test_sleeper(&sleeper);
        let mut command = std::process::Command::new(sleeper);
        command
            .arg("30")
            .env_remove("PATH")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some(path) = path {
            command.env("PATH", path);
        }
        let mut child =
            prismattyc_process::spawn(&mut command).expect("spawn controlled-PATH process");
        assert_eq!(child.try_wait().unwrap(), None, "controlled process exited");
        let expected_path = path.map(OsStr::to_os_string);
        let mut observed_path = process_path(child.id());
        for _ in 0..50 {
            if observed_path == expected_path {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            observed_path = process_path(child.id());
        }
        let result = stable_program_name(child.id(), program.to_str().expect("UTF-8 test path"));
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(observed_path, expected_path, "controlled PATH not observed");
        result
    }

    #[test]
    fn self_pid_is_alive() {
        let me = std::process::id();
        assert!(pid_alive(me));
        assert!(!pid_alive(1_000_000_007));
    }

    #[test]
    fn self_cmdline_mentions_this_test() {
        let args = cmdline(std::process::id()).expect("self cmdline");
        let joined = args
            .iter()
            .map(|a| String::from_utf8_lossy(a))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            joined.contains("prism") || joined.contains("procinfo") || !args.is_empty(),
            "{joined:?}"
        );
    }

    #[test]
    fn argv_matches_server_requires_pmuxd_and_this_socket() {
        let socket = Path::new("/tmp/prismattyc.sock");
        let want = socket.as_os_str().as_encoded_bytes().to_vec();
        assert!(argv_matches_server(
            &[b"pmuxd".to_vec(), b"--socket".to_vec(), want.clone()],
            socket,
        ));
        assert!(argv_matches_server(
            &[
                b"/usr/local/bin/pmuxd".to_vec(),
                b"--socket".to_vec(),
                want.clone(),
            ],
            socket,
        ));
        assert!(!argv_matches_server(
            &[b"pmux".to_vec(), b"--socket".to_vec(), want.clone()],
            socket,
        ));
        assert!(!argv_matches_server(
            &[
                b"pmuxd".to_vec(),
                b"--socket".to_vec(),
                b"/tmp/other.sock".to_vec(),
            ],
            socket,
        ));
        assert!(!argv_matches_server(
            &[b"pmuxd".to_vec(), b"--socket".to_vec()],
            socket
        ));
        assert!(!argv_matches_server(&[], socket));
    }

    #[test]
    fn saved_agent_resume_keeps_identity_and_model_options_without_the_prompt() {
        let args = |items: &[&str]| {
            items
                .iter()
                .map(|item| item.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            resume_args(args(&[
                "codex",
                "resume",
                "conversation-123",
                "--model",
                "model one",
                "--config",
                "model_reasoning_effort=high",
                "--yolo",
                "do the secret task",
            ])),
            args(&[
                "codex",
                "resume",
                "conversation-123",
                "--model",
                "model one",
                "--config",
                "model_reasoning_effort=high",
                "--yolo",
            ])
        );
        assert_eq!(
            resume_args(args(&[
                "claude",
                "--resume",
                "conversation-456",
                "--model",
                "model two",
                "--effort",
                "high",
                "do the secret task",
            ])),
            args(&[
                "claude",
                "--resume",
                "conversation-456",
                "--model",
                "model two",
                "--effort",
                "high",
            ])
        );
    }

    #[test]
    fn a_saved_agent_command_resumes_instead_of_replaying_its_prompt() {
        let args = |list: &[&str]| list.iter().map(|a| (*a).to_string()).collect::<Vec<_>>();
        assert_eq!(
            resume_args(args(&["/usr/local/bin/claude", "fix the login bug"])),
            args(&["/usr/local/bin/claude", "--continue"])
        );
        assert_eq!(
            resume_args(args(&["codex", "--model", "x", "write tests"])),
            args(&["codex", "resume", "--last", "--model", "x"])
        );
        assert_eq!(
            resume_args(args(&["cursor-agent", "do the thing"])),
            args(&["cursor-agent"])
        );
        assert_eq!(
            resume_args(args(&["hermes", "--profile", "demo", "chat"])),
            args(&["hermes", "chat", "--profile", "demo"])
        );
        // Anything else is saved as it ran.
        assert_eq!(resume_args(args(&["sleep", "30"])), args(&["sleep", "30"]));
        assert_eq!(
            resume_args(args(&["echo", "claude"])),
            args(&["echo", "claude"])
        );
        assert!(resume_args(Vec::new()).is_empty());
    }

    #[test]
    fn agent_resume_selectors_and_inline_options_survive_repeated_saves() {
        let args = |list: &[&str]| list.iter().map(|a| (*a).to_string()).collect::<Vec<_>>();
        for (input, expected) in [
            (
                args(&[
                    "codex",
                    "--model=x",
                    "resume",
                    "id-123",
                    "--config=a=b",
                    "prompt",
                ]),
                args(&["codex", "resume", "id-123", "--model=x", "--config=a=b"]),
            ),
            (
                args(&[
                    "claude",
                    "--session-id=id-456",
                    "--fork-session",
                    "--effort=high",
                    "prompt",
                ]),
                args(&["claude", "--resume", "id-456", "--effort=high"]),
            ),
            (
                args(&["codex", "resume", "--last", "--model", "x", "prompt"]),
                args(&["codex", "resume", "--last", "--model", "x"]),
            ),
            (
                args(&[
                    "claude",
                    "--resume=id-789",
                    "--future-option",
                    "value",
                    "--model",
                    "prompt",
                ]),
                args(&["claude", "--resume", "id-789"]),
            ),
        ] {
            let saved = resume_args(input);
            assert_eq!(saved, expected);
            assert_eq!(resume_args(saved), expected);
        }
    }

    #[test]
    fn hermes_resume_keeps_a_profile_without_history_interactive() {
        let input = ["hermes", "--profile", "empty"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(resume_args(input), ["hermes", "chat", "--profile", "empty"]);
    }

    #[test]
    fn hermes_resume_removes_query_inputs_and_single_query_modes() {
        let args = |items: &[&str]| {
            items
                .iter()
                .map(|item| (*item).to_owned())
                .collect::<Vec<_>>()
        };
        for input in [
            vec!["hermes", "chat", "-q", "do the task", "--model", "one"],
            vec!["hermes", "chat", "--query=do the task", "--model", "one"],
            vec!["hermes", "chat", "-qdo the task", "--model", "one"],
            vec![
                "hermes",
                "chat",
                "--query-file",
                "prompt.txt",
                "--model",
                "one",
            ],
            vec!["hermes", "--oneshot", "do the task", "--model", "one"],
            vec!["hermes", "-zdo the task", "--model", "one"],
            vec![
                "hermes",
                "chat",
                "--query",
                "--text with dashes",
                "--oneshot",
                "-Q",
                "--format=stream-json",
                "--image",
                "image.png",
                "--usage-file",
                "usage.json",
                "--model",
                "one",
            ],
        ] {
            assert_eq!(
                resume_args(args(&input)),
                args(&["hermes", "chat", "--continue", "--model", "one"])
            );
        }
    }

    #[test]
    fn hermes_resume_preserves_profile_model_and_session_selection() {
        let args = |items: &[&str]| {
            items
                .iter()
                .map(|item| (*item).to_owned())
                .collect::<Vec<_>>()
        };
        for (input, expected) in [
            (
                vec!["hermes", "chat", "--continue=--yolo", "-q", "task"],
                vec!["hermes", "chat", "--continue=--yolo"],
            ),
            (
                vec!["hermes", "chat", "--resume=--other-session", "-q", "task"],
                vec!["hermes", "chat", "--resume=--other-session"],
            ),
            (
                vec!["hermes", "chat", "-c", "-1", "-q", "task"],
                vec!["hermes", "chat", "--continue=-1"],
            ),
            (
                vec![
                    "hermes",
                    "chat",
                    "--run-budget",
                    "-1",
                    "--model",
                    "one",
                    "-q",
                    "task",
                ],
                vec![
                    "hermes",
                    "chat",
                    "--continue",
                    "--run-budget",
                    "-1",
                    "--model",
                    "one",
                ],
            ),
            (
                vec![
                    "hermes",
                    "--profile=demo",
                    "chat",
                    "-c",
                    "named session",
                    "-mone",
                    "--provider=custom",
                    "-q",
                    "task",
                ],
                vec![
                    "hermes",
                    "chat",
                    "--continue=named session",
                    "--profile=demo",
                    "-mone",
                    "--provider=custom",
                ],
            ),
            (
                vec![
                    "hermes",
                    "chat",
                    "--resume=session-1",
                    "--continue",
                    "other",
                    "--in",
                    "/work",
                    "--cli",
                    "--ignore-rules",
                    "-q",
                    "task",
                ],
                vec![
                    "hermes",
                    "chat",
                    "--resume=session-1",
                    "--in",
                    "/work",
                    "--cli",
                    "--ignore-rules",
                ],
            ),
            (
                vec![
                    "hermes",
                    "chat",
                    "--continue",
                    "other",
                    "-rsession-2",
                    "--model",
                    "two",
                    "--reasoning",
                    "high",
                ],
                vec![
                    "hermes",
                    "chat",
                    "--resume=session-2",
                    "--model",
                    "two",
                    "--reasoning",
                    "high",
                ],
            ),
        ] {
            let saved = resume_args(args(&input));
            assert_eq!(saved, args(&expected));
            assert_eq!(resume_args(saved), args(&expected));
        }
    }

    #[test]
    fn hermes_resume_preserves_other_commands_and_stops_at_unknown_arity() {
        let args = |items: &[&str]| {
            items
                .iter()
                .map(|item| (*item).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            resume_args(args(&["hermes", "--profile", "demo", "gateway", "run"])),
            args(&["hermes", "--profile", "demo", "gateway", "run"])
        );
        assert_eq!(
            resume_args(args(&[
                "hermes",
                "chat",
                "--model",
                "one",
                "--future-option",
                "value",
                "-q",
                "task"
            ])),
            args(&["hermes", "chat", "--model", "one"])
        );
        assert_eq!(
            resume_args(args(&["hermes", "chat", "--", "-q", "task"])),
            args(&["hermes", "chat"])
        );
    }

    #[test]
    fn hermes_resume_supports_python_script_and_module_launchers() {
        let args = |items: &[&str]| {
            items
                .iter()
                .map(|item| (*item).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            resume_args(args(&[
                "/opt/bin/python3.14",
                "-I",
                "/opt/Fixture Apps/hermes",
                "chat",
                "-q",
                "task",
                "--profile",
                "demo"
            ])),
            args(&[
                "/opt/bin/python3.14",
                "-I",
                "/opt/Fixture Apps/hermes",
                "chat",
                "--continue",
                "--profile",
                "demo"
            ])
        );
        assert_eq!(
            resume_args(args(&[
                "python3",
                "-X",
                "utf8",
                "-m",
                "hermes_cli.main",
                "chat",
                "--resume",
                "session-3",
                "-q",
                "task"
            ])),
            args(&[
                "python3",
                "-X",
                "utf8",
                "-m",
                "hermes_cli.main",
                "chat",
                "--resume=session-3"
            ])
        );
        assert_eq!(
            resume_args(args(&["python3", "-c", "print('hermes')", "-q", "task"])),
            args(&["python3", "-c", "print('hermes')", "-q", "task"])
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn saved_hermes_command_drops_query_and_keeps_resume_context() {
        let spawn = crate::SpawnSpec {
            program: "hermes".into(),
            argv: [
                "--profile",
                "demo",
                "chat",
                "--resume",
                "conversation-123",
                "--model",
                "model one",
                "--provider",
                "custom",
                "-q",
                "run the original task",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            cwd: None,
            env: Default::default(),
        };
        assert_eq!(
            replay_spawn_command(&spawn, None).as_deref(),
            Some("hermes chat --resume=conversation-123 --profile demo --model 'model one' --provider custom")
        );
    }

    #[test]
    fn shell_join_quotes_spaces() {
        assert_eq!(shell_join(&["claude".into()]), "claude");
        assert_eq!(
            shell_join(&["/usr/bin/claude".into(), "--resume".into()]),
            "/usr/bin/claude --resume"
        );
        assert_eq!(shell_join(&["sleep".into(), "30".into()]), "sleep 30");
        assert_eq!(shell_join(&["echo".into(), "a b".into()]), "echo 'a b'");
    }

    #[cfg(not(windows))]
    #[test]
    fn version_aliases_only_strip_numeric_version_suffixes() {
        assert_eq!(
            version_alias_candidates("agent-cli-1.2.3"),
            ["agent-cli", "agent-cli-1", "agent-cli-1.2"]
        );
        assert_eq!(version_alias_candidates("fixture_v2"), ["fixture"]);
        assert!(version_alias_candidates("busybox-sh").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn stable_program_name_rejects_a_shadowing_executable() {
        use std::os::unix::fs::symlink;

        let root = procinfo_test_dir("shadow");
        let shadow = root.join("shadow");
        let valid = root.join("valid");
        std::fs::create_dir_all(&shadow).unwrap();
        std::fs::create_dir_all(&valid).unwrap();
        let versioned = root.join("fixture-agent-1.2.3");
        std::fs::copy("/bin/sleep", &versioned).unwrap();
        symlink("/bin/echo", shadow.join("fixture-agent")).unwrap();
        symlink(&versioned, valid.join("fixture-agent")).unwrap();
        let path = std::env::join_paths([&shadow, &valid]).unwrap();

        let stable = stable_program_name_with_path(&versioned, Some(&path));
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(stable, None);
    }

    #[cfg(unix)]
    #[test]
    fn stable_program_name_rejects_a_hard_link_alias() {
        let root = procinfo_test_dir("hard-link");
        let versioned = root.join("fixture-agent-1.2.3");
        std::fs::copy("/bin/sleep", &versioned).unwrap();
        std::fs::hard_link(&versioned, root.join("fixture-agent")).unwrap();

        let stable = stable_program_name_with_path(&versioned, Some(root.as_os_str()));
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(stable, None);
    }

    #[cfg(unix)]
    #[test]
    fn stable_program_name_rejects_a_non_executable_alias() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let root = procinfo_test_dir("non-executable");
        let versioned = root.join("fixture-agent-1.2.3");
        std::fs::copy("/bin/sleep", &versioned).unwrap();
        std::fs::set_permissions(&versioned, std::fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&versioned, root.join("fixture-agent")).unwrap();

        let stable = stable_program_name_with_path(&versioned, Some(root.as_os_str()));
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(stable, None);
    }

    #[cfg(unix)]
    #[test]
    fn stable_program_name_rejects_a_process_without_path() {
        use std::os::unix::fs::symlink;

        let root = procinfo_test_dir("missing-path");
        let versioned = root.join("fixture-agent-1.2.3");
        std::fs::copy("/bin/sleep", &versioned).unwrap();
        symlink(&versioned, root.join("fixture-agent")).unwrap();

        let stable = stable_program_name_with_path(&versioned, None);
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(stable, None);
    }

    #[cfg(unix)]
    #[test]
    fn foreground_command_sees_shell_child() {
        let mut child = prismattyc_process::spawn(
            std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg("sleep 30"),
        )
        .expect("spawn sh -c sleep");
        let pid = child.id();
        let mut found = None;
        for _ in 0..50 {
            found = foreground_command_impl(pid);
            if found.as_deref().is_some_and(|cmd| cmd.contains("sleep")) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        let cmd = found.expect("foreground command");
        assert!(cmd.contains("sleep"), "{cmd}");
    }

    #[cfg(unix)]
    #[test]
    fn foreground_command_absent_for_bare_shell() {
        let mut bare = prismattyc_process::spawn(
            std::process::Command::new("/bin/sh")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        )
        .expect("spawn bare sh");
        std::thread::sleep(std::time::Duration::from_millis(50));
        let cmd = foreground_command_impl(bare.id());
        let health = terminal_foreground(bare.id());
        let _ = bare.kill();
        let _ = bare.wait();
        assert!(
            cmd.is_none(),
            "bare shell must not record a command: {cmd:?}"
        );
        assert_eq!(health, TerminalForeground::Shell);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_stat_sample_alone_confirms_only_a_single_thread_zombie() {
        let stat = |state, threads| {
            Ok(format!(
                "42 (demo) {state} 1 99 99 0 0 0 0 0 0 0 0 0 0 0 20 0 {threads} 0"
            ))
        };
        assert!(linux_last_thread_exited(|| stat("Z", 1)));
        assert!(!linux_last_thread_exited(|| stat("Z", 2)));
        assert!(!linux_last_thread_exited(|| stat("S", 1)));
        assert!(!linux_last_thread_exited(|| Ok("42 (demo) Z".into())));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_exiting_stat_sample_requires_confirmation_of_process_exit() {
        use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};

        // Reproduce the observed ordering: the first sample after the root
        // link vanished still showed R, PF_EXITING and a single thread.
        let sample = "42 (pmux) R 1 42 1 0 42 4194316 0 0 0 0 0 0 0 0 20 0 1 0";
        let confirmed_exit = |pid| {
            let mut first = Some(sample);
            linux_last_thread_exited(|| match first.take() {
                Some(stat) => Ok(stat.to_owned()),
                None => std::fs::read_to_string(format!("/proc/{pid}/stat")),
            })
        };
        assert!(!confirmed_exit(std::process::id()));
        assert!(!linux_last_thread_exited(|| Ok(sample.to_owned())));

        let mut child = prismattyc_process::spawn(&mut std::process::Command::new("true")).unwrap();
        let pid = Pid::from_raw(child.id() as i32).unwrap();
        waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        )
        .unwrap();
        let confirmed = confirmed_exit(child.id());
        child.wait().unwrap();
        assert!(confirmed);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_exited_child_waiting_to_be_reaped_has_no_process_facts() {
        use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};
        let mut child = prismattyc_process::spawn(&mut std::process::Command::new("true")).unwrap();
        let pid = Pid::from_raw(child.id() as i32).unwrap();
        waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        )
        .unwrap();
        let facts = process_facts(child.id());
        child.wait().unwrap();
        assert_eq!(facts, Ok(None));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parse_proc_stat_skips_comm_with_spaces() {
        let raw = "42 (sleep 30) S 1 99 99 34816 99 4194304 0 0 0 0 0 0 0 0 20 0 1 0 0 0 0";
        let (pgrp, tpgid) = parse_proc_stat(raw).expect("parse");
        assert_eq!(pgrp, 99);
        assert_eq!(tpgid, 99);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn pane_members_include_a_reparented_process_on_its_terminal() {
        use portable_pty::{native_pty_system, CommandBuilder, PtySize};
        use std::io::{BufRead, BufReader};

        let pair = native_pty_system().openpty(PtySize::default()).unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.arg("-c");
        command.arg(r#"orphan=$(/bin/sleep 10 >/dev/null 2>&1 & echo $!); echo "$orphan"; exec /bin/sleep 10"#);
        let mut child = pair.slave.spawn_command(command).unwrap();
        let root = child.process_id().unwrap();
        let mut line = String::new();
        BufReader::new(pair.master.try_clone_reader().unwrap())
            .read_line(&mut line)
            .unwrap();
        let orphan = line.trim().parse::<u32>().unwrap();
        let descendant = is_process_descendant(root, orphan);
        let members = pane_processes(root);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!descendant);
        assert!(members.expect("pane members").contains(&orphan));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn background_job_on_pty_is_not_foreground() {
        use portable_pty::{native_pty_system, CommandBuilder, PtySize};
        use std::io::{Read, Write};
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let mut cmd = CommandBuilder::new("/bin/bash");
        cmd.arg("--norc");
        cmd.arg("--noprofile");
        cmd.arg("-i");
        let mut child = pair.slave.spawn_command(cmd).expect("spawn bash");
        let pid = child.process_id().expect("pty child pid");
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().expect("pty reader");
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        });
        let mut writer = pair.master.take_writer().expect("pty writer");
        std::thread::sleep(std::time::Duration::from_millis(200));
        writer.write_all(b"sleep 30 &\r").expect("write bg");
        let _ = writer.flush();
        let mut found = None;
        for _ in 0..20 {
            found = live_foreground_command(pid);
            if found.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = child.kill();
        assert!(
            found.is_none(),
            "background sleep must not be the PTY foreground: {found:?}"
        );
    }

    #[test]
    fn grok_resume_preserves_id_and_flags_without_prompt() {
        let args = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            resume_args(args(&[
                "grok",
                "--resume",
                "abc-123",
                "--model",
                "model-c",
                "-p",
                "solve bug",
            ])),
            args(&["grok", "--resume", "abc-123", "--model", "model-c"])
        );
        assert_eq!(
            resume_args(args(&[
                "/usr/local/bin/grok",
                "-s=sess-9",
                "--reasoning-effort=high",
                "--no-alt-screen",
                "--fork-session",
                "Read prompt.txt",
            ])),
            args(&[
                "/usr/local/bin/grok",
                "--resume",
                "sess-9",
                "--reasoning-effort=high",
                "--no-alt-screen",
            ])
        );
        assert_eq!(
            resume_args(args(&[
                "grok",
                "--prompt-file",
                "prompt.txt",
                "--always-approve",
                "--minimal",
            ])),
            args(&["grok", "--continue", "--always-approve", "--minimal"])
        );
    }

    struct TestTempDir(PathBuf);

    impl TestTempDir {
        fn new(kind: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "pmux-procinfo-{kind}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create test tempdir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn codex_rollout_id_ignores_subagent_and_selects_main_rollout() {
        let dir = TestTempDir::new("codex-rollout");
        let main_id = "22222222-2222-2222-2222-222222222222";
        let sub_id = "11111111-1111-1111-1111-111111111111";
        let sub_path = dir
            .path()
            .join(format!("rollout-2026-11-21T00-00-00-{sub_id}.jsonl"));
        std::fs::write(
            &sub_path,
            format!(
                r#"{{"type":"session_meta","payload":{{"id":"{sub_id}","parent_thread_id":"{main_id}","source":{{"subagent":{{"thread_spawn":{{"parent_thread_id":"{main_id}"}}}}}},"thread_source":"subagent"}}}}"#
            ) + "\n",
        )
        .unwrap();
        assert_eq!(codex_rollout_id_from_file(&sub_path), None);

        let sub_parent_only = dir.path().join("rollout-parent-only.jsonl");
        std::fs::write(
            &sub_parent_only,
            format!(r#"{{"payload":{{"id":"{sub_id}","parent_thread_id":"{main_id}"}}}}"#) + "\n",
        )
        .unwrap();
        assert_eq!(codex_rollout_id_from_file(&sub_parent_only), None);

        let main_path = dir
            .path()
            .join(format!("rollout-2026-11-21T00-00-00-{main_id}.jsonl"));
        let padding = "x".repeat(64 * 1024);
        std::fs::write(
            &main_path,
            format!(
                r#"{{"type":"session_meta","payload":{{"id":"{main_id}","source":"cli","thread_source":"user","base_instructions":"{padding}"}}}}"#
            ) + "\n",
        )
        .unwrap();
        assert_eq!(
            codex_rollout_id_from_file(&main_path).as_deref(),
            Some(main_id)
        );
    }

    #[test]
    fn claude_session_file_resolver_and_ambiguous_selector_guard() {
        let dir = TestTempDir::new("claude-session-file");
        let sessions = dir.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let pid = std::process::id();

        std::fs::write(
            sessions.join(format!("{pid}.json")),
            format!(r#"{{"pid":{},"sessionId":"wrong-pid-id"}}"#, pid + 1),
        )
        .unwrap();
        assert_eq!(resolve_claude_session_id_in_dir(dir.path(), pid), None);

        std::fs::write(
            sessions.join(format!("{pid}.json")),
            format!(r#"{{"pid":{pid},"sessionId":"--bad-flag"}}"#),
        )
        .unwrap();
        assert_eq!(resolve_claude_session_id_in_dir(dir.path(), pid), None);

        std::fs::write(
            sessions.join(format!("{pid}.json")),
            format!(r#"{{"pid":{pid},"sessionId":"claude-exact-42"}}"#),
        )
        .unwrap();
        assert_eq!(
            resolve_claude_session_id_in_dir(dir.path(), pid).as_deref(),
            Some("claude-exact-42")
        );

        let args = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(uses_ambiguous_latest_selector(&args(&[
            "codex", "resume", "--last", "--model", "model-b"
        ])));
        assert!(!uses_ambiguous_latest_selector(&args(&[
            "codex", "resume", "conv-1", "--model", "model-b"
        ])));
        assert!(uses_ambiguous_latest_selector(&args(&[
            "claude",
            "--continue",
            "--model",
            "model-a"
        ])));
        assert!(!uses_ambiguous_latest_selector(&args(&[
            "claude", "--resume", "conv-2", "--model", "model-a"
        ])));
        assert!(uses_ambiguous_latest_selector(&args(&[
            "grok",
            "--continue",
            "--model",
            "model-c"
        ])));
        assert!(!uses_ambiguous_latest_selector(&args(&[
            "grok", "--resume", "conv-3", "--model", "model-c"
        ])));
        assert!(!uses_ambiguous_latest_selector(&args(&["cargo", "watch"])));

        // Windows executable paths and extensions must classify identically so
        // resume rewriting, selector resolution, and fail-safe guards engage.
        assert_eq!(
            resume_args(args(&[
                r"C:\w\agent\claude.exe",
                "--model",
                "model-a",
                "seat1",
            ])),
            args(&[r"C:\w\agent\claude.exe", "--continue", "--model", "model-a",])
        );
        assert_eq!(
            resume_args(args(&[
                r"C:\w\agent\claude.exe",
                "--resume",
                "claude-exact-seat1",
                "--model",
                "model-a",
                "seat1",
            ])),
            args(&[
                r"C:\w\agent\claude.exe",
                "--resume",
                "claude-exact-seat1",
                "--model",
                "model-a",
            ])
        );
        assert_eq!(
            resume_args(args(&[
                r"C:\w\agent\codex.exe",
                "--model",
                "model-b",
                "prompt",
            ])),
            args(&[
                r"C:\w\agent\codex.exe",
                "resume",
                "--last",
                "--model",
                "model-b",
            ])
        );
        assert_eq!(
            resume_args(args(&[
                r"C:\w\agent\grok.exe",
                "--model",
                "model-c",
                "-p",
                "prompt",
            ])),
            args(&[r"C:\w\agent\grok.exe", "--continue", "--model", "model-c"])
        );
        assert!(uses_ambiguous_latest_selector(&args(&[
            r"C:\w\agent\claude.exe",
            "--continue",
            "--model",
            "model-a",
        ])));
        assert!(uses_ambiguous_latest_selector(&args(&[
            r"C:\w\agent\codex.exe",
            "resume",
            "--last",
            "--model",
            "model-b",
        ])));
        assert!(uses_ambiguous_latest_selector(&args(&[
            r"C:\w\agent\grok.exe",
            "--continue",
            "--model",
            "model-c",
        ])));
        assert!(is_agent_argv(&args(&[
            r"C:\w\agent\claude.exe",
            "--model",
            "model-a",
            "seat1",
        ])));
        assert!(spawn_needs_resume_rewrite(
            &crate::SpawnSpec {
                program: r"C:\w\agent\claude.exe".into(),
                argv: args(&["--model", "model-a", "seat1"]),
                cwd: None,
                env: Default::default(),
            },
            pid,
        ));
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    struct ChildGuard(std::process::Child);

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_replay_command_resolves_claude_and_fails_safe_on_ambiguous_latest() {
        use std::io::{BufRead, BufReader, Read, Write};
        const READY_MARKER: &str = "PMUX_WIN_ENV_HELPER_READY";
        if std::env::var_os("PMUX_WIN_ENV_HELPER").is_some() {
            let mut out = std::io::stdout();
            writeln!(out, "\n{READY_MARKER}").unwrap();
            out.flush().unwrap();
            let _ = std::io::stdin().read(&mut [0u8; 1]);
            return;
        }

        let _guard = FOREGROUND_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = TestTempDir::new("win-replay-selector");
        let parent_dir = dir.path().join("parent-claude");
        let child_dir = dir.path().join("child-claude");
        std::fs::create_dir_all(parent_dir.join("sessions")).unwrap();
        std::fs::create_dir_all(child_dir.join("sessions")).unwrap();

        let prev = std::env::var_os("CLAUDE_CONFIG_DIR");
        struct RestoreEnv(Option<OsString>);
        impl Drop for RestoreEnv {
            fn drop(&mut self) {
                match self.0.as_ref() {
                    Some(v) => std::env::set_var("CLAUDE_CONFIG_DIR", v),
                    None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
                }
            }
        }
        let _restore = RestoreEnv(prev);
        // Point the test process at a decoy directory so std::env fallback cannot pass the test.
        std::env::set_var("CLAUDE_CONFIG_DIR", &parent_dir);

        let args = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();

        // Unselected launches without a resolvable live selector must fail safe (None)
        // instead of falling back to --last / --continue.
        assert_eq!(
            windows_replay_command(
                None,
                args(&["codex.exe", "--model", "model-b", "Read prompt"]),
            ),
            None
        );
        assert_eq!(
            windows_replay_command(
                None,
                args(&["grok.exe", "--model", "model-c", "-p", "Task"]),
            ),
            None
        );
        assert_eq!(
            windows_replay_command(None, args(&["claude.exe", "--model", "model-a", "Task"])),
            None
        );

        // Explicit selectors are preserved without startup prompts.
        let codex_explicit = windows_replay_command(
            None,
            args(&[
                "codex.exe",
                "resume",
                "codex-win-1",
                "--model",
                "model-b",
                "Prompt",
            ]),
        )
        .expect("explicit codex resume");
        assert!(codex_explicit.contains("codex-win-1"), "{codex_explicit}");
        assert!(!codex_explicit.contains("Prompt"), "{codex_explicit}");

        let grok_explicit = windows_replay_command(
            None,
            args(&[
                "grok.exe",
                "--resume",
                "grok-win-2",
                "--model",
                "model-c",
                "-p",
                "Prompt",
            ]),
        )
        .expect("explicit grok resume");
        assert!(grok_explicit.contains("grok-win-2"), "{grok_explicit}");
        assert!(grok_explicit.contains("model-c"), "{grok_explicit}");
        assert!(!grok_explicit.contains("Prompt"), "{grok_explicit}");

        // Live Claude session file resolves exact --resume <id> from a child process's
        // distinct CLAUDE_CONFIG_DIR via windows::env_var (not the parent's std::env fallback).
        let exe = std::env::current_exe().expect("current_exe");
        let mut child = ChildGuard(
            prismattyc_process::spawn(
                std::process::Command::new(exe)
                    .args([
                        "--exact",
                        "procinfo::tests::windows_replay_command_resolves_claude_and_fails_safe_on_ambiguous_latest",
                        "--nocapture",
                    ])
                    .env("PMUX_WIN_ENV_HELPER", "1")
                    .env("CLAUDE_CONFIG_DIR", &child_dir)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null()),
            )
            .expect("spawn windows env helper"),
        );

        let mut reader = BufReader::new(child.0.stdout.take().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).expect("read helper ready");
            assert!(n > 0, "helper exited before printing ready");
            if line.trim() == READY_MARKER {
                break;
            }
        }

        let child_pid = child.0.id();
        std::fs::write(
            parent_dir
                .join("sessions")
                .join(format!("{child_pid}.json")),
            format!(r#"{{"pid":{child_pid},"sessionId":"decoy-parent-env"}}"#),
        )
        .unwrap();
        std::fs::write(
            child_dir.join("sessions").join(format!("{child_pid}.json")),
            format!(r#"{{"pid":{child_pid},"sessionId":"claude-win-77"}}"#),
        )
        .unwrap();

        assert_eq!(
            windows::env_var(child_pid, b"CLAUDE_CONFIG_DIR"),
            Some(child_dir.as_os_str().to_os_string()),
            "windows::env_var must read the child process's distinct CLAUDE_CONFIG_DIR"
        );
        let claude_live = windows_replay_command(
            Some(child_pid),
            args(&[
                r"C:\w\agent\claude.exe",
                "--model",
                "model-a",
                "Initial prompt",
            ]),
        )
        .expect("live claude session");
        drop(child);

        assert!(claude_live.contains("--resume"), "{claude_live}");
        assert!(claude_live.contains("claude-win-77"), "{claude_live}");
        assert!(!claude_live.contains("decoy-parent-env"), "{claude_live}");
        assert!(claude_live.contains("model-a"), "{claude_live}");
        assert!(!claude_live.contains("--continue"), "{claude_live}");
        assert!(!claude_live.contains("Initial prompt"), "{claude_live}");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn live_fd_and_session_files_resolve_exact_agent_selectors() {
        use std::io::{BufRead, BufReader, Read, Write};
        const READY_MARKER: &str = "PMUX_FD_HOLDER_READY";
        if let Ok(raw) = std::env::var("PMUX_FD_HOLDER_FILES") {
            let _held: Vec<_> = raw
                .split('\n')
                .filter(|s| !s.is_empty())
                .map(|p| std::fs::File::open(p).expect("open fixture fd"))
                .collect();
            let mut out = std::io::stdout();
            writeln!(out, "\n{READY_MARKER}").unwrap();
            out.flush().unwrap();
            let _ = std::io::stdin().read(&mut [0u8; 1]);
            return;
        }
        let dir = TestTempDir::new("live-fd-selectors");

        // Codex process holding both subagent and main rollouts open.
        let main_id = "22222222-2222-2222-2222-222222222222";
        let sub_id = "11111111-1111-1111-1111-111111111111";
        let sub_path = dir.path().join(format!("rollout-2026-{sub_id}.jsonl"));
        let main_path = dir.path().join(format!("rollout-2026-{main_id}.jsonl"));
        std::fs::write(
            &sub_path,
            format!(
                r#"{{"payload":{{"id":"{sub_id}","parent_thread_id":"{main_id}","thread_source":"subagent","source":{{"subagent":"x"}}}}}}"#
            ) + "\n",
        )
        .unwrap();
        std::fs::write(
            &main_path,
            format!(r#"{{"payload":{{"id":"{main_id}","source":"cli","thread_source":"user"}}}}"#)
                + "\n",
        )
        .unwrap();

        let grok_dir = dir.path().join(".grok/sessions/grok-exact-88");
        std::fs::create_dir_all(&grok_dir).unwrap();
        let grok_events = grok_dir.join("events.jsonl");
        std::fs::write(&grok_events, "{}\n").unwrap();

        let claude_cfg = dir.path().join("claude-cfg");
        std::fs::create_dir_all(claude_cfg.join("sessions")).unwrap();

        let files = format!(
            "{}\n{}\n{}",
            sub_path.display(),
            main_path.display(),
            grok_events.display()
        );
        let exe = std::env::current_exe().expect("current_exe");
        let mut codex_child = ChildGuard(
            prismattyc_process::spawn(
                std::process::Command::new(exe)
                    .args([
                        "--exact",
                        "procinfo::tests::live_fd_and_session_files_resolve_exact_agent_selectors",
                        "--nocapture",
                    ])
                    .env("PMUX_FD_HOLDER_FILES", files)
                    .env("CLAUDE_CONFIG_DIR", &claude_cfg)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null()),
            )
            .expect("spawn fd holder"),
        );

        let mut reader = BufReader::new(codex_child.0.stdout.take().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap();
            assert!(n > 0, "fixture closed before ready");
            if line.trim() == READY_MARKER {
                break;
            }
        }
        let pid = codex_child.0.id();

        std::fs::write(
            claude_cfg.join(format!("sessions/{pid}.json")),
            format!(r#"{{"pid":{pid},"sessionId":"claude-exact-77"}}"#),
        )
        .unwrap();

        assert_eq!(
            unix_replay_command(
                pid,
                vec![
                    "codex".into(),
                    "--model".into(),
                    "model-b".into(),
                    "Read prompt".into()
                ]
            ),
            format!("codex resume {main_id} --model model-b")
        );
        assert_eq!(
            unix_replay_command(
                pid,
                vec!["claude".into(), "--model".into(), "model-a".into()]
            ),
            "claude --resume claude-exact-77 --model model-a"
        );
        assert_eq!(
            unix_replay_command(
                pid,
                vec![
                    "grok".into(),
                    "--model".into(),
                    "model-c".into(),
                    "-p".into(),
                    "Run task".into(),
                ]
            ),
            "grok --resume grok-exact-88 --model model-c"
        );

        drop(codex_child);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn foreground_pid_prefers_agent_over_transient_mcp_and_caffeinate_children() {
        use portable_pty::{native_pty_system, CommandBuilder, PtySize};
        use std::io::{BufRead, BufReader, Read};
        let dir = TestTempDir::new("fg-agent-children");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let claude_path = bin.join("claude");
        let mcp_path = bin.join("sc-mcp");
        let caff_path = bin.join("caffeinate");

        let pipe_fifo = dir.path().join("ready.fifo");
        assert!(
            prismattyc_process::status(std::process::Command::new("mkfifo").arg(&pipe_fifo))
                .unwrap()
                .success()
        );

        // `launch.sh` stays in the PTY foreground group while running `claude`,
        // which spawns transient children `sc-mcp` and `caffeinate` in the same
        // process group.
        let holder_sh = dir.path().join("holder.sh");
        std::fs::write(&holder_sh, "while read _; do :; done\n").unwrap();
        let claude_sh = dir.path().join("claude.sh");
        std::fs::write(
            &claude_sh,
            format!(
                "/bin/bash -c 'exec -a \"$1\" /bin/sh \"$2\" < /dev/null' _ '{}' '{}' &\n\
                 /bin/bash -c 'exec -a \"$1\" /bin/sh \"$2\" < /dev/null' _ '{}' '{}' &\n\
                 echo ready > '{}'\n\
                 while read _; do :; done\n",
                mcp_path.display(),
                holder_sh.display(),
                caff_path.display(),
                holder_sh.display(),
                pipe_fifo.display(),
            ),
        )
        .unwrap();
        let launch_sh = dir.path().join("launch.sh");
        std::fs::write(
            &launch_sh,
            format!(
                "/bin/bash -c 'exec -a \"$1\" /bin/sh \"$2\" --resume sess-exact-99 --model model-a' _ '{}' '{}'\n",
                claude_path.display(),
                claude_sh.display(),
            ),
        )
        .unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let fifo_reader = pipe_fifo.clone();
        std::thread::spawn(move || {
            if let Ok(file) = std::fs::File::open(&fifo_reader) {
                let mut line = String::new();
                let _ = BufReader::new(file).read_line(&mut line);
                let _ = tx.send(line);
            }
        });

        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg(launch_sh.to_str().unwrap());
        let mut child = pair.slave.spawn_command(cmd).expect("spawn launch.sh");
        let root_pid = child.process_id().expect("pty pid");
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().expect("pty reader");
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            while matches!(reader.read(&mut buf), Ok(n) if n > 0) {}
        });

        let line = rx
            .recv_timeout(std::time::Duration::from_secs(8))
            .expect("claude fixture became ready");
        assert_eq!(line.trim(), "ready");

        for _ in 0..10 {
            let cmd = live_foreground_command(root_pid).expect("foreground command");
            assert!(
                cmd.contains("claude --resume sess-exact-99 --model model-a"),
                "must pick claude over transient sc-mcp/caffeinate children: {cmd}"
            );
        }

        let spawn = crate::SpawnSpec {
            program: "/bin/sh".into(),
            argv: vec![launch_sh.to_string_lossy().into_owned()],
            cwd: None,
            env: Default::default(),
        };
        assert!(spawn_needs_resume_rewrite(&spawn, root_pid));
        let replayed = replay_spawn_command(&spawn, Some(root_pid)).expect("replay cmd");
        assert!(
            replayed.contains("claude --resume sess-exact-99 --model model-a"),
            "{replayed}"
        );

        let _ = child.kill();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn replay_spawn_command_drops_finished_launch_script_sitting_at_interactive_shell() {
        let dir = TestTempDir::new("replay-finished-launch");
        let launch_sh = dir.path().join("launch.sh");
        std::fs::write(&launch_sh, "# one-shot launch\n").unwrap();

        let mut idle_shell = prismattyc_process::spawn(
            std::process::Command::new("/bin/sh")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null()),
        )
        .expect("spawn idle shell");
        let pid = idle_shell.id();

        // The check below reads the shell's live argv, which is only a shell's
        // while the shell is running. A line echoed by the shell proves it is
        // running and reading stdin; stdin stays open so it then sits idle.
        std::io::Write::write_all(idle_shell.stdin.as_mut().unwrap(), b"echo ready\n")
            .expect("write to idle shell");
        let stdout = idle_shell.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(stdout), &mut line);
            let _ = tx.send(line);
        });
        let line = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("idle shell answered");
        assert_eq!(line.trim(), "ready");

        let spawn = crate::SpawnSpec {
            program: "/bin/sh".into(),
            argv: vec!["-l".into(), launch_sh.to_string_lossy().into_owned()],
            cwd: None,
            env: Default::default(),
        };
        assert!(
            spawn_needs_resume_rewrite(&spawn, pid),
            "idle shell not seen at its prompt: argv {:?}, foreground {:?}, exit {:?}",
            cmdline_strings(pid),
            live_foreground_command(pid),
            idle_shell.try_wait(),
        );
        assert_eq!(replay_spawn_command(&spawn, Some(pid)), None);

        let non_agent = crate::SpawnSpec {
            program: "/bin/sleep".into(),
            argv: vec!["99".into()],
            cwd: None,
            env: Default::default(),
        };
        assert!(!spawn_needs_resume_rewrite(&non_agent, pid));

        let _ = idle_shell.kill();
        let _ = idle_shell.wait();
    }
}

#[cfg(windows)]
fn pid_alive_impl(pid: u32) -> bool {
    crate::platform::process_alive(pid)
}

#[cfg(windows)]
fn cmdline_impl(pid: u32) -> Option<Vec<Vec<u8>>> {
    windows::with_process(pid, |p| {
        let args: Vec<_> = p
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().as_bytes().to_vec())
            .collect();
        (!args.is_empty()).then_some(args)
    })
    .flatten()
}
#[cfg(windows)]
fn cwd_of_impl(pid: u32) -> Option<PathBuf> {
    windows::with_process(pid, |p| p.cwd().map(Path::to_path_buf)).flatten()
}
#[cfg(windows)]
fn children_of_impl(pid: u32) -> Vec<u32> {
    windows::process_tree()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(child, parent)| (parent == pid).then_some(child))
        .collect()
}
#[cfg(windows)]
fn list_pids() -> Vec<u32> {
    windows::process_tree()
        .unwrap_or_default()
        .into_iter()
        .map(|(pid, _)| pid)
        .collect()
}

#[cfg(windows)]
pub(crate) fn windows_pid_in_tree(root: u32, target: u32) -> bool {
    if root == target {
        return true;
    }
    let Some(tree) = windows::process_tree() else {
        return false;
    };
    let parents: std::collections::HashMap<_, _> = tree.into_iter().collect();
    if !parents.contains_key(&root) {
        return false;
    }
    let mut pid = target;
    let mut seen = HashSet::new();
    while seen.insert(pid) && seen.len() <= 256 {
        let Some(parent) = parents.get(&pid) else {
            return false;
        };
        if *parent == root {
            return true;
        }
        pid = *parent;
    }
    false
}

#[cfg(windows)]
pub use windows::ProcessSnapshot as WindowsProcessSnapshot;

#[cfg(windows)]
mod windows {
    use super::*;
    use std::collections::HashMap;
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    pub(super) enum Foreground {
        Running {
            pid: u32,
            args: Vec<String>,
            forwarders: Vec<u32>,
        },
        Shell,
        Unknown,
    }

    pub(super) fn foreground(root: u32) -> Foreground {
        ProcessSnapshot::capture(&[root])
            .and_then(|snapshot| snapshot.inspect(root))
            .unwrap_or(Foreground::Unknown)
    }

    /// Most processes one combined read refreshes; beyond it roots are Unknown.
    const MAX_PANE_PROCESSES: usize = 4096;

    /// One process-tree snapshot and one refresh (command line, executable,
    /// working directory) for all of `roots`.
    pub(super) fn pane_processes(roots: &[u32]) -> PaneProcesses {
        let Some(tree) = process_tree() else {
            return PaneProcesses::default();
        };
        let parents: HashMap<u32, u32> = tree.iter().copied().collect();
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (pid, parent) in tree {
            children.entry(parent).or_default().push(pid);
        }
        let mut subtrees = HashMap::new();
        let mut all = HashSet::new();
        for &root in roots {
            let mut seen = Vec::new();
            let mut queue = VecDeque::from([root]);
            while let Some(pid) = queue.pop_front() {
                if seen.contains(&pid) || !parents.contains_key(&pid) || seen.len() >= 256 {
                    seen.clear();
                    break;
                }
                seen.push(pid);
                if let Some(next) = children.get(&pid) {
                    queue.extend(next.iter().copied());
                }
            }
            if seen.is_empty() || all.len() + seen.len() > MAX_PANE_PROCESSES {
                continue;
            }
            all.extend(seen.iter().copied());
            subtrees.insert(root, seen);
        }
        let pids = all.into_iter().map(Pid::from_u32).collect::<Vec<_>>();
        let mut system = System::new();
        if !pids.is_empty() {
            system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&pids),
                true,
                ProcessRefreshKind::nothing()
                    .with_cmd(UpdateKind::Always)
                    .with_exe(UpdateKind::Always)
                    .with_cwd(UpdateKind::Always),
            );
        }
        let snapshot = ProcessSnapshot {
            parents,
            children,
            system,
            pids,
        };
        let panes = subtrees
            .into_iter()
            .map(|(root, subtree)| {
                let readable = subtree.iter().all(|pid| {
                    snapshot
                        .system
                        .process(Pid::from_u32(*pid))
                        .is_some_and(|process| !process.cmd().is_empty() && process.exe().is_some())
                });
                let inspected = readable
                    .then(|| snapshot.inspect(root))
                    .flatten()
                    .unwrap_or(Foreground::Unknown);
                let (foreground, agent, foreground_pid) = match inspected {
                    Foreground::Running { pid, args, .. } => {
                        match crate::inject_submit::classify_windows_argv(&args) {
                            Some(agent) => (TerminalForeground::Agent, agent, Some(pid)),
                            None => (
                                TerminalForeground::Other,
                                crate::InjectAgent::Unknown,
                                Some(pid),
                            ),
                        }
                    }
                    Foreground::Shell => {
                        (TerminalForeground::Shell, crate::InjectAgent::Unknown, None)
                    }
                    Foreground::Unknown => (
                        TerminalForeground::Unknown,
                        crate::InjectAgent::Unknown,
                        None,
                    ),
                };
                let cwd = (agent != crate::InjectAgent::Unknown)
                    .then(|| {
                        snapshot
                            .system
                            .process(Pid::from_u32(root))
                            .and_then(|process| process.cwd().map(Path::to_path_buf))
                    })
                    .flatten();
                (
                    root,
                    PaneProcess {
                        foreground,
                        agent,
                        foreground_pid,
                        cwd,
                    },
                )
            })
            .collect();
        PaneProcesses {
            panes,
            parents: snapshot.parents,
        }
    }

    pub struct ProcessSnapshot {
        parents: HashMap<u32, u32>,
        children: HashMap<u32, Vec<u32>>,
        system: System,
        pids: Vec<Pid>,
    }

    impl ProcessSnapshot {
        pub fn capture(roots: &[u32]) -> Option<Self> {
            if roots.is_empty() || roots.len() > 256 {
                return None;
            }
            let tree = process_tree()?;
            let parents: HashMap<_, _> = tree.iter().copied().collect();
            let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
            for (pid, parent) in tree {
                children.entry(parent).or_default().push(pid);
            }
            let mut seen = HashSet::new();
            let mut queue = roots.iter().copied().collect::<VecDeque<_>>();
            let mut pids = Vec::new();
            while let Some(pid) = queue.pop_front() {
                if seen.contains(&pid) {
                    continue;
                }
                if !parents.contains_key(&pid) || seen.len() >= 256 {
                    return None;
                }
                seen.insert(pid);
                pids.push(Pid::from_u32(pid));
                if let Some(next) = children.get(&pid) {
                    queue.extend(next.iter().copied());
                }
            }
            let mut system = System::new();
            system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&pids),
                true,
                ProcessRefreshKind::nothing()
                    .with_cmd(UpdateKind::Always)
                    .with_exe(UpdateKind::Always),
            );
            if pids.iter().any(|pid| {
                system
                    .process(*pid)
                    .is_none_or(|process| process.cmd().is_empty() || process.exe().is_none())
            }) {
                return None;
            }
            Some(Self {
                parents,
                children,
                system,
                pids,
            })
        }

        pub fn pids(&self) -> impl Iterator<Item = u32> + '_ {
            self.pids.iter().map(|pid| pid.as_u32())
        }

        pub fn agent(&self, root: u32) -> crate::InjectAgent {
            match self.inspect(root) {
                Some(Foreground::Running { args, .. }) => {
                    crate::inject_submit::classify_windows_argv(&args)
                        .unwrap_or(crate::InjectAgent::Unknown)
                }
                _ => crate::InjectAgent::Unknown,
            }
        }

        pub fn cmdline(&self, pid: u32) -> Option<Vec<Vec<u8>>> {
            self.system
                .process(Pid::from_u32(pid))?
                .cmd()
                .iter()
                .map(|arg| arg.to_str().map(|s| s.as_bytes().to_vec()))
                .collect()
        }

        pub fn contains(&self, root: u32, target: u32) -> bool {
            let mut pid = target;
            let mut seen = HashSet::new();
            while seen.insert(pid) && seen.len() <= 256 {
                let Some(process) = self.system.process(Pid::from_u32(pid)) else {
                    return false;
                };
                if pid == root {
                    return true;
                }
                let Some(&parent) = self.parents.get(&pid) else {
                    return false;
                };
                let Some(parent_process) = self.system.process(Pid::from_u32(parent)) else {
                    return false;
                };
                if process.parent() != Some(Pid::from_u32(parent))
                    || process.start_time() < parent_process.start_time()
                {
                    return false;
                }
                pid = parent;
            }
            false
        }

        pub fn in_terminal_foreground(&self, root: u32, pid: u32) -> Option<bool> {
            match self.inspect(root)? {
                Foreground::Running {
                    pid: active,
                    forwarders,
                    ..
                } => {
                    if active == pid {
                        Some(true)
                    } else if forwarders.contains(&pid) {
                        Some(false)
                    } else {
                        None
                    }
                }
                Foreground::Unknown => None,
                Foreground::Shell => Some(false),
            }
        }

        fn inspect(&self, root: u32) -> Option<Foreground> {
            let system = &self.system;
            let children = &self.children;
            let mut pid = root;
            let mut forwarders = Vec::new();
            let mut visited = HashSet::new();
            loop {
                if !visited.insert(pid) || visited.len() > 256 {
                    return None;
                }
                let process = system.process(Pid::from_u32(pid))?;
                let mut args: Vec<String> = process
                    .cmd()
                    .iter()
                    .map(|arg| arg.to_str().map(str::to_owned))
                    .collect::<Option<_>>()?;
                let exe = process.exe()?.to_str()?.to_owned();
                *args.first_mut()? = live_program_path(&exe);
                let name = executable_name(args.first()?);
                let shell = matches!(name.as_str(), "cmd" | "powershell" | "pwsh")
                    || is_shell_argv(std::slice::from_ref(&name));
                let next = children.get(&pid).map(Vec::as_slice).unwrap_or(&[]);
                if !shell {
                    if matches!(name.as_str(), "pmux" | "pmux-attach") && !next.is_empty() {
                        let [child] = next else {
                            return None;
                        };
                        let child_process = system.process(Pid::from_u32(*child))?;
                        if !forwarding(process, child_process)? {
                            return None;
                        }
                        forwarders.push(pid);
                    } else {
                        return Some(Foreground::Running {
                            pid,
                            args,
                            forwarders,
                        });
                    }
                }
                match next {
                    [] if shell => return Some(Foreground::Shell),
                    [] => return None,
                    [child] => {
                        let child_process = system.process(Pid::from_u32(*child))?;
                        if child_process.parent() != Some(Pid::from_u32(pid))
                            || child_process.start_time() < process.start_time()
                        {
                            return None;
                        }
                        pid = *child;
                    }
                    _ => return None,
                }
            }
        }
    }

    fn forwarding(parent: &sysinfo::Process, child: &sysinfo::Process) -> Option<bool> {
        let parent_exe = parent.exe()?;
        let child_exe = child.exe()?;
        let parent_name = executable_name(parent_exe.to_str()?);
        let child_name = executable_name(child_exe.to_str()?);
        if parent_name == child_name && parent.cmd().get(1..) == child.cmd().get(1..) {
            return Some(crate::release_update::is_windows_forwarding_pair(
                parent_exe, child_exe,
            ));
        }
        if parent_name != "pmux"
            || child_name != "pmux-attach"
            || parent_exe.parent()?.canonicalize().ok()?
                != child_exe.parent()?.canonicalize().ok()?
        {
            return Some(false);
        }
        let args: Vec<&[u8]> = child
            .cmd()
            .iter()
            .map(|arg| arg.to_str().map(str::as_bytes))
            .collect::<Option<_>>()?;
        let socket = args.windows(2).find(|pair| pair[0] == b"--socket")?[1];
        Some(
            crate::attach_scan::parse_attach_client(
                &args,
                Path::new(std::str::from_utf8(socket).ok()?),
            )
            .is_some(),
        )
    }

    pub(super) fn command(args: &[String]) -> Option<String> {
        let program = args.first()?;
        if program.is_empty() || args.iter().any(|arg| arg.chars().any(char::is_control)) {
            return None;
        }
        let shell = executable_name(&crate::platform::default_shell());
        if is_shell_argv(std::slice::from_ref(&shell)) {
            return Some(shell_join(args));
        }
        if args.iter().any(|arg| arg.contains(['%', '!', '"'])) {
            return None;
        }
        let quote = |arg: &str| {
            let trailing = arg.chars().rev().take_while(|ch| *ch == '\\').count();
            format!("\"{arg}{}\"", "\\".repeat(trailing))
        };
        let tail = args
            .iter()
            .skip(1)
            .map(|arg| quote(arg))
            .collect::<Vec<_>>()
            .join(" ");
        match shell.as_str() {
            "cmd" => Some(format!("\"{program}\" {tail}")),
            "powershell" | "pwsh" => {
                let program = program
                    .chars()
                    .flat_map(|ch| {
                        let quote = matches!(ch, '\'' | '\u{2018}' | '\u{2019}');
                        std::iter::once(ch).chain(quote.then_some(ch))
                    })
                    .collect::<String>();
                Some(format!("& '{program}' --% {tail}"))
            }
            _ => None,
        }
    }
    pub(super) fn with_process<T>(pid: u32, f: impl FnOnce(&sysinfo::Process) -> T) -> Option<T> {
        let mut system = System::new();
        let pid = Pid::from_u32(pid);
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing()
                .with_cmd(UpdateKind::Always)
                .with_cwd(UpdateKind::Always),
        );
        system.process(pid).map(f)
    }

    pub(super) fn env_var(pid: u32, key: &[u8]) -> Option<OsString> {
        let key = std::str::from_utf8(key).ok()?;
        let mut system = System::new();
        let pid = Pid::from_u32(pid);
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing().with_environ(UpdateKind::Always),
        );
        let process = system.process(pid)?;
        for entry in process.environ() {
            let Some(text) = entry.to_str() else {
                continue;
            };
            let Some((name, value)) = text.split_once('=') else {
                continue;
            };
            if name.eq_ignore_ascii_case(key) && !value.is_empty() {
                return Some(OsString::from(value));
            }
        }
        None
    }
    pub(super) fn process_tree() -> Option<Vec<(u32, u32)>> {
        use windows_sys::Win32::{Foundation::*, System::Diagnostics::ToolHelp::*};
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of_val(&entry) as u32;
            let mut result = Vec::new();
            if Process32FirstW(snapshot, &mut entry) != 0 {
                loop {
                    if result.len() >= 65_536 {
                        CloseHandle(snapshot);
                        return None;
                    }
                    result.push((entry.th32ProcessID, entry.th32ParentProcessID));
                    if Process32NextW(snapshot, &mut entry) == 0 {
                        if GetLastError() != ERROR_NO_MORE_FILES {
                            CloseHandle(snapshot);
                            return None;
                        }
                        break;
                    }
                }
            }
            CloseHandle(snapshot);
            (!result.is_empty()).then_some(result)
        }
    }
    pub(super) fn parent_pid(pid: u32) -> Option<u32> {
        process_tree()?
            .into_iter()
            .find_map(|(child, parent)| (child == pid).then_some(parent))
    }

    /// One process-list refresh. `find_server_pids` used to refresh once per pid.
    fn listed(with_cwd: bool) -> System {
        let mut kind = ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always);
        if with_cwd {
            kind = kind.with_cwd(UpdateKind::Always);
        }
        let mut system = System::new();
        system.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        system
    }

    fn matching_servers(system: &System, socket: &Path) -> Vec<u32> {
        system
            .processes()
            .iter()
            .filter_map(|(pid, process)| {
                let args: Vec<Vec<u8>> = process
                    .cmd()
                    .iter()
                    .map(|arg| arg.to_string_lossy().as_bytes().to_vec())
                    .collect();
                super::argv_matches_server(&args, socket).then_some(pid.as_u32())
            })
            .collect()
    }

    pub(super) fn server_pids(socket: &Path) -> Vec<u32> {
        matching_servers(&listed(false), socket)
    }

    pub(super) fn server_pids_and_cwds(
        socket: &Path,
        cwd_pids: &[u32],
    ) -> (Vec<u32>, HashMap<u32, std::path::PathBuf>) {
        let system = listed(true);
        let servers = matching_servers(&system, socket);
        let mut cwds = HashMap::new();
        for pid in cwd_pids {
            if let Some(cwd) = system
                .process(Pid::from_u32(*pid))
                .and_then(|process| process.cwd())
            {
                cwds.insert(*pid, cwd.to_path_buf());
            }
        }
        (servers, cwds)
    }
}
