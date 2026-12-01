//! The pmux server's state as the app sees it, and the calm card shown in a
//! window while the server is down.
//!
//! A background probe checks the server once a second. While it is stopped,
//! starting, or failed to start, a window that has nothing else to show gets
//! one card instead of an error screen per attached pane. Enter starts the
//! server; the card's other button opens a local shell in a new tab.
use super::*;
use graphite::{Face, Rect};
use std::sync::atomic::AtomicU8;
use std::sync::Mutex;

/// What the app knows about the pmux server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ServerState {
    Running,
    /// The app asked the server to start and is waiting for it.
    Starting,
    /// The server stopped answering at `since`.
    Stopped {
        since: SystemTime,
    },
    /// The last start failed with this message.
    Failed(String),
    /// The server answers but speaks another protocol generation, so the app
    /// cannot use it. `update_server` when the server is the older side.
    /// The card offers the live update only for the generation just before
    /// this one ([`live_update_offered`]), whose update requests the app
    /// still speaks; an older server refuses this generation's.
    Incompatible {
        server_generation: u16,
        update_server: bool,
    },
}

/// Samples between protocol checks of a running server.
const COMPAT_RECHECK_SAMPLES: u32 = 60;
/// How long the probe waits on one protocol answer.
const COMPAT_TIMEOUT: Duration = Duration::from_secs(2);

/// A brief gap (a restart, an update) does not show the card.
pub(crate) const STOPPED_GRACE: Duration = Duration::from_secs(2);

/// The state after a liveness sample. Pure, so the rules are tested.
pub(crate) fn next(state: &ServerState, live: bool, now: SystemTime) -> ServerState {
    match (state, live) {
        // Only the probe's protocol answer clears it.
        (ServerState::Incompatible { .. }, true) => state.clone(),
        (_, true) => ServerState::Running,
        (ServerState::Running, false) => ServerState::Stopped { since: now },
        // Starting waits for its start to finish; Stopped keeps its time and
        // Failed keeps its message until the next start or a live sample.
        (other, false) => other.clone(),
    }
}

/// Whether the app can update a server of `server` generation live: the
/// server is older than the app (`app`) and speaks the one older generation
/// whose update requests the app still sends (`dialect`).
pub(crate) fn updatable(server: u16, app: u16, dialect: u16) -> bool {
    server < app && server == dialect
}

/// [`updatable`] for this build.
pub(crate) fn live_update_offered(server_generation: u16) -> bool {
    updatable(
        server_generation,
        prismattyc_mux::PROTOCOL_VERSION,
        prismattyc_mux::compat::previous::GENERATION,
    )
}

/// The state after the server said which protocol it speaks: another
/// generation is `Incompatible`, offering the live update when the server is
/// the older side; this generation clears an earlier mismatch.
pub(crate) fn answered(
    state: &ServerState,
    compat: &prismattyc_mux::compat::ServerCompat,
) -> ServerState {
    match compat {
        prismattyc_mux::compat::ServerCompat::Mismatch { server_generation } => {
            ServerState::Incompatible {
                server_generation: *server_generation,
                update_server: *server_generation < prismattyc_mux::PROTOCOL_VERSION,
            }
        }
        prismattyc_mux::compat::ServerCompat::Compatible { .. } => match state {
            ServerState::Incompatible { .. } => ServerState::Running,
            other => other.clone(),
        },
    }
}

/// The notice for features a server of this generation lacks, when that
/// list changed since the `before` answer.
pub(crate) fn missing_notice(
    before: Option<&prismattyc_mux::compat::ServerCompat>,
    now: &prismattyc_mux::compat::ServerCompat,
) -> Option<String> {
    // Another generation has the server card, which names the side to
    // update; only a compatible server's missing features get a notice.
    if !matches!(now, prismattyc_mux::compat::ServerCompat::Compatible { .. }) {
        return None;
    }
    let missing = now.missing();
    let said = before
        .filter(|before| {
            matches!(
                before,
                prismattyc_mux::compat::ServerCompat::Compatible { .. }
            )
        })
        .map(|before| before.missing());
    if missing.is_empty() || said == Some(missing.clone()) {
        return None;
    }
    let labels: Vec<&str> = missing.iter().map(|feature| feature.label).collect();
    // Short enough for a toast in a narrow pane.
    Some(format!(
        " Update the pmux server to use {} ",
        labels.join(", ")
    ))
}

