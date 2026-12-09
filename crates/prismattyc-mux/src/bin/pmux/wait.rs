//! `pmux wait`: block until pane programs exit and return their status.
//!
//! The client reads the server's event sequence, inspects each pane, then
//! follows the event stream from that sequence, so an exit between the two
//! is replayed rather than missed. A pane whose program already ended
//! answers at once from its retained exit. Nothing here runs in the server.
use super::*;
use prismattyc_mux::{EventFilter, PaneExit, PaneInspection};

const USAGE: &str = "pmux wait PANE [PANE...] [--any|--all] [--timeout DUR] [--json]\n\
  Wait for the programs in the given panes to exit. More than one PANE needs\n\
  --any (return on the first exit) or --all. DUR is a number of seconds, or\n\
  a number with ms, s, m or h. PANE is a pane ID, SESSION:LABEL or a label,\n\
  as for the other PANE arguments.\n\
  Exit status: the program's exit code; 128+N when it was killed by signal N;\n\
  125 when its status is unknown; 124 on timeout; 1 when the pane was closed\n\
  or the server stopped first; 2 for a bad argument or pane.";

/// The kinds that can end a wait. Any other kind is not asked for.
const ENDING_KINDS: [&str; 4] = [
    "child_exited",
    "pane_closed",
    "window_destroyed",
    "session_destroyed",
];

/// How long a wait looks for the server again after losing it. A live
/// update keeps pane IDs and hands each pane's exit to the new server.
const RECONNECT: Duration = Duration::from_secs(30);

/// How long the instance lock may stay free before the server counts as
/// stopped. On Windows the lock is briefly free during a good update.
const LOCK_GAP: Duration = Duration::from_secs(1);

const TIMED_OUT: i32 = 124;
const UNKNOWN: i32 = 125;
const BAD_TARGET: i32 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    One,
    Any,
    All,
}

struct Args {
    /// The addresses as given: pane IDs or labels.
    panes: Vec<String>,
    mode: Mode,
    timeout: Option<Duration>,
    json: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Outcome {
    Exited(PaneExit),
    Closed,
    ServerStopped,
    TimedOut,
}

#[derive(Clone, Debug)]
struct Pane {
    id: u64,
    /// The address this pane was named by on the command line.
    target: String,
    session_id: Option<u64>,
    session_name: Option<String>,
    outcome: Option<Outcome>,
}

pub(super) fn run(paths: &Paths, rest: Vec<String>) -> Result<()> {
    if rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let args = match parse(rest) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("pmux wait: {error:#}\n{USAGE}");
            std::process::exit(BAD_TARGET);
        }
    };
    let deadline = args.timeout.map(|timeout| Instant::now() + timeout);
    let ids = match pane_ids(paths, &args.panes)? {
        Ok(ids) => ids,
        Err(error) => {
            eprintln!("pmux wait: {error:#}");
            std::process::exit(BAD_TARGET);
        }
    };
    let mut panes: Vec<Pane> = ids
        .into_iter()
        .zip(args.panes)
        .map(|(id, target)| Pane {
            id,
            target,
            session_id: None,
            session_name: None,
            outcome: None,
        })
        .collect();
    let mut inspected = false;
    loop {
        match follow(paths, &mut panes, args.mode, deadline, &mut inspected)? {
            Followed::Decided => break,
            Followed::BadTarget(error) => {
                eprintln!("pmux wait: {error:#}");
                std::process::exit(BAD_TARGET);
            }
            Followed::TimedOut => {
                settle(&mut panes, &Outcome::TimedOut);
                break;
            }
            // Before the first look there is nothing to wait for yet.
            Followed::Lost(error) if !inspected => return Err(error),
            Followed::Lost(_) => {
                if !reconnect(paths, deadline) {
                    let outcome = if deadline.is_some_and(|d| Instant::now() >= d) {
                        Outcome::TimedOut
                    } else {
                        Outcome::ServerStopped
                    };
                    settle(&mut panes, &outcome);
                    break;
                }
            }
        }
    }
    let status = report(&panes, args.mode, args.json)?;
    std::process::exit(status);
}