/// Whether a window shows the card. `local_live` is true when the window
/// has a running local shell; `dismissed` when the user chose a local shell
/// from the card. `busy` covers the app's own update and restart flows,
/// which stop and start the server on purpose.
pub(crate) fn shows_card(
    state: &ServerState,
    now: SystemTime,
    local_live: bool,
    dismissed: bool,
    busy: bool,
) -> bool {
    if busy || dismissed {
        return false;
    }
    match state {
        ServerState::Running => false,
        ServerState::Starting => !local_live,
        ServerState::Failed(_) | ServerState::Incompatible { .. } => true,
        ServerState::Stopped { since } => {
            !local_live
                && now
                    .duration_since(*since)
                    .is_ok_and(|gap| gap >= STOPPED_GRACE)
        }
    }
}

/// What the probe found in the supervisor's crash record
/// (`<socket>.crash.json`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CrashNews {
    /// The server came back after a crash: the banner's text.
    Restarted(String),
    /// The supervisor stopped restarting it: the reason the card shows.
    GaveUp(String),
}

/// Crashes this recent are still news to an app that opens after them.
pub(crate) const RECENT_CRASH: Duration = Duration::from_secs(5 * 60);

/// What `record` tells an app that has shown everything up to `seen` (Unix
/// seconds), and the new `seen`. Pure, so the rules are tested.
pub(crate) fn crash_news(
    record: &prismattyc_mux::crash_record::CrashRecord,
    seen: u64,
    live: bool,
) -> Option<(CrashNews, u64)> {
    if let Some(restarted) = record.restarted_at {
        if !live || restarted <= seen {
            return None;
        }
        let text = prismattyc_mux::crash_record::restart_notice(record)?;
        return Some((CrashNews::Restarted(text), restarted));
    }
    if record.gave_up && !live && record.at > seen {
        let reason = format!(
            "It crashed {} times in a row: {}",
            record.crashes, record.cause
        );
        return Some((CrashNews::GaveUp(reason), record.at));
    }
    None
}

/// 0 unknown, 1 live, 2 down: the probe thread's last sample.
pub(crate) struct Probe {
    sample: Arc<AtomicU8>,
    news: Arc<Mutex<Option<CrashNews>>>,
    /// The server's protocol answer when it changes, for the event loop.
    compat: Arc<Mutex<Option<prismattyc_mux::compat::ServerCompat>>>,
    /// Ask the server again on the next sample (after a live update).
    recheck: Arc<std::sync::atomic::AtomicBool>,
}