fn parse(rest: Vec<String>) -> Result<Args> {
    let (json, rest) = split_json_flag(rest);
    let mut panes = Vec::new();
    let mut any = false;
    let mut all = false;
    let mut timeout = None;
    let mut args = rest.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--any" => any = true,
            "--all" => all = true,
            "--timeout" => {
                let value = args.next().context("--timeout needs a duration")?;
                timeout = Some(parse_duration(&value)?);
            }
            other if other.starts_with('-') => bail!("unexpected argument {other}"),
            // All digits is a pane ID; anything else is a label address.
            other if other.bytes().all(|b| b.is_ascii_digit()) => {
                other
                    .parse::<u64>()
                    .ok()
                    .filter(|&id| id != 0)
                    .with_context(|| format!("{other:?} is not a pane ID"))?;
                panes.push(arg);
            }
            _ => panes.push(arg),
        }
    }
    let mode = match (any, all, panes.len()) {
        (true, true, _) => bail!("--any and --all cannot be combined"),
        (_, _, 0) => bail!("name at least one pane"),
        (true, false, _) => Mode::Any,
        (false, true, _) => Mode::All,
        (false, false, 1) => Mode::One,
        (false, false, _) => bail!("more than one pane needs --any or --all"),
    };
    Ok(Args {
        panes,
        mode,
        timeout,
        json,
    })
}

/// The pane ID for each address. Only a label needs the server's tree, so a
/// wait on pane IDs makes no extra request. The outer error is the link; the
/// inner one is an address that names no single pane.
fn pane_ids(paths: &Paths, targets: &[String]) -> Result<Result<Vec<u64>>> {
    let numbered: Option<Vec<u64>> = targets.iter().map(|t| t.parse().ok()).collect();
    if let Some(ids) = numbered {
        return Ok(Ok(ids));
    }
    let mut client = Client::connect(&paths.socket)?;
    let snapshot = take_snapshot(&mut client)?;
    Ok(targets
        .iter()
        .map(|target| match target.parse::<u64>() {
            // A missing pane ID is reported by the first look, as before.
            Ok(id) => Ok(id),
            Err(_) => resolve_pane_target(&snapshot, target),
        })
        .collect())
}

fn parse_duration(value: &str) -> Result<Duration> {
    let split = value
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(split);
    let number: f64 = number
        .parse()
        .ok()
        .filter(|n: &f64| n.is_finite() && *n >= 0.0)
        .with_context(|| format!("{value:?} is not a duration"))?;
    let seconds = match unit {
        "" | "s" => number,
        "ms" => number / 1000.0,
        "m" => number * 60.0,
        "h" => number * 3600.0,
        _ => bail!("{value:?} is not a duration (use ms, s, m or h)"),
    };
    Duration::try_from_secs_f64(seconds).with_context(|| format!("{value:?} is too long"))
}

enum Followed {
    /// Every pane the mode needs has an outcome.
    Decided,
    /// A pane named on the command line does not exist.
    BadTarget(anyhow::Error),
    TimedOut,
    /// The connection failed or the server went away.
    Lost(anyhow::Error),
}

/// A failure that is not the server's answer: the link, not the request.
/// Retrying a request the server refused would never end.
fn lost(error: anyhow::Error) -> Result<Followed> {
    if error
        .downcast_ref::<prismattyc_mux::ControlError>()
        .is_some()
    {
        Err(error)
    } else {
        Ok(Followed::Lost(error))
    }
}