impl Probe {
    /// Probe `socket` once a second on a background thread, and wake the
    /// event loop when the answer changes. The same thread reads the crash
    /// record when it or the answer changes, so no file is read on the event
    /// loop.
    pub(crate) fn spawn(socket: PathBuf, wake: mux::Wake) -> Self {
        let sample = Arc::new(AtomicU8::new(0));
        let news = Arc::new(Mutex::new(None));
        let compat = Arc::new(Mutex::new(None));
        let recheck = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shared = Arc::clone(&sample);
        let posted = Arc::clone(&news);
        let answered = Arc::clone(&compat);
        let asked = Arc::clone(&recheck);
        let _ = std::thread::Builder::new()
            .name("server-probe".into())
            .spawn(move || {
                let record_path = prismattyc_mux::crash_record::path(&socket);
                let mut seen =
                    prismattyc_mux::crash_record::unix_now().saturating_sub(RECENT_CRASH.as_secs());
                let mut read: Option<(Option<SystemTime>, bool)> = None;
                let mut known: Option<prismattyc_mux::compat::ServerCompat> = None;
                let mut since_asked = 0u32;
                loop {
                    let live = matches!(
                        prismattyc_mux::probe_socket_liveness(&socket),
                        prismattyc_mux::SocketLiveness::Live
                    );
                    let value = if live { 1 } else { 2 };
                    let changed = shared.swap(value, Ordering::Relaxed) != value;
                    // Ask which protocol the server speaks when it comes up,
                    // after a live update, and once a minute in case it was
                    // replaced in place.
                    since_asked = since_asked.saturating_add(1);
                    let mut answer_changed = false;
                    if live
                        && (changed
                            || known.is_none()
                            || asked.swap(false, Ordering::Relaxed)
                            || since_asked >= COMPAT_RECHECK_SAMPLES)
                    {
                        since_asked = 0;
                        if let Ok(answer) =
                            prismattyc_mux::compat::negotiate(&socket, COMPAT_TIMEOUT)
                        {
                            if known.as_ref() != Some(&answer) {
                                known = Some(answer.clone());
                                if let Ok(mut slot) = answered.lock() {
                                    *slot = Some(answer);
                                }
                                answer_changed = true;
                            }
                        }
                    } else if !live {
                        known = None;
                    }
                    let modified = std::fs::metadata(&record_path)
                        .and_then(|meta| meta.modified())
                        .ok();
                    let mut woke = false;
                    if modified.is_some() && read != Some((modified, live)) {
                        read = Some((modified, live));
                        let found = prismattyc_mux::crash_record::load(&socket)
                            .and_then(|record| crash_news(&record, seen, live));
                        if let Some((found, at)) = found {
                            seen = at;
                            if let Ok(mut slot) = posted.lock() {
                                *slot = Some(found);
                            }
                            woke = true;
                        }
                    }
                    // While the server is down, wake every sample so the card
                    // appears after the grace and its age stays current.
                    if changed || !live || woke || answer_changed {
                        wake();
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            });
        Self {
            sample,
            news,
            compat,
            recheck,
        }
    }

    /// The last sample, or `None` before the first one.
    pub(crate) fn live(&self) -> Option<bool> {
        match self.sample.load(Ordering::Relaxed) {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        }
    }

    /// Crash news the probe found since the last call.
    pub(crate) fn take_news(&self) -> Option<CrashNews> {
        self.news.lock().ok().and_then(|mut slot| slot.take())
    }

    /// The server's protocol answer, once each time it changes.
    pub(crate) fn take_compat(&self) -> Option<prismattyc_mux::compat::ServerCompat> {
        self.compat.lock().ok().and_then(|mut slot| slot.take())
    }

    /// Ask the server's protocol again on the next sample.
    pub(crate) fn recheck(&self) {
        self.recheck.store(true, Ordering::Relaxed);
    }
}

/// What a key or click on the card asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CardAction {
    Start,
    LocalShell,
    /// Save every session, then stop the server (confirmed by the caller).
    Stop,
}

struct CardCopy {
    dot: fn(&graphite::Tokens) -> graphite::Rgb,
    title: &'static str,
    body: [String; 2],
    primary: Option<&'static str>,
    footer: String,
}

fn ago(since: SystemTime, now: SystemTime) -> String {
    let minutes = now
        .duration_since(since)
        .map_or(0, |gap| gap.as_secs() / 60);
    match minutes {
        0 => "Stopped just now".into(),
        1 => "Stopped 1 minute ago".into(),
        n if n < 120 => format!("Stopped {n} minutes ago"),
        n => format!("Stopped {} hours ago", n / 60),
    }
}

fn copy(state: &ServerState, now: SystemTime) -> CardCopy {
    match state {
        ServerState::Running | ServerState::Stopped { .. } => CardCopy {
            dot: |tok| tok.idle,
            title: "The pmux server is stopped",
            body: [
                "Your Spaces and saved sessions are kept. Start the".into(),
                "server to open them again, or work in a local shell.".into(),
            ],
            primary: Some("Start the pmux server"),
            footer: match state {
                ServerState::Stopped { since } => ago(*since, now),
                _ => String::new(),
            },
        },
        ServerState::Starting => CardCopy {
            dot: |tok| tok.unseen,
            title: "Starting the pmux server…",
            body: [
                "Your sessions open again as the server comes up.".into(),
                String::new(),
            ],
            primary: None,
            footer: "Starting".into(),
        },
        ServerState::Failed(message) => CardCopy {
            dot: |tok| tok.attention,
            title: "The pmux server did not start",
            body: [
                message.lines().next().unwrap_or_default().to_string(),
                "Your saved sessions are unchanged.".into(),
            ],
            primary: Some("Try again"),
            footer: "Run pmux doctor in a local shell for details".into(),
        },
        ServerState::Incompatible {
            server_generation,
            update_server: true,
        } => CardCopy {
            dot: |tok| tok.attention,
            title: "The pmux server needs an update",
            body: [
                "It speaks an older protocol than this app, so the".into(),
                "app cannot use it. Your sessions keep running.".into(),
            ],
            // A live update reaches only the generation just before this
            // one: its update requests are the ones this app still speaks.
            primary: live_update_offered(*server_generation)
                .then_some("Update the pmux server now"),
            footer: generations(*server_generation),
        },
        ServerState::Incompatible {
            server_generation,
            update_server: false,
        } => CardCopy {
            dot: |tok| tok.attention,
            title: "Prismattyc needs an update",
            body: [
                "The pmux server speaks a newer protocol than this".into(),
                "app. Update Prismattyc to use it.".into(),
            ],
            primary: None,
            footer: generations(*server_generation),
        },
    }
}

fn generations(server: u16) -> String {
    format!(
        "Server protocol {server}, app protocol {}",
        prismattyc_mux::PROTOCOL_VERSION
    )
}

/// What the card shows at `now`, for the modal backdrop's signature: it
/// changes when the painted text does, so an age that reads in hours does
/// not count as a change every minute.
pub(crate) fn shown(state: &ServerState, now: SystemTime) -> String {
    let copy = copy(state, now);
    format!(
        "{}|{}|{}|{:?}|{}",
        copy.title, copy.body[0], copy.body[1], copy.primary, copy.footer
    )
}

/// The card's labels, for accessibility and render status.
pub(crate) fn rows(state: &ServerState) -> (String, Vec<String>) {
    let copy = copy(state, SystemTime::now());
    let mut rows = Vec::new();
    if let Some(primary) = copy.primary {
        rows.push(primary.to_string());
    }
    rows.push("Open a local shell".into());
    (copy.title.to_string(), rows)
}

/// Paint the card centered in the window. Returns the two button rects
/// (primary, local shell) for the pointer; a missing primary is empty.
pub(crate) fn paint(
    host: &HostState,
    state: &ServerState,
    buffer: &mut [u32],
    width: usize,
    height: usize,
    now: SystemTime,
) -> [Rect; 2] {
    let tok = graphite::theme_tokens(&host.theme);
    let chrome = host.mux.geom().chrome;
    let s = |d: f32| d * chrome.scale_milli as f32 / 1000.0;
    let copy = copy(state, now);
    // Dead panes behind the card show nothing, not their error screens.
    let geom = host.mux.geom();
    for (_, _, rect) in host.mux.panes_and_rects() {
        let (x, y, w, h) = geom.pane_slot_px(rect);
        graphite::fill_round_rect(buffer, width, Rect::new(x, y, w, h), 0.0, tok.ground, 255);
    }
    let card_w = (s(520.0) as usize).min(width.saturating_sub(s(32.0) as usize));
    let card_h = s(236.0) as usize;
    let card = Rect::new(
        width.saturating_sub(card_w) / 2,
        height.saturating_sub(card_h) / 2,
        card_w,
        card_h,
    );
    crate::graphite_overlays::modal_panel(
        buffer,
        width,
        card,
        &tok,
        raster::OverlaySurface::default(),
    );
    let left = card.x as f32 + s(28.0);
    let title_y = card.y as f32 + s(40.0);
    let dot = s(10.0) as usize;
    graphite::fill_round_rect(
        buffer,
        width,
        Rect::new(left as usize, title_y as usize - dot / 2, dot, dot),
        dot as f32 / 2.0,
        (copy.dot)(&tok),
        255,
    );
    graphite::draw_text(
        buffer,
        width,
        left + s(20.0),
        title_y,
        Face::SemiBold,
        s(16.0),
        copy.title,
        tok.text_strong,
        card.x,
        card.right(),
    );
    for (index, line) in copy.body.iter().enumerate() {
        let line = graphite::ellipsize(Face::Regular, s(13.0), line, card.w as f32 - s(56.0));
        graphite::draw_text(
            buffer,
            width,
            left,
            title_y + s(34.0) + s(20.0) * index as f32,
            Face::Regular,
            s(13.0),
            &line,
            tok.text,
            card.x,
            card.right(),
        );
    }
    let button_h = s(34.0) as usize;
    let button_y = card.y + s(128.0) as usize;
    let mut x = left as usize;
    let mut buttons = [Rect::new(0, 0, 0, 0); 2];
    if let Some(primary) = copy.primary {
        let label_w = graphite::text_width(Face::SemiBold, s(13.0), primary).ceil() as usize;
        let w = label_w + s(64.0) as usize;
        let rect = Rect::new(x, button_y, w, button_h);
        let accent = graphite::accent(&tok, focus_border_rgb(host.focus_border));
        graphite::fill_round_rect(buffer, width, rect, s(8.0), accent, 255);
        let ink = if tok.variant == graphite_core::ThemeVariant::Light {
            [255, 255, 255]
        } else {
            tok.ground
        };
        let cy = (button_y + button_h / 2) as f32;
        graphite::draw_text(
            buffer,
            width,
            x as f32 + s(14.0),
            cy,
            Face::SemiBold,
            s(13.0),
            primary,
            ink,
            rect.x,
            rect.right(),
        );
        graphite::draw_text(
            buffer,
            width,
            (rect.right() as f32) - s(46.0),
            cy,
            Face::Mono,
            s(11.0),
            "Enter",
            ink,
            rect.x,
            rect.right(),
        );
        buttons[0] = rect;
        x = rect.right() + s(12.0) as usize;
    }
    let shell = "Open a local shell";
    let chord = host
        .keymap
        .spellings(keybind::Action::NewTab)
        .into_iter()
        .next()
        .unwrap_or_default();
    let label_w = graphite::text_width(Face::Regular, s(13.0), shell).ceil() as usize;
    let chord_w = graphite::text_width(Face::Mono, s(11.0), &chord).ceil() as usize;
    let rect = Rect::new(x, button_y, label_w + chord_w + s(44.0) as usize, button_h);
    graphite::outlined_round_rect(buffer, width, rect, s(8.0), tok.field_line, tok.panel);
    let cy = (button_y + button_h / 2) as f32;
    graphite::draw_text(
        buffer,
        width,
        rect.x as f32 + s(14.0),
        cy,
        Face::Regular,
        s(13.0),
        shell,
        tok.text,
        rect.x,
        rect.right(),
    );
    graphite::draw_text(
        buffer,
        width,
        (rect.right() - chord_w) as f32 - s(14.0),
        cy,
        Face::Mono,
        s(11.0),
        &chord,
        tok.key_text,
        rect.x,
        rect.right(),
    );
    buttons[1] = rect;
    graphite::fill_round_rect(
        buffer,
        width,
        Rect::new(
            card.x + s(20.0) as usize,
            card.y + s(186.0) as usize,
            card.w.saturating_sub(s(40.0) as usize),
            1,
        ),
        0.0,
        tok.hairline,
        255,
    );
    graphite::draw_text(
        buffer,
        width,
        left,
        card.y as f32 + s(208.0),
        Face::Regular,
        s(12.0),
        &copy.footer,
        tok.muted,
        card.x,
        card.right(),
    );
    buttons
}

/// What a key does while the card is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CardKey {
    /// Not the card's key: the new-tab key, the palette and the rest work.
    Pass,
    /// Enter while starting: it must not reach a dead pane.
    Swallow,
    Act(CardAction),
}