/// Look at every undecided pane, then follow the event stream until the
/// mode is satisfied, the deadline passes or the connection is lost.
fn follow(
    paths: &Paths,
    panes: &mut [Pane],
    mode: Mode,
    deadline: Option<Instant>,
    inspected: &mut bool,
) -> Result<Followed> {
    let mut control = match Client::connect(&paths.socket) {
        Ok(client) => client,
        Err(error) => return lost(error),
    };
    // The sequence comes first: anything after it is replayed below.
    let after = match take_snapshot(&mut control) {
        Ok(snapshot) => snapshot.sequence,
        Err(error) => return lost(error),
    };
    match inspect_pending(&mut control, panes, !*inspected) {
        Ok(Some(error)) => return Ok(Followed::BadTarget(error)),
        Ok(None) => *inspected = true,
        Err(error) => return lost(error),
    }
    if decided(panes, mode) {
        return Ok(Followed::Decided);
    }
    let mut stream = match Client::connect(&paths.socket) {
        Ok(client) => client,
        Err(error) => return lost(error),
    };
    let subscribed = stream.send_request(|request_id| ControlRequest::SubscribeEvents {
        version: PROTOCOL_VERSION,
        request_id,
        stream_version: 1,
        after_sequence: Some(after),
        filters: EventFilter {
            kinds: ENDING_KINDS.iter().map(|kind| (*kind).to_owned()).collect(),
            ..EventFilter::default()
        },
        timeout_ms: 0,
    });
    let request = match subscribed {
        Ok(request) => request,
        Err(error) => return lost(error),
    };
    // Tests act on the panes only once the wait follows them. The stream
    // replays from `after`, so anything from here on is seen.
    if cfg!(debug_assertions) && std::env::var_os("PMUX_TEST_WAIT_READY").is_some() {
        eprintln!("pmux wait: following");
    }
    loop {
        let read = match deadline {
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(Followed::TimedOut);
                }
                Some(left)
            }
            None => None,
        };
        stream.reader.get_ref().set_read_timeout(read)?;
        let response = match stream.read_matching(request) {
            Ok(response) => response,
            Err(error) if timed_out(&error) => return Ok(Followed::TimedOut),
            Err(error) => return lost(error),
        };
        let frames = match response.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::EventStream { frames, .. },
            } => frames,
            ControlResponseBody::Error { error } => return Err(error.into()),
            _ => bail!("unexpected event stream response"),
        };
        let mut look_again = false;
        for frame in &frames {
            match frame["kind"].as_str() {
                Some("child_exited") => {
                    let id = frame["pane_id"].as_u64();
                    let exit: Option<PaneExit> = serde_json::from_value(frame.clone()).ok();
                    if let (Some(id), Some(exit)) = (id, exit) {
                        for pane in panes.iter_mut().filter(|p| p.id == id) {
                            pane.outcome.get_or_insert(Outcome::Exited(exit.clone()));
                        }
                    }
                }
                // A close, a lost stretch of history or a move: the pane
                // itself says what became of it.
                Some(_) => look_again = true,
                None => {}
            }
        }
        if look_again {
            if let Err(error) = inspect_pending(&mut control, panes, false) {
                return lost(error);
            }
        }
        if decided(panes, mode) {
            return Ok(Followed::Decided);
        }
    }
}

fn timed_out(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<io::Error>())
        .any(|io| {
            matches!(
                io.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            )
        })
}

/// Inspect every pane still without an outcome. On the first look a missing
/// pane is a bad target; later it was closed while the wait ran.
fn inspect_pending(
    control: &mut Client,
    panes: &mut [Pane],
    first_look: bool,
) -> Result<Option<anyhow::Error>> {
    for pane in panes.iter_mut().filter(|p| p.outcome.is_none()) {
        let id = pane.id;
        match control.request(|request_id| ControlRequest::InspectPane {
            version: PROTOCOL_VERSION,
            request_id,
            pane_id: id,
        }) {
            Ok(ControlResponseData::PaneInspection { pane: inspection }) => {
                note(pane, &inspection);
            }
            Ok(_) => bail!("unexpected pane inspection response"),
            Err(error) if is_stale(&error) => {
                if first_look {
                    return Ok(Some(anyhow::anyhow!("pane {id} does not exist")));
                }
                pane.outcome = Some(Outcome::Closed);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

fn note(pane: &mut Pane, inspection: &PaneInspection) {
    pane.session_id = Some(inspection.session_id);
    pane.session_name = Some(inspection.session_name.clone());
    if !inspection.child_alive {
        let exit = inspection.last_exit.clone().unwrap_or(PaneExit {
            pid: inspection.spawn_pid,
            exit_code: None,
            signal: None,
            exited_at_ms: 0,
        });
        pane.outcome = Some(Outcome::Exited(exit));
    }
}

fn is_stale(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<prismattyc_mux::ControlError>()
        .is_some_and(|e| e.code == prismattyc_mux::ControlErrorCode::StaleId)
}

fn decided(panes: &[Pane], mode: Mode) -> bool {
    match mode {
        Mode::Any => panes.iter().any(|p| p.outcome.is_some()),
        Mode::One | Mode::All => panes.iter().all(|p| p.outcome.is_some()),
    }
}

fn settle(panes: &mut [Pane], outcome: &Outcome) {
    for pane in panes.iter_mut().filter(|p| p.outcome.is_none()) {
        pane.outcome = Some(outcome.clone());
    }
}

/// Wait for a server to answer on the socket again, as after a live update.
/// False once the deadline passes or the instance lock stays free.
fn reconnect(paths: &Paths, deadline: Option<Instant>) -> bool {
    let give_up = Instant::now() + reconnect_window();
    let give_up = deadline.map_or(give_up, |deadline| deadline.min(give_up));
    let mut free_since: Option<Instant> = None;
    loop {
        if Client::connect(&paths.socket)
            .and_then(|mut client| take_snapshot(&mut client))
            .is_ok()
        {
            return true;
        }
        let held = prismattyc_mux::daemon_lock::DaemonLock::is_held(&paths.socket).unwrap_or(true);
        if held {
            free_since = None;
        } else if free_since.get_or_insert_with(Instant::now).elapsed() >= LOCK_GAP {
            return false;
        }
        if Instant::now() >= give_up {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// [`RECONNECT`], or `PMUX_WAIT_RECONNECT_MS` when set.
fn reconnect_window() -> Duration {
    std::env::var("PMUX_WAIT_RECONNECT_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(RECONNECT, Duration::from_millis)
}

/// The shell-style status for one pane, and a note when it needs one.
fn status(outcome: &Outcome) -> (i32, Option<String>) {
    match outcome {
        Outcome::Exited(exit) => match (&exit.signal, exit.exit_code) {
            (Some(signal), _) => match signal_number(signal) {
                Some(number) => (128 + number, None),
                None => (
                    UNKNOWN,
                    Some(format!("ended by a signal pmux cannot number ({signal})")),
                ),
            },
            // Exit codes are reported as the OS gives them; on Windows they
            // use the full 32 bits.
            (None, Some(code)) => (i32::from_ne_bytes(code.to_ne_bytes()), None),
            (None, None) => (UNKNOWN, Some("its exit status is unknown".into())),
        },
        Outcome::Closed => (
            1,
            Some("the pane was closed before its program exited".into()),
        ),
        Outcome::ServerStopped => (
            1,
            Some("the pmux server stopped before the program exited".into()),
        ),
        Outcome::TimedOut => (TIMED_OUT, Some("timed out".into())),
    }
}

/// The signal number for the OS description the server recorded. The
/// client runs on the same machine, so the same table names it.
#[cfg(unix)]
fn signal_number(description: &str) -> Option<i32> {
    if let Some(number) = description.strip_prefix("Signal ") {
        return number.trim().parse().ok();
    }
    (1..65).find(|&number| {
        // SAFETY: strsignal returns a pointer to a static or thread-local
        // string, read here before any other call can replace it.
        let name = unsafe { libc::strsignal(number) };
        !name.is_null()
            && unsafe { std::ffi::CStr::from_ptr(name) }.to_bytes() == description.as_bytes()
    })
}

#[cfg(not(unix))]
fn signal_number(_description: &str) -> Option<i32> {
    None
}

fn reason(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Exited(exit) if exit.exit_code.is_none() && exit.signal.is_none() => "unknown",
        Outcome::Exited(_) => "exited",
        Outcome::Closed => "closed",
        Outcome::ServerStopped => "server_stopped",
        Outcome::TimedOut => "timeout",
    }
}

/// Print the outcome and return the process status.
fn report(panes: &[Pane], mode: Mode, json: bool) -> Result<i32> {
    let shown: Vec<&Pane> = match mode {
        // The first pane in argument order with an outcome.
        Mode::Any => panes
            .iter()
            .find(|p| p.outcome.as_ref().is_some_and(|o| *o != Outcome::TimedOut))
            .or_else(|| panes.first())
            .into_iter()
            .collect(),
        Mode::One | Mode::All => panes.iter().collect(),
    };
    let mut first_failure = None;
    for pane in &shown {
        let outcome = pane.outcome.as_ref().unwrap_or(&Outcome::TimedOut);
        let (code, note) = status(outcome);
        if code != 0 && first_failure.is_none() {
            first_failure = Some(code);
        }
        if json {
            // A program ended by a signal has no exit code of its own; the
            // code recorded beside the signal is a placeholder.
            let (exit_code, signal) = match outcome {
                Outcome::Exited(exit) if exit.signal.is_some() => (None, exit.signal.clone()),
                Outcome::Exited(exit) => (exit.exit_code, None),
                _ => (None, None),
            };
            println!(
                "{}",
                serde_json::json!({
                    "pane": pane.id,
                    "target": pane.target,
                    "session": pane.session_id,
                    "session_name": pane.session_name,
                    "exit_code": exit_code,
                    "signal": signal,
                    "status": code,
                    "reason": reason(outcome),
                })
            );
        } else {
            if mode == Mode::Any {
                println!("{}", pane.id);
            }
            if let Some(note) = note {
                eprintln!("pmux wait: pane {}: {note}", pane.id);
            }
        }
    }
    io::stdout().flush()?;
    Ok(first_failure.unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn durations_take_a_unit_or_mean_seconds() {
        assert_eq!(parse_duration("2").unwrap(), Duration::from_secs(2));
        assert_eq!(parse_duration("250ms").unwrap(), Duration::from_millis(250));
        assert_eq!(parse_duration("1.5s").unwrap(), Duration::from_millis(1500));
        assert_eq!(parse_duration("3m").unwrap(), Duration::from_secs(180));
        assert_eq!(parse_duration("1h").unwrap(), Duration::from_secs(3600));
        for bad in ["", "s", "-1", "5d", "1e9999"] {
            assert!(parse_duration(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn more_than_one_pane_needs_a_mode() {
        assert_eq!(parse(args(&["4"])).unwrap().mode, Mode::One);
        assert_eq!(parse(args(&["4", "5", "--any"])).unwrap().mode, Mode::Any);
        assert_eq!(parse(args(&["--all", "4", "5"])).unwrap().mode, Mode::All);
        // A word is a label address, kept as given for the server to resolve.
        let labeled = parse(args(&["work:build", "tests", "7", "--all"])).unwrap();
        assert_eq!(labeled.panes, ["work:build", "tests", "7"]);
        for bad in [
            &["4", "5"][..],
            &["4", "--any", "--all"],
            &[],
            &["0"],
            &["99999999999999999999"],
            &["4", "--bogus"],
            &["4", "--timeout"],
        ] {
            assert!(parse(args(bad)).is_err(), "{bad:?}");
        }
    }

    fn exited(code: Option<u32>, signal: Option<&str>) -> Outcome {
        Outcome::Exited(PaneExit {
            pid: Some(1),
            exit_code: code,
            signal: signal.map(str::to_owned),
            exited_at_ms: 1,
        })
    }

    #[test]
    fn each_outcome_has_its_status() {
        assert_eq!(status(&exited(Some(0), None)).0, 0);
        assert_eq!(status(&exited(Some(7), None)).0, 7);
        assert_eq!(status(&exited(None, None)).0, 125);
        assert_eq!(status(&exited(Some(1), Some("no such signal"))).0, 125);
        assert_eq!(status(&Outcome::Closed).0, 1);
        assert_eq!(status(&Outcome::ServerStopped).0, 1);
        assert_eq!(status(&Outcome::TimedOut).0, 124);
    }

    #[cfg(unix)]
    #[test]
    fn a_signal_is_numbered_from_the_description_the_server_recorded() {
        for number in [libc::SIGTERM, libc::SIGKILL, libc::SIGINT] {
            // The server stores what portable-pty took from strsignal.
            let description = unsafe { std::ffi::CStr::from_ptr(libc::strsignal(number)) }
                .to_string_lossy()
                .into_owned();
            assert_eq!(
                status(&exited(Some(1), Some(&description))).0,
                128 + number,
                "{description}"
            );
        }
        assert_eq!(signal_number("Signal 42"), Some(42));
    }

    fn pane(id: u64, outcome: Option<Outcome>) -> Pane {
        Pane {
            id,
            target: id.to_string(),
            session_id: None,
            session_name: None,
            outcome,
        }
    }

    #[test]
    fn all_reports_the_first_failure_in_argument_order() {
        let panes = [
            pane(1, Some(exited(Some(0), None))),
            pane(2, Some(exited(Some(5), None))),
            pane(3, Some(exited(Some(9), None))),
        ];
        assert_eq!(report(&panes, Mode::All, true).unwrap(), 5);
        let clean = [
            pane(1, Some(exited(Some(0), None))),
            pane(2, Some(exited(Some(0), None))),
        ];
        assert_eq!(report(&clean, Mode::All, true).unwrap(), 0);
    }

    #[test]
    fn any_reports_the_pane_that_ended() {
        let panes = [
            pane(1, Some(Outcome::TimedOut)),
            pane(2, Some(exited(Some(3), None))),
        ];
        assert_eq!(report(&panes, Mode::Any, true).unwrap(), 3);
        assert!(decided(
            &[pane(1, None), pane(2, Some(Outcome::Closed))],
            Mode::Any
        ));
        assert!(!decided(
            &[pane(1, None), pane(2, Some(Outcome::Closed))],
            Mode::All
        ));
    }
}