/// Enter starts the server when the card offers it.
/// The card's answer to a key under the default keymap (tests).
#[cfg(test)]
pub(crate) fn key(state: &ServerState, key: &Key) -> CardKey {
    let overlay = crate::keybind::default_overlay_action(
        crate::keybind::Context::Card,
        key,
        winit::keyboard::ModifiersState::empty(),
    );
    card_key(state, overlay)
}

/// The card's answer to the card context's `overlay` action for a key.
pub(crate) fn card_key(state: &ServerState, overlay: Option<&str>) -> CardKey {
    match overlay {
        Some("activate")
            if matches!(state, ServerState::Stopped { .. } | ServerState::Failed(_)) =>
        {
            CardKey::Act(CardAction::Start)
        }
        Some("activate")
            if matches!(state, ServerState::Incompatible {
                server_generation,
                update_server: true,
            } if live_update_offered(*server_generation)) =>
        {
            CardKey::Act(CardAction::Start)
        }
        Some("activate") => CardKey::Swallow,
        _ => CardKey::Pass,
    }
}

/// Which card button is under the pointer.
pub(crate) fn hit(buttons: &[Rect; 2], x: usize, y: usize) -> Option<CardAction> {
    let inside = |rect: &Rect| {
        rect.w > 0 && x >= rect.x && x < rect.right() && y >= rect.y && y < rect.y + rect.h
    };
    if inside(&buttons[0]) {
        Some(CardAction::Start)
    } else if inside(&buttons[1]) {
        Some(CardAction::LocalShell)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn the_card_changes_its_backdrop_only_when_its_text_does() {
        let stopped = ServerState::Stopped { since: at(0) };
        let minutes = |n: u64| shown(&stopped, at(n * 60));
        assert_ne!(minutes(1), minutes(2), "minutes read as they pass");
        assert_ne!(minutes(119), minutes(120), "the switch to hours");
        // After two hours the label reads in hours: a minute passing paints
        // nothing new, so the backdrop is not blurred again.
        assert_eq!(minutes(130), minutes(131));
        assert_eq!(minutes(121), minutes(179));
        assert_ne!(minutes(179), minutes(180));
    }

    fn record(at: u64) -> prismattyc_mux::crash_record::CrashRecord {
        prismattyc_mux::crash_record::CrashRecord {
            at,
            cause: "too many open files".into(),
            crashes: 1,
            ..Default::default()
        }
    }

    #[test]
    fn a_restart_after_a_crash_is_news_once_the_server_answers() {
        let mut answered = record(100);
        answered.restarted_at = Some(103);
        answered.restored = Some(126);
        assert_eq!(
            crash_news(&answered, 50, false),
            None,
            "wait for the server"
        );
        let (news, seen) = crash_news(&answered, 50, true).unwrap();
        let CrashNews::Restarted(text) = news else {
            panic!("expected a restart notice");
        };
        assert!(
            text.starts_with("Server restarted after a crash at "),
            "{text}"
        );
        assert!(
            text.ends_with(" (too many open files); 126 sessions restored"),
            "{text}"
        );
        assert_eq!(seen, 103);
        assert_eq!(crash_news(&answered, seen, true), None, "shown once");
        assert_eq!(crash_news(&answered, 200, true), None, "older than the app");
    }

    #[test]
    fn an_unanswered_crash_is_not_a_restart() {
        assert_eq!(crash_news(&record(100), 50, true), None);
        assert_eq!(crash_news(&record(100), 50, false), None);
    }

    #[test]
    fn giving_up_is_news_while_the_server_is_down() {
        let mut gave_up = record(100);
        gave_up.crashes = 5;
        gave_up.gave_up = true;
        assert_eq!(
            crash_news(&gave_up, 50, false),
            Some((
                CrashNews::GaveUp("It crashed 5 times in a row: too many open files".into()),
                100
            ))
        );
        assert_eq!(crash_news(&gave_up, 50, true), None, "it was started again");
        assert_eq!(crash_news(&gave_up, 100, false), None, "shown once");
    }

    #[test]
    fn samples_move_between_running_and_stopped_and_keep_failures() {
        let stopped = next(&ServerState::Running, false, at(10));
        assert_eq!(stopped, ServerState::Stopped { since: at(10) });
        // A second down sample keeps the original time.
        assert_eq!(next(&stopped, false, at(20)), stopped);
        assert_eq!(next(&stopped, true, at(21)), ServerState::Running);
        assert_eq!(
            next(&ServerState::Starting, false, at(5)),
            ServerState::Starting
        );
        let failed = ServerState::Failed("socket directory is not writable".into());
        assert_eq!(next(&failed, false, at(5)), failed);
        assert_eq!(next(&failed, true, at(5)), ServerState::Running);
    }

    #[test]
    fn the_card_waits_out_short_gaps_and_steps_aside_for_local_work() {
        let stopped = ServerState::Stopped { since: at(100) };
        assert!(
            !shows_card(&stopped, at(101), false, false, false),
            "inside the grace"
        );
        assert!(shows_card(&stopped, at(103), false, false, false));
        assert!(
            !shows_card(&stopped, at(103), true, false, false),
            "a live local shell"
        );
        assert!(
            !shows_card(&stopped, at(103), false, true, false),
            "dismissed"
        );
        assert!(
            !shows_card(&stopped, at(103), false, false, true),
            "the app is restarting it"
        );
        assert!(!shows_card(
            &ServerState::Running,
            at(103),
            false,
            false,
            false
        ));
        let failed = ServerState::Failed("no".into());
        assert!(
            shows_card(&failed, at(0), true, false, false),
            "a failed start shows anyway"
        );
        assert!(!shows_card(&failed, at(0), true, true, false));
        assert!(shows_card(
            &ServerState::Starting,
            at(0),
            false,
            false,
            false
        ));
    }

    #[test]
    fn enter_starts_only_when_the_card_offers_a_start() {
        let enter = Key::Named(NamedKey::Enter);
        assert_eq!(
            key(&ServerState::Stopped { since: at(0) }, &enter),
            CardKey::Act(CardAction::Start)
        );
        assert_eq!(
            key(&ServerState::Failed("x".into()), &enter),
            CardKey::Act(CardAction::Start)
        );
        assert_eq!(key(&ServerState::Starting, &enter), CardKey::Swallow);
        assert_eq!(
            key(
                &ServerState::Stopped { since: at(0) },
                &Key::Character("t".into())
            ),
            CardKey::Pass
        );
        assert_eq!(rows(&ServerState::Starting).1, vec!["Open a local shell"]);
        assert_eq!(
            rows(&ServerState::Failed("x".into())).1,
            vec!["Try again", "Open a local shell"]
        );
    }

    #[test]
    fn buttons_hit_only_inside_their_rects() {
        let buttons = [Rect::new(10, 10, 100, 30), Rect::new(120, 10, 100, 30)];
        assert_eq!(hit(&buttons, 50, 20), Some(CardAction::Start));
        assert_eq!(hit(&buttons, 150, 20), Some(CardAction::LocalShell));
        assert_eq!(hit(&buttons, 115, 20), None);
        let no_primary = [Rect::new(0, 0, 0, 0), Rect::new(120, 10, 100, 30)];
        assert_eq!(hit(&no_primary, 0, 0), None);
    }

    fn older_server() -> prismattyc_mux::compat::ServerCompat {
        prismattyc_mux::compat::ServerCompat::Compatible {
            package_version: Some("0.3.83".into()),
            features: Default::default(),
        }
    }

    #[test]
    fn an_older_server_of_this_generation_stays_running_with_a_notice() {
        let running = ServerState::Running;
        assert_eq!(answered(&running, &older_server()), ServerState::Running);
        let notice = missing_notice(None, &older_server()).expect("a notice");
        assert_eq!(notice, " Update the pmux server to use Go to directory ");
        assert_eq!(
            missing_notice(Some(&older_server()), &older_server()),
            None,
            "said once per change"
        );
        let current = prismattyc_mux::compat::ServerCompat::Compatible {
            package_version: Some("9.9.9".into()),
            features: [prismattyc_mux::compat::PANE_DIRECTORY.to_string()].into(),
        };
        assert_eq!(missing_notice(None, &current), None);
    }

    #[test]
    fn the_live_update_reaches_only_the_generation_just_before_the_apps() {
        // An app at 2 that still speaks 1 updates a server at 1.
        assert!(updatable(1, 2, 1));
        // Two behind, or a dialect this app no longer keeps: no update.
        assert!(!updatable(1, 3, 2));
        assert!(!updatable(0, 2, 1));
        // The same generation, or a newer server: nothing to update.
        assert!(!updatable(2, 2, 1));
        assert!(!updatable(1, 1, 1));
        assert!(!updatable(3, 2, 1));
        // This build: a server one generation behind is offered the update
        // exactly when this build keeps that generation's requests.
        let behind = prismattyc_mux::PROTOCOL_VERSION.saturating_sub(1);
        assert_eq!(
            live_update_offered(behind),
            behind == prismattyc_mux::compat::previous::GENERATION
                && behind < prismattyc_mux::PROTOCOL_VERSION
        );
    }

    #[test]
    fn another_generation_gets_the_card_and_no_feature_notice() {
        // The card names the side to update; a feature notice beside it
        // would tell an app user to update the server instead.
        for server_generation in [0, prismattyc_mux::PROTOCOL_VERSION + 1] {
            let mismatch = prismattyc_mux::compat::ServerCompat::Mismatch { server_generation };
            assert_eq!(
                missing_notice(None, &mismatch),
                None,
                "generation {server_generation}"
            );
            assert_eq!(missing_notice(Some(&older_server()), &mismatch), None);
            // Back on an older server of this generation, the notice is due:
            // nothing was said while the card showed.
            assert!(missing_notice(Some(&mismatch), &older_server()).is_some());
        }
    }

    #[test]
    fn another_generation_shows_the_card_naming_the_side_to_update() {
        let older = answered(
            &ServerState::Running,
            &prismattyc_mux::compat::ServerCompat::Mismatch {
                server_generation: prismattyc_mux::PROTOCOL_VERSION - 1,
            },
        );
        assert_eq!(
            older,
            ServerState::Incompatible {
                server_generation: prismattyc_mux::PROTOCOL_VERSION - 1,
                update_server: true
            }
        );
        assert!(
            shows_card(&older, at(0), true, false, false),
            "even over a local shell"
        );
        assert_eq!(
            next(&older, true, at(1)),
            older,
            "liveness does not clear it"
        );
        let (title, buttons) = rows(&older);
        assert_eq!(title, "The pmux server needs an update");
        // The live update is offered only when this build still speaks the
        // older server's update requests (one generation behind).
        let enter = Some("activate");
        if live_update_offered(prismattyc_mux::PROTOCOL_VERSION - 1) {
            assert_eq!(
                buttons,
                ["Update the pmux server now", "Open a local shell"]
            );
            assert_eq!(card_key(&older, enter), CardKey::Act(CardAction::Start));
        } else {
            assert_eq!(
                buttons,
                ["Open a local shell"],
                "no live update: the older server refuses the update flow's requests"
            );
            assert_eq!(card_key(&older, enter), CardKey::Swallow);
        }

        let newer = answered(
            &ServerState::Running,
            &prismattyc_mux::compat::ServerCompat::Mismatch {
                server_generation: prismattyc_mux::PROTOCOL_VERSION + 1,
            },
        );
        let (title, buttons) = rows(&newer);
        assert_eq!(title, "Prismattyc needs an update");
        assert_eq!(buttons, ["Open a local shell"], "no server update to offer");
        assert_eq!(card_key(&newer, enter), CardKey::Swallow);

        // Once the server speaks this generation, the app uses it again.
        assert_eq!(answered(&older, &older_server()), ServerState::Running);
    }
}
