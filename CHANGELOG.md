# Changelog

## [Unreleased]

### Added

- OSC 7501 status reports now appear in pane status and the activity monitor by default. Set `[mux] program_status_display = false` to hide them. These reports are untrusted display hints and never affect automation or activity monitor seat state; see `docs/program-status.md`.
- An attached `pmux` session passes the state its pane's program reports on to the terminal it runs in, as an `OSC 7501` report with the state, the kind of a block and the progress, so a terminal that marks its tabs can mark a pmux tab as working or waiting. No program text is passed on. The report is sent once per change, follows the pane the client shows, is taken back with `state=clear` when the client detaches, and is not sent when `program_status_display` is off.

### Fixed

- After an update is rolled back with the sessions restored from the saved workspace, the open window's tabs now reattach to the restored sessions. They used to show the session as exited until Enter was pressed in each one.

## [0.3.94] - 2026-12-11

### Added

- OSC 7577 program resume follows revision 0.6: a record reported as another user is discarded on restore, a program that started the reporter keeps the pane's record over the reporter's, and the docs name the revision, say why Windows is not supported, keep the pane token across a live update on purpose, and fix the wrapper (sha256sum fallback) and the PATH description. `docs/program-resume.md` has the details.
- Panes now keep the program status reports (`OSC 7501`) that programs write to the terminal: a state (idle, working, done, blocked or error) for the program or one of its tasks, with optional progress, app name, title and message, up to 256 per pane. They are untrusted hints, and nothing displays them yet. A program can check for support by sending `OSC 7501;?`, which the pane answers with the same sequence. A new shell prompt or the program's exit expires working and blocked records, a terminal reset clears them all, and a pane restored after a restart or a live update starts without any.
- Native agent CLIs (`claude`, `codex`, `kiro-cli`, `cursor-agent`, `gemini`, `agy`, `grok`) are resumed after a restart by default, with the OSC 7577 program resume protocol. A command name matches the real executable behind it, such as a versioned file behind a link, and never an interpreter, so a script run through `node` or `python` is not resumed. While the default list is in use, editor arguments that run code (`nvim -c`, `emacs --eval`) are not replayed, and an agent CLI is replayed only as a resume of a session (resume or continue with an id, a model, a working directory), never with a prompt or a permission flag; the record is kept with the reason. A `[mux] resume_trusted` list replaces the defaults and these rules. See `docs/program-resume.md`.
- Panes can have a label that scripts address them by. `pmux label PANE NAME` and `pmux new --label NAME` set it, `pmux label PANE --clear` removes it, and `pmux ls` and the new `pmux ls --json` show it. A label is 1 to 32 of `A-Z a-z 0-9 . _ -`, not all digits, unique within its session ignoring case, and independent of the pane title. Every PANE argument (including `pmux wait` and `pmux pane inspect`; `pmux pane-write` stays numeric on purpose) now also accepts `SESSION:LABEL` or a bare label, read in the caller's own session first; an ambiguous bare word lists the qualified candidates. Labels persist in space and layout files and through a live update. `layout apply` and `space open` refuse a saved label that clashes with a pane of the session before they create anything.
- `pmux wait PANE [PANE...] [--any|--all] [--timeout DUR] [--json]` waits for the programs in the given panes to exit and returns their status: the exit code, 128 plus the signal number for a program killed by a signal, 124 on timeout, and 1 when the pane is closed or the server stops first. A PANE may be a pane ID, `SESSION:LABEL` or a label. A wait carries on through a live update of the server.
- Full Settings now shows persistent horizontal section tabs for all 14 sections (plus the current `N / 14` position in the header) so you can jump directly to any section in one click, and a live search bar at the top that filters setting labels, TOML keys, and keybinding actions across all 14 sections.
- `pmux events --json` streams local mux events and can replay from a sequence number, with filters by kind, session or pane. `pmux pane inspect ID --json` and `pmux pane list --json` report each pane's process, working directory and last exit status.

### Changed

- In Full Settings, boolean, choice, and numeric settings now render compact toggle pills (`ON` / `OFF`), segmented choices (such as `bars | sidebar`), and numeric steppers (`− value +`) in place of bare `Cycle` / `Enter` labels.
- Graphite Command Palette filter chips now measure their pill width with proportional `Face::Regular` text width and center their labels tightly, long scrollable lists in the Command Palette and Full Settings now show a thin draggable scrollbar thumb, and short Full Settings sections such as **Fonts** and **Theme colors** now display a contextual live preview (font specimen or color swatches) above the detail card.
- On macOS, `Cmd+,` and **Prismattyc → Settings…** now open Full Settings instead of spawning an external editor on `config.toml`. **Open config.toml in editor** is available inside Full Settings and via `open_config` in the command palette's **Settings** tab.
- When an update is rolled back because the new release did not start, the app now says why and tries the same release once more after the last session ends, instead of reporting a version mismatch. If that release is rolled back again, the automatic update check stops offering it; **Update and restart** still installs it, and a newer release is offered as usual.
- In Full Settings, `settings_panel` now lives under **Advanced** instead of row 1 of **Appearance** so pressing Enter on the first Appearance setting cannot disable Full Settings, and `macos_present` is now a Cycle choice (`tiles` or `iosurface`) instead of free-form text.
- The launch splash now animates at about 60 fps with steady pacing in both the window and the terminal splash. Frames are due on fixed slots from when the splash appeared, so a late wake no longer shifts later frames.
- On macOS the window republishes only the tiles whose pixels changed and holds a burst of frames to one per display refresh interval, which cuts the cost of drawing a typed character.

### Fixed

- `pmux ls` and `pmux doctor` name a pane lease as `controller client`. `pmux ls` names attach process IDs as `viewer pids` and `nested pids`, so a single ID is not read as a count.
- After a live update, a running program's screen is now exactly as it was. The new pmux server used to lay its last saved checkpoint over every pane it took over, so the next command typed after an update appeared on the line under the prompt, output written just before the update could be replaced by the older checkpoint, and a long history gained a blank line.
- When the app cannot get an answer from a pmux server that is busy, for example while it hands its sessions to a new version, Update and Restart now says the server is busy, that nothing was stopped, and to check again in a minute, instead of showing the raw error.
- When an update's new pmux server stops twice before it is found healthy, for example because the machine stopped during the update, the next start goes back to the previous release and restores the sessions saved before the update. With no previous release to go back to, it starts once more from that workspace and ends the update instead of retrying it.
- A live update without a standby that loses its new server now goes back to the previous release and restores the sessions, or says that protection was limited when there was no release to go back to.
- After an update is rolled back, `pmux restart` waits for the previous release to answer before it reports. pmux commands sent to a busy server, such as one taking many sessions back, now wait up to 30 seconds instead of failing with "Resource temporarily unavailable".
- On Linux under Wayland with no X server running, the desktop app no longer stalls at startup or on paste while trying to reach X11 for the clipboard. It uses the Wayland clipboard when the compositor offers one and otherwise goes without a clipboard right away. X11 sessions, Wayland sessions with XWayland, macOS and Windows are unchanged.
- Each OSC payload is limited to 1 MiB, and the terminal keeps parsing after an oversized or cancelled sequence instead of stalling on it.
- On Linux under Wayland with a scaled display, the app now tells the compositor only which part of the window changed. It used to give that area in the wrong units, so on a scaled display the compositor could take the whole window again for every typed character.
- A live update now stays safe when the login service (launchd on macOS, the systemd user unit on Linux) starts the pmux server during the update's trial. That start waits for the trial to end and then stands aside, instead of failing on the held lock, and a server that took the sessions back after a rollback is recorded as their owner, so no second server can start beside it.
- A mail notice delivered to an agent's pane is now submitted only when the agent's input box is idle. The notice waits while the agent is busy or the box holds a draft, and one Enter submits the notices already in the box instead of typing them again.
- A pane remembers that a program on its terminal ran under confinement, such as a sandbox, and keeps distrusting the pane's resume reports across a live update; restarting the pane starts fresh. A pane's resume record is shown only to the client that holds the pane's controller lease.

## [0.3.93] - 2026-12-06

This release also carries every change listed under 0.3.92, which was tagged but not published.

### Changed

- A live update of the pmux server now keeps the panes in a standby until the new server proves healthy, and goes back to the previous release when it does not. The new server has 20 seconds to take over every pane, answer on its socket with its own version and save the workspace. If it ends or hangs before then, the previous release is checked again (by digest on Linux, by signature on macOS), put back as the installed release, and its server takes the panes back. Programs in the panes keep running, with their screens, throughout.
- The command palette's **Layout** tab now features `chrome_layout` (`layout: bars | sidebar`) as its top option so switching between Bars and Sidebar is immediately discoverable.
- Full Settings is out of preview, enabled by default (`settings_panel = true`), and now has its own **Settings** tab and `full_settings` action in the command palette. Set `settings_panel = false` to opt back into the compact Space settings menu.

### Fixed

- A live update of the pmux server with many sessions now hands them over in seconds. The server used to write each pane's whole output log as JSON numbers, one small write at a time; with about 60 sessions that took tens of minutes, and the server did not answer meanwhile. Pane output now travels compactly, a pane with a saved screen hands over only its recent output, and an update whose preparation takes over 10 seconds is refused with the sessions left running. The running server writes the hand-over, so updates from this release onward are fast; the update to it from an earlier release still runs at the old speed.
- `pmux restart`, and the update that runs it, now waits up to 20 seconds for a busy server to list its sessions, and says so after 5. If a live update of that server is already under way, it says that instead of reporting that the sessions could not be read.
- On macOS and Linux, a program in a pane that ignores the hangup no longer keeps running after the pmux server stops. A client still connected at that moment, such as an attached window, used to keep the server from ending its panes. Ending a pane also no longer waits 50 ms when its program exits on the hangup.

## [0.3.92] - 2026-12-06

### Changed

- A live update of the pmux server now keeps a durable record of how far it got, beside the control socket, and every server start reads it. An update cut off during the hand-over, for example by the machine stopping, is no longer forgotten: the new release's first fresh start restores the workspace saved just before the hand-over, and a second failed start is logged for rollback.
- A live update of the pmux server now starts only when the installation it would go back to checks out. Installs record the digest of each core binary, and before the hand-over the updater checks the installed version the running server came from (on macOS, the app's signature, notarization and version). If that installation is missing or changed, the update is deferred with the reason and the server is left alone. A pmux not installed by the updater still updates live, and the result reports `"protection": "limited"`. While an update is on trial, installing a release or rolling back is refused.
- The Command Palette now shows Sentence-case human-readable command titles in the left column and leaves the right shortcut column blank for unbound actions; raw `snake_case` action keys stay searchable and visible alongside `unbound` in the bottom detail box. Full Settings `Keybindings` rows now use matching Sentence-case labels.

### Fixed

- `pmux stop` lets a server with many open panes finish shutting down. It used to kill the server about four seconds after asking it to stop, while its panes were still closing, so the server was recorded as crashed and the next `pmux up` reported that crash as its own failed start. The server now closes its panes together, `pmux stop` waits up to 30 seconds after the server accepts the stop and 15 after TERM, and `pmux up` counts only a crash of a server started for that start. Two `pmux up` calls that overlap both report the failed start; one of them used to wait 30 seconds and say only that the socket was not ready. Once every caller has reported it, the next `pmux up` does not report it again. Past 32 waiting calls, a new `pmux up` is refused instead of dropping one that still waits. If the server exits during the wait and another one takes over the socket, `pmux stop` leaves the new one running and keeps its pidfile.
- On Linux, a one-finger tap on a touchscreen now acts as a left click where the finger came down, so tapping a tab, button or prompt works, including on phones in the browser try page. A drag, a second finger or a cancelled touch still sends nothing, and other systems keep their own touch handling.

## [0.3.91] - 2026-12-05

### Added

- Opaque windows can use a GPU glyph atlas (`renderer = "gpu"` or `--gpu`). The CPU presenter stays the default. Opacity and blur still use the native presenter.
- Login services on macOS and Linux set the open-file limit to 8192, or to the hard limit when that is lower. The daemon warns once when open files reach 80 percent of its soft limit. It samples when it starts, when a client connects or leaves, when a pane is created or removed, and when `pmux status` asks, and that command prints the files in use against the limit while the daemon is running. On Windows the same 8192 budget is the warning and status comparison. The installer does not change the Windows handle limit.
- The Graphite top bar has a Settings gear beside `Run a command` that opens Full Settings with one click.

### Changed

- `space_settings` now opens Full Settings directly on the `Spaces` section, and `Legacy autosave override` (`space_autosave`) now lives under `Advanced` so the `Spaces` section stays focused on primary Space controls.
- Full Settings rows now show each setting's resolved effective value (such as `bars (default)`, active default keybinding chords, and RGB swatches with `#hex` values for theme colors) instead of repeating boilerplate timing and interaction hints in the middle column. Reload timing, interaction hints, config key, and the full untruncated description now appear in a shared detail card at the bottom of the panel.

### Fixed

- The Command Palette now shows a single consistent `←/→ filter` hint on the chip bar and drops the conflicting `C-←/→ filter` hint from its footer.
- Full Settings detail editors no longer repeat navigation hints in both header and footer, and the Settings footer now follows the active focus and input mode (section bar, steppable setting row, non-steppable row, Plug-ins list, detail editor, text input, and key capture).
- The Full Settings Plug-ins section keeps the `←/→ sections` and `↓ plug-ins` hints on row 0 and moves the raw daemon socket path off the top-level list onto a non-focusable secondary detail line inside a plug-in's detail view.
- The update progress no longer says "Stopping the running sessions" while it hands them to the new pmux server. With live updates on, it says the sessions keep running through the update and move to the new server, and what happens if the new server cannot take them: they are saved and restored, or, for **Restart now** and the update notice, nothing is stopped. For a server one protocol generation behind, a refused hand-over stops nothing, and the note says so. **Restart without saving** says the sessions are stopped without being saved, and a pmux server that is down says it starts from its saved workspace. If the app cannot read the saved session list back, the note says the restart reads it again before anything stops, and stops nothing only if that read fails too. With `live_update = false` it still says the sessions are stopped.
- The release text check scans archives of up to 2 GiB in total instead of 512 MiB. The macOS app archive had grown past the old limit, so the check reported the artifact as unreadable and stopped the release from publishing. When it cannot read an artifact, it now names the artifact and the reason, such as the total scan budget, the per-member limit, or an archive that could not be opened. It still fails the check.
- Ordinary mail injects no longer write a line to the daemon log. A line is written only when an inject is stuck, or skipped because it is stuck or exhausted.
- A progress report (`OSC 9;4;state;percent`, as sent by ConEmu and Windows Terminal style tools) no longer raises an attention notice such as "4;1;50" for the pane. Other `OSC 9` messages, including ones that start with 4 such as "4 files changed", still raise attention.
- The update check, `pmux versions`, `pmux restart --plan` and `pmux plugin pending` now stop at a deadline, together with everything they started, so a probe that hangs can no longer hang an update or its dialog.
- **Skip and continue** in the update's session-server dialog no longer stops the pmux server. The rest of the update only hands sessions over: a server that came back while the dialog was open is handed to the new release, and if it refuses, the update is deferred and the server keeps running. **Restart without saving** still ends the sessions.

## [0.3.90] - 2026-12-04

### Added

- `pmux resume set -- COMMAND [ARGS...]` records the command that restarts a pane's program after a pmux restart, so a hook or script can register one without writing the OSC 7577 report itself. `--cwd DIR` sets the directory, `--pid PID` names the program's process, and `pmux resume set --clear` removes the record. The report uses the pane's own token, and the server checks it like any other report. `docs/program-resume.md` has a guide for agent and tool authors.

### Fixed

- The activity monitor loads fonts between frames in large pixel panes. If a worker times out, the same view redraws on the next tick without repeating the last key. A damaged bundled plug-in archive is restored on the next catalog read.
- On Linux, a valid `pmux resume set` report could be discarded as the reporting process exited, leaving the pane without its restart command.

## [0.3.89] - 2026-12-04

### Changed

- `pmux restart`, `pmux update`, the app's **Restart…** and the macOS updater keep running sessions running: they hand them to the new pmux server, with the same programs, screens and scrollback, instead of leaving the server on the old version. When the new server refuses, the sessions are saved, the old server stops in order and they come back with their layouts and scrollback, their programs started again. A new server that does not answer within 20 seconds is left running with the sessions on macOS and Linux, where it may still be taking them over, and the restart says so. The restart is deferred only when both fail, with the reason. `live_update = false` skips the hand-over and restores instead. A server one protocol generation older is only handed over: when it refuses, or live updates are off, its sessions keep running and the restart is deferred. The receipt names the sessions that kept running, the ones restored and any that did not come back.
- **Review Update**, the Linux and Windows update notice and **Restart now** on the Plug-ins page no longer ask for confirmation when live updates are on: the running sessions move to the new pmux server and keep running, and the dialog shows the progress. If the hand-over cannot happen, nothing is stopped and the dialog asks, with the reason. With `live_update = false` they still ask.

### Fixed

- **Go to directory** (Ctrl+Shift+H, Cmd+Shift+G on macOS) no longer looks frozen after it opens on macOS and on Linux X11. The keys always worked, but moving the selection, typing or opening a folder did not reach the screen, because the window redrew only what the terminal had changed. Every open dialog, picker or modal menu now redraws the whole window, and so does every move of a pane-header drag, so its chip no longer leaves copies behind.
- `pmux up` no longer reports "server exited during start — stopped unexpectedly" when the server it found was still going away, for example right after a failed live update. The supervisor starts a new server, and `pmux up` now waits for it.
- Opening a Space, or any `pmux` command, no longer says "pmuxd exited while this client was connected" when the server is still running. The server serves up to 256 control connections at once instead of 64: every agent's mail watcher and every attached window holds one, and a second window that attached every session used to push a busy desktop past the limit, so the next command was cut off. A connection over the limit is now told so ("pmuxd is serving its limit of 256 control connections; close idle clients…"), and a connection that closes while the server is still running names its process and log instead of reporting an exit. `PMUX_MAX_CONTROL_CLIENTS` sets the limit (1 to 4096).
- The pmux server's log no longer grows without end. Past 32 MiB it moves to `pmux.log.1`, replacing an older copy, both when a new server starts and every minute while one runs. A pane with mail and no agent logs that once per new letter instead of once a minute while the letter waits.
- The Spaces sidebar hover highlight moves with the pointer between rows and the New tab, New space and Commands buttons. On macOS, and anywhere the frame was repainted in part, the first highlight could stay lit while the pointer moved on, and the row under the pointer stayed dark until the pointer left the sidebar.

## [0.3.88] - 2026-12-02

### Fixed

- The Spaces sidebar hover highlight follows the pointer from row to row and clears when the pointer leaves the sidebar. It used to stay on the first row it lit.
- The launch splash wordmark no longer freezes or stutters halfway through lighting, which could leave only the first letters solid and the rest faded. This showed up intermittently on both macOS and Windows when the first paint was late or overran a frame. The intro now keeps requesting and presenting frames until it has settled. A restore countdown sitting behind the splash no longer drops that wake, and it also does not keep the host waking every millisecond.
- The chrome repaints when something that shows in it changes. Ctrl+Shift+B changes the chrome color again, and the Spaces tree, its collapse state, the space rail and the bar and tab text show a change right away instead of waiting for the next unrelated repaint. Every field of the window state is now classified as painted or not, so a new one cannot be added without saying how a change to it reaches the screen. The Spaces header's expand-all and collapse-all icon now matches the tree it sits above, where it used to show the state from the frame before.

## [0.3.87] - 2026-12-02

### Changed

- The sessions come back after a crash even when start at login is off. A daemon its supervisor started (the default since the server is supervised) now saves its workspace and starts from it, as a daemon with start at login on always has; start at login only decides whether the server starts when you log in. After a plain stop, the next `pmux up` brings the sessions back too. If the supervisor adopted a daemon that never kept the workspace current and it crashes, an older Save and stop is moved to `workspace-set-aside-<time>.json` instead of being restored.

### Added

- The app keeps working with an older pmux server instead of failing on a newer request. It asks the server which protocol generation and features it has, in the background when the server comes up. A feature the server lacks is turned off with one notice: Go to directory on a server older than 0.3.84 says so at once instead of waiting. A server that speaks another generation shows the server card naming which side to update, and no feature notice. `pmux doctor` prints the server's generation and any features it lacks.
- The pmux server saves before the system ends it: SIGTERM and SIGHUP (logout and power-off on macOS, a service stop or shutdown with systemd, a plain `kill`), a systemd-logind shutdown inhibitor on Linux that is held only until the save is written, and the session-end message on Windows. The layout and every pane's scrollback come back with the next restore. See [Saving when the system ends the server](docs/login-restore.md#saving-when-the-system-ends-the-server).
- The server keeps a rolling layout history: a copy of the saved workspace at most every 15 minutes, the newest 48 kept. `pmux workspace snapshots` lists them and `pmux workspace snapshots restore ID` makes one the saved workspace. See [Layout history](docs/login-restore.md#layout-history).
- The pmux server now runs under a supervisor by default, on macOS, Linux and Windows. `pmux up` and the app start it through the login service when one is registered, otherwise through `pmux login supervise`, and a server started some other way is adopted. After a crash the server comes back within seconds with the saved workspace, and the app shows a notice that does not take focus, such as "Server restarted after a crash at 6:06 (too many open files); 126 sessions restored". Restarts back off from 1 to 30 seconds and stop after 5 quick crashes in a row. `pmux up` and `pmux restart` then print the cause and the server's last log lines, and the app's server card shows the cause. See [Crash supervision](docs/login-restore.md#crash-supervision).
- The pmux server can stream a pane to a terminal in a web page over one connection, with binary frames instead of JSON lines. The page gets the screen state, then output, size changes and the exit status, and can type, resize, acknowledge output and ping. Typing takes the pane's input lease and gives it back after 750 ms idle, and another client's lease is reported instead of keys being lost. A page that falls more than 1 MiB behind catches up from a fresh screen state. A screen state sent to a page carries the newest 1,000 scrollback rows, so catching up stays small however long the pane's history is. Servers report the stream to clients that ask which features they have. See [the binary pane stream](docs/control-plane.md#binary-pane-stream).
- The activity monitor's footer, keys panel, command picker and removal prompt show the keys you bound: moving `quit` to `z` makes the footer read `z quit`. Keys you did not rebind keep their usual labels. Plug-in views get this from the new `pmux:keys/bindings` interface. The activity monitor package is now 1.6.0 and needs a core that offers that interface.

### Fixed

- Typing shows on screen sooner. The pane output path no longer waits on a 4 ms polling timer: it wakes as soon as output arrives, repaints only the cells that changed, and commits an idle frame right away while a burst of output shares one frame. In a measurement of the server and a CPU buffer, the time from a keystroke to the paint dropped from about 4.1 ms to 0.07 ms. Through a real Wayland compositor the gain is smaller, about 0.2 to 0.3 ms per key, with fewer and smaller commits.
- `pmux` stops quietly when whatever reads its output stops early, as `pmux ls | head` or `pmux ls | grep -q` does. It used to panic with `failed printing to stdout: Broken pipe`, or report `Error: Broken pipe` from `pmux save-buffer PANE -`. A command that only reads, such as `pmux ls`, `pmux save-buffer PANE -`, `pmux plugin list` or any `--help`, now exits with success, so the pipeline passes under `set -o pipefail`. A command that changes something, such as `pmux new`, `pmux update` or `pmux uninstall`, ends on SIGPIPE as other command-line tools do (a shell reports status 141), so a run cut short does not report success. A broken connection to the pmux server is still an error.
- Typing works again after the pmux server restarts under an open window. After Save and stop then Start, or a crash and restart, a Space pane showed the restored session but dropped every key typed into it: the pane's output reconnected to the new server but its input stayed on the old connection. The input now reconnects too, scoped to the pane's Space as before.
- The activity monitor's removal prompt says which key answers it when its usual keys are unbound: `q cancel` when Esc and `n` are unbound, or that no key answers when quit is unbound too. Its line used to be empty. The activity monitor package is now 1.6.1, and the bundled plug-in catalog is pmux-plugins-v1.7.0.
- A floating pane, including its title, border, and Dock button, stays above every tiled pane. Clicks on the area it covers reach the floating pane.
- The space and session line in a terminal attach sits on its own row above the grid. The pane is one row shorter, so that line no longer covers the first row or the cursor.
- A floating pane can be resized from any edge or corner, or with the resize keys while it is focused. The size stays inside the window, is saved with the workspace, and comes back on the next launch.

## [0.3.86] - 2026-11-30

### Added

- The activity monitor's keys can be rebound under `[key_contexts."plugin.org.moonbase.activity-monitor.<view>"]`, for the `main`, `block` and `ascii` views. The defaults are the keys it used before; see [the monitor's keys](docs/activity-monitor-ui.md#keys). A key with Ctrl, Alt or Super held no longer acts as the plain key, and Left, `h` and Backspace now also cancel a removal prompt. The activity monitor package is now 1.5.0.
- A plug-in key action matches a typed character the same way whatever Shift the terminal reports: an uppercase letter is Shift plus that letter, and a symbol such as `?` is its own glyph.

### Fixed

- `pmux plugin update`, `pmux plugin discover --refresh` and the one-step plug-in update work again. They stopped with "no usable release" once the list of published releases grew past 4 MiB. The plug-in catalog is now looked up a page of 30 releases at a time, and a reply that is too large is reported as too large.
- A stopped plug-in manager releases its journal lock right away, so the next one starts even while a process launched at that moment still shares the lock file. Before, it could fail with "another manager owns this plug-in journal".

### Tests and documentation

- The full plug-in runtime proof no longer reads the live plug-in catalog: on macOS and Linux a stand-in serves an empty published catalog to the one-step update, and Windows skips that step. It also expects the activity connector's wait tool.

## [0.3.85] - 2026-11-29

### Added

- The keys of Settings, the Space rail and sidebar, tab and Space renames and the Space panel's fields can be rebound under `[key_contexts.<name>]`, and `[keys]` entries take a `when` condition (`||` joins alternatives). On macOS the Cmd and Option line-editing keys are terminal bindings you can move. The defaults are the keys they used before. See [docs/config.md](docs/config.md#keys-that-act-in-one-part-of-the-app).
- Mouse gestures can be rebound under `[key_contexts.pointer]`: opening a link (Ctrl+click, Cmd+click on macOS), the pane menu (right-click) and the Shift override that lets the terminal select while a program reads the mouse. The defaults are the gestures used before.
- Plug-ins can declare key actions for their views (manifest version 2), and you can rebind them under `[key_contexts."plugin.<plug-in id>.<view>"]`. A view asks which action a key triggers through the new `pmux:keys/actions` interface, which changes no existing plug-in contract.

## [0.3.84] - 2026-11-29

### Added

- **Go to directory** (**Ctrl+Shift+H**, **Cmd+Shift+G** on macOS) lists the folders around the focused pane's folder. Type to filter, then press Enter for a new tab there or Alt+Enter for a split. See [docs/config.md](docs/config.md#go-to-a-directory).
- `pmux space add NAME --name N --cwd DIR` starts the new session in `DIR`.
- The keys inside the command palette, menus, pickers, find, the tab overview, the dialogs and the startup prompts can be rebound in the config under `[key_contexts.<name>]`. The defaults are the keys they used before. See [docs/config.md](docs/config.md#keys-that-act-in-one-part-of-the-app).
- The terminal's own keys (selection marking, smart Ctrl+C copy, the Shift+Insert paste fallback, the find fallbacks and `/` while scrolled back) can be rebound under `[key_contexts.terminal]`, and the macOS Undo, Redo, Cut, Hide, Hide Others and Minimize shortcuts under `[key_contexts.macos_menu]`. `[[key_sends]]` binds a chord that sends up to 16 fixed bytes to the program.

### Changed

- A reserved terminal key, such as Ctrl+C, can now be bound in `[keys]` by writing `{ chord = "ctrl+c", confirm_reserved = true }`. The app prints a warning, and the terminal no longer gets that key. Without `confirm_reserved` the binding is refused, and the message says what the key does: Ctrl+C interrupts, and copies a selection only when `smart_ctrl_c` is on.
- While the tab overview is open, its cards stay live without repainting the window on every byte of output. Cards refresh at most every 100 ms, and the selected card's preview at most every 250 ms. With reduced motion, the cards are a snapshot taken when the overview opens or the selection moves.

### Fixed

- In **Settings > Keybindings**, Escape now cancels key capture and leaves the binding as it was. A key that cannot be bound on its own, such as a plain letter, now says why instead of being ignored. Escape with Ctrl, Alt or Super still binds.
- In **Settings > Keybindings**, a key with no chord name, such as a media key, is now refused during capture. With a modifier held it used to bind a different chord (Ctrl+Play/Pause became Ctrl+/). Other unbindable keys get a short reason, and a typed space binds as the Space key.
- When creating or opening a Space fails, for example because a session name is taken, the message shows the reason pmux gave even on a busy machine. It sometimes showed only the exit status.

### Tests and documentation

- `PRISMATTYC_LAUNCH_TIMING=1` makes the app print when it starts, when each window appears and when each window shows its first frame. `tests/native/launch-timing.py` uses it to measure launch time with and without a running pmux server, and for a second window.
- The restore replay test, the mail daemon-exit test and the native socket failure fixture no longer depend on timing.
- The keyboard-flag and plug-in system documentation was corrected.

## [0.3.83] - 2026-11-28

### Added

- On Windows, each new pane's console and program run in their own pane holder, so they can outlive one pmux server. This is the default. `pty_holder = false` in `[mux]` keeps the pane inside the server. **Settings > Multiplexer** calls the switch **Next new pane**.
- `pmux dir list` prints the directories in a folder, or in a pane's working directory, as versioned JSON. A folder picker can use it to list folders on the machine that runs a pane, and it works the same over SSH for remote panes. See [docs/mux-cli.md](docs/mux-cli.md).

### Changed

- A pmux server update on Windows hands those holders to the new server, so the programs keep running with their screens. A pane whose holder cannot be reached comes back from the saved workspace. An update that includes a pane without a holder restarts instead.
- On macOS and Linux, **Save and restart** says the sessions keep running when the new pmux server takes them over. If that hand-over does not work, they come back from the saved configuration and unsaved work inside programs is lost.

### Tests and documentation

- The restore-release worker test waits for the window wake before it checks that flag.

## [0.3.82] - 2026-11-28

### Added

- **Settings > Multiplexer** shows the pmux server state. Stop asks for a second confirmation and shows how many sessions will be saved. Start brings the saved sessions back. The Running badge shows live session and Space counts when available.

- A floating pane has a **Dock** button in its title row. The new `float_pane` key (**Ctrl+Alt+Shift+F** by default) floats the focused pane, and pressing it again docks the floating pane from any pane. It is in the command palette, `--list-bindings` and the pane menu. Right-clicking the tile under a floating pane also offers **Dock pane**.

### Changed

- After a live update, **Update and restart** reports which sessions kept running and lists any that are missing afterward.

### Fixed

- **Restore workspace** at launch brings a floating pane back as an overlay. It used to come back docked.
- A pane no longer shows "new output" for output the app caused itself, such as a shell redrawing after the app resized or reattached it.
- After a failed server start, the recovery card appears as soon as the launch splash is dismissed. Its buttons then accept input.
- **Start fresh** keeps the window responsive while releasing the saved Space's sessions and shows any sessions it could not release. Pressing Esc while the server is starting shows that Start fresh is queued.

### Tests and documentation

- The attach tests cover slow server startup and verify that an interactive attach exits if a different server takes over its socket. The documentation explains when attach retries and when it exits. The launch tests check the restore countdown at its exact deadline.

## [0.3.81] - 2026-11-28

### Added

- **Attach running session…** opens a picker of every live session, grouped as not in a Space, in this Space, in other Spaces and already open, with pane count and owner. Enter opens the session in a new tab here and it joins this Space; a session owned by another Space first asks before moving; an already open session gets focus; Shift+Enter opens it in a new Space. It is in the command palette (`attach_session`, unbound by default), on the Space chip menu, and on a right-click of **+ New tab**.
- **Update and restart** has a **Stop the pmux server…** row. A second Enter saves the running sessions and stops the server (`pmux stop --save`); while it is stopped the row, the server card and the palette start it again and bring the saved sessions back.
- On macOS and Linux an interactive `pmux attach` reconnects after a live pmux server update, to the same pane, and resumes keyboard input.

### Changed

- When the pmux server is down, a window without a local shell shows one card instead of an error in every pane: **Start the pmux server**, the reason and **Try again** after a failed start, or progress while it starts, each with **Open a local shell**. A gap under 2 seconds, such as a restart, shows nothing. A failed start at launch now opens the window with this card instead of quitting.
- The launch splash shows on the first window even when sessions are already running or a workspace is restored. Dismissing it leaves those sessions as they were, and the restore countdown starts then. Later windows, the config editor, and completing an update still skip it. An explicit program, `--no-splash`, `PRISMATTYC_NO_SPLASH`, and `splash = false` still hide it.
- **Esc** on the launch choice keeps the fresh window and releases the saved Space's running sessions. Those sessions keep running and can be attached again. The Space stays on the rail. Enter, and a countdown that ends with no key, still restore the Space.

### Fixed

- `pmux attach` from a shell inside a Space no longer fails with "space ownership could not be verified".

## [0.3.80] - 2026-11-28

### Added

- On macOS and Linux, **Save and restart** keeps the programs in your sessions running through a pmux server update. The new pmux server takes over every pane in the same process, with its screen and scrollback, and app windows reconnect to it. If the new server cannot take the sessions, or does not start, the update restarts them as before and they come back from the saved workspace. `live_update = false` in `[mux]` turns this off. A `pmux attach` in another terminal still ends when the server changes. Windows is unchanged.
- A pane can be lifted into a floating overlay from its menu and dragged inside the window. Dock puts it back in the tile. The overlay is saved with the space and shown again the first time that space's layout opens; a later move stays where it is. One pane stays tiled. The server's pane tree is unchanged.

### Removed

- The windowed host (`prismattyc-host`) no longer has the experimental rich mode: it does not paint overlays or a docked workspace that an app sends, and the `rich_focus` key action is gone. A `rich_focus` binding left in a config file is ignored with a warning. `--experimental-rich` and `PRISMATTYC_EXPERIMENTAL_RICH` are still accepted for one release, print a notice, and only turn on native sessions, as `--experimental-native` does. The render-status JSON no longer has the `workspace_layout` and `experimental_rich` fields.

## [0.3.79] - 2026-11-26

### Added

- Programs can tell the pmux server how to resume them after a restart, with the OSC 7577 program resume protocol. On Linux and macOS each local pane's first process gets a random `OSC7577_TOKEN`; a program writes a report signed with it, and the pmux server keeps the reported command and directory with the saved workspace. When it restores the pane after **Update and restart**, `pmux restart` or a login restore, it runs that command in the pane's shell instead of guessing from the process list, falling back to the old way when there is no usable report. Reports with a wrong signature, a stale time, or an owner outside the pane are ignored or refused, and every report is ignored while the pane holds a process of another user, a sandboxed process (macOS sandbox, Linux seccomp) or, on Linux, one with another root directory or namespace. A record is resumed only when its command is the program its owner was really running (checked against the process, and for a bare name against the restored shell's `PATH`), and that program is trusted: by default common editors and Git interfaces, set with `[mux] resume_trusted`. Each argument reaches the program unchanged; it is never turned into shell text. A pmux server running as root takes no reports unless `[mux] resume_allow_elevated = true`. Windows keeps the old restore. See `docs/program-resume.md`.

### Changed

- Experimental native terminal sessions and images have their own switch, `--experimental-native` or `PRISMATTYC_EXPERIMENTAL_NATIVE=1`, and no longer need rich overlays turned on. `--experimental-rich` still turns native sessions on too for this release; after that it turns on only rich overlays. Both stay off by default.
- **Restart now** on the Plug-ins page, and the update notice, list the running sessions and confirm **Save and restart** in that same step. **Restart when idle** waits until the last session ends, then restarts the pmux server so a pending official plug-in can apply. It remembers the release and the pending official plug-ins that were confirmed, restarts only if those are still waiting, and is withdrawn by **Cancel** or by a completed restart. When a release will be installed, the dialog names that version. **Update and restart all components** in the command palette still opens the full review. The server program is still named `pmuxd`.

### Removed

- The classic terminal host (`prismattyc`) no longer has the experimental rich mode: it does not answer capability queries or paint overlays that an app sends. `--experimental-rich` and `PRISMATTYC_EXPERIMENTAL_RICH` are still accepted for one release and only print a notice that they are ignored. Output from such apps is unchanged: their capability messages never reached the screen before and still don't.
- The daemon (`pmuxd`) and `pmux-attach` no longer have the experimental rich mode: daemon panes do not answer capability queries or keep overlays, a docked workspace or semantic copies, and attach no longer paints them or sends rich focus, input or copy requests. Ctrl+Shift+G and Ctrl+Shift+C now reach the program in the pane like any other key; before, attach kept them for rich mode, and with rich off it dropped Ctrl+Shift+C. `pmuxd --experimental-rich` and `PRISMATTYC_EXPERIMENTAL_RICH` are still accepted for one release and only print a notice that they are ignored. An older `pmux-attach` that still sends a rich request gets a clear "rich mode was removed" error, and older and newer daemons and attach clients still read each other's pane text.

## [0.3.78] - 2026-11-26

### Added

- The settings **Plug-ins** page says when an update installed newer official plug-ins that wait for a daemon restart, names each one with the version it changes from and to, and offers **Restart now**, which opens **Update and restart** at **Update and restart all components**, so Enter reviews the running sessions before the daemon restarts. `pmux plugin pending` lists the same.

### Fixed

- A Kitty graphics delete that also frees image data (an uppercase `d=` value) now frees only the images it names or whose placements it removed. Before, it also dropped every other uploaded image that was not placed yet, so one program cleaning up its own image could erase images another program had uploaded to place later. The activity monitor's pixel check at startup sends such a delete, so opening the monitor no longer clears those uploads.

## [0.3.77] - 2026-11-25

### Added

- The activity monitor draws in Graphite mode wherever the terminal shows pixels: proportional type, state chips in the header and on flagged rows, keycaps in the footer, and the selected row as a list row with its state icon. Terminals without pixels, and `p` with pixels turned off, get the same layout in cells, with chips and keycaps drawn as cells. The pane keeps the text under the pixels, so copying, search and saved pane text still read the monitor. When a frame does not fit the plug-in frame budget, the whole frame is drawn in cells instead of a mix of the two. Graphite text uses fonts bundled with the plug-in, whose licenses ship in the package. The monitor opens in cells and switches to Graphite on its next frame, once those fonts are loaded, so it never opens blank. Graphite text uses compact copies of Inter and JetBrains Mono that cover Latin, punctuation, arrows, symbols, box drawing and shapes; other characters, such as Greek, Cyrillic or emoji, draw as a missing-glyph box in Graphite mode and as text in cells. The activity monitor package is now 1.4.0.
- Plug-in frames can hold up to 256 tiles and 6 MiB, up from 32 tiles and 2 MiB, so a full-pane Graphite view fits at the default macOS cell size. The view interface is unchanged. A plug-in reads which limit applies from the frame budget its host grants, so a new plug-in on an older core keeps to 32 tiles and 2 MiB; the activity monitor then draws in cells.
- The activity feed records a metadata-only mail event when a letter is stored, and it accepts a metadata-only room event on the existing publish path. The signed webhook delivers each of those events immediately. The activity connector adds `pmux_activity_wait`, which returns as soon as a matching event is already queued and otherwise waits at most one bounded timeout. The read grant still covers these events. The published activity read contract is unchanged, and the wait uses an arrivals contract in the same package. A wait scans past the first retained page, so a matching arrival later in the feed is returned. A later wait passes the cursor from the previous result and does not return that match again. Letter and room text stay out of the feed.

### Changed

- The settings **Plug-ins** page shows each plug-in's installed version and state (enabled, disabled, update available, failed, incompatible), has one row per permission in plain words with the manifest's required ones pre-selected, and updates a plug-in in one step while keeping its granted permissions (a plug-in you turned off stays off). New command-palette commands check for plug-in updates and update plug-ins (**Update and enable**: enabled plug-ins move to the new version; ones you turned off stay off and can be enabled from their detail page). `pmux plugin update [ID]` does the same from the command line, `pmux plugin enable` without `--allow` grants what the manifest requires, and a refused permission scope now lists the valid ones.
- The activity monitor follows the Prismattyc theme. Its background, text, dim text and dividers come from the theme's own background and text colors, the selected row and focus mark from its blue, and working, waiting and failed seats from its green, yellow and red, in cells and in Graphite mode. A theme change shows on the monitor's next frame, within a quarter of a second, without reopening it. `pmux plugin run --theme dark|light` still picks a fixed palette, and outside Prismattyc the monitor keeps choosing its dark or light palette from the terminal background. Plug-ins get the host's theme through the new `pmux:theme/colors` 1.0.0 interface.

## [0.3.76] - 2026-11-23

### Fixed

- On Windows, uninstalling after **Update and restart** no longer leaves an empty `bin` folder in the install location. Stopping the daemon now closes each session's console, so its console host exits too, and the daemon no longer keeps the folder it was started from in use. A new daemon started from the install folder opens its first session in your home folder.

## [0.3.75] - 2026-11-23

### Changed

- Agent panes resume the same conversation after the mux restarts instead of starting a new one.

### Fixed

- Credential prefixes used to hide access tokens in command summaries are stored as separate strings. A release build no longer contains one token-shaped value made by placing those prefixes next to each other. The recognized token formats are unchanged.

## [0.3.74] - 2026-11-22

### Changed

- The update-available notice no longer shows the whole changelog. On macOS the alert shows the version, up to three one-line highlights and how many more changes there are, and **Release Notes** opens the full notes in the browser and returns to the alert. On Linux and Windows the notice names the version and its top change, and **Restart to update** has a **Release notes** link to the same page.
- The activity feed and monitor now also hide credentials that are not behind a label in a command summary: the password in a URL such as `https://user:password@host`, the `user:password` value of `curl -u` or `--user`, the value after `Basic` or `Digest`, well-known access token formats, long random keys (including a signature inside a query or header value), and pasted private key blocks. Ordinary commands, paths, commit hashes and `user@host` addresses are shown as typed.

### Fixed

- Screen readers and accessibility clients on macOS can find and press the app's own controls. Tabs, Spaces (in the sidebar, expanded or collapsed), the Arrange buttons, the focused pane, the restore prompt and the command palette now report the rectangle they are drawn in; before, every one of them was reported as offscreen.
- Updated `url` to 2.5.9 to address an advisory about a stack overflow on nested `blob:` URLs.

## [0.3.73] - 2026-11-21

### Added

- Experimental native terminal grids and uploaded images for direct local PTY applications on supported Linux and Apple Silicon macOS hosts, enabled with `--experimental-rich`. Native content supplies rendering and text readers; release, resize or lease expiry restores the retained ANSI terminal. The feature remains off by default.

### Changed

- `pmux update` (and `prismattyc update`) is now the one update command: it installs the newest release, includes its official monitor launcher on Linux and Windows, restarts what can restart without stopping a session, and prints one receipt that names anything left waiting and what to do next. `--no-restart` installs without restarting. `pmux update --json` keeps its install-only report; add `--restart` or `--no-restart` for the complete update with a JSON receipt. On Linux and Windows, clicking the update notice opens the **Restart to update** review, and **Update and restart** in the app also includes the monitor launcher.
- Every dialog, picker and modal menu (the command palette, settings, the theme picker, Transparency, Update and restart, confirmations and the rest) now dims the app behind it and blurs it slightly, so the dialog stands out. The backdrop fades in; with `reduced_motion = true`, or the system's Reduce motion (macOS), Animation effects off (Windows) or GNOME animations off, it appears at once, and with the system's Reduce transparency (macOS), Transparency effects off (Windows) or GNOME's high-contrast theme it dims without blurring. On a very large window, or where the blur would slow the frame, it only dims. Clicking outside a dialog works as before.
- **Update and restart** shows each step of the restart (saving or stopping the sessions, stopping the old daemon, starting the new one, checking the restored sessions, reconciling the official plug-ins, the MCP adapter and the relaunch), and the relaunched app continues the same progress: it opens the windows, then shows **Update finished** with each step's outcome until you close it. A failed update shows the same list with the step that failed. A session started while the dialog is open now fails on **Checking the sessions** by name. `pmux restart` prints the same steps on stderr, and `pmux restart --progress` reports them as progress lines; `pmux update` also prints its verify and install steps.

### Fixed

- `pmux update` no longer says Updated and exits 0 when official plug-in reconciliation failed. The receipt names each failure and the command exits non-zero.
- An open app window with nothing to draw stopped renewing its registration, so `pmux restart` and **Update and restart all components** skipped it as if no window were open. Windows now renew it while idle, and `pmux restart` reports a window from an older release that stopped answering as `idle` instead of leaving it out.
- **Restart components** no longer fails with "expected" the newest release's version when the installed Prismattyc is newer than that release; it restarts on the installed version.
- On Linux and Windows, a key held while a window gains focus is no longer applied twice. One Escape pressed as the app reopened after an update closed both the update dialog and the result notice under it.
- **Update and restart all components** now restarts every open Prismattyc app process, not only the one you used, and the result lists any window that is still on the previous version with the exact next action. `pmux restart --host` accepts `--except-pid` to leave one app process for last.

## [0.3.72] - 2026-11-20

### Added

- **Update and restart** shows the update's progress in the Restart to update dialog: bytes downloaded of the whole release, each component as it is verified, the install step, and each component as it restarts, with what happens to your sessions. If the update fails, the dialog keeps the failed step and its error and offers **Check again** or **Close**. `pmux update --progress` reports the same stages on stderr for other tools.

### Changed

- **Save and restart** in **Update and restart** now brings your sessions back by itself. The restarted daemon recreates them with their IDs, split panes, working directories, Space ownership and scrollback, and starts their programs again, so the relaunched app reopens your tabs without a second **Restore sessions** question. The result names the sessions that came back and any that did not. A restored pane starts the new program's output on a new line below its saved output. `pmux up --restore-workspace` starts the daemon from the saved workspace.

### Fixed

- A Windows install stops `pmuxd` when that executable is in the install directory or the update store, then starts the installed daemon. Signing in still leaves a running daemon alone. Setup also grants SYSTEM and Administrators access on a file whose access list is the protected user-only list written by an in-app update, so that file can be replaced. Other files and directories are left unchanged.

## [0.3.71] - 2026-11-20

### Fixed

- **Update and restart** no longer refuses to finish when macOS reports a warning about an unrelated mount, such as a Time Machine snapshot, while checking which processes still run the previous app. A real failure to inspect the app, or a warning about the volume the app lives on, still keeps the previous app.
- When the daemon starts after an update, an enabled official Activity Monitor or activity connector moves to the newer version bundled with the release and keeps its permissions. An explicitly disabled plug-in stays disabled. `pmux restart` waits for this step and lists what changed in the `plugins` entry of its JSON result. When live sessions defer the daemon restart, the entry reports `pending`; end those sessions and run `pmux restart --daemon` again.

## [0.3.70] - 2026-11-19

### Added

- **Update and restart** asks in a new **Restart to update** dialog that names the installed and new versions and offers **Save and restart**, **Restart without saving** and **Cancel**, each with a one-line note. The running sessions are counted in the footer and listed only after **Show**; **Hide** folds them again, by keyboard or mouse. It replaces the long session list above the choices.
- In the activity monitor's seat details, `Enter`, `Space` or a click expands the selected line in place so its full command or file name wraps onto the rows below, with the age, result and timing columns unchanged. `e` expands or collapses every line. It is on by default and uses the same already-redacted text as the collapsed line. `↑`/`↓` now move the selected line, and the list scrolls to keep it visible. The Activity Monitor package is now 1.3.5.
- Pasted text in an assistant pane is sent as a bracketed paste and submitted with a separate Enter after the pane's rapid-input guard. A quoted launcher path identifies the pane, and that launcher wins over a later model or prompt name.

### Fixed

- On Windows, **Update and restart** no longer stays on the daemon restart step after the update installs: the new daemon kept a copy of the app's output pipe, so the app never saw the restart finish. The app now reads command output from private files, and `pmux` no longer hands its standard handles to the programs it starts unless they ask.
- A restored session of a supported coding agent that was started with a query resumes its latest conversation instead of running the query again, and keeps its conversation selector, profile, provider, model and permission options.
- This release embeds official plug-in catalog 1.3.5, which adds activity-monitor 1.3.5 and keeps the earlier packages.
- Updated Wasmtime to 36.0.21 for the November advisories.

## [0.3.70-rc.1]

Release candidate for 0.3.70, with the [same changes](#0370---2026-11-19).

## [0.3.69] - 2026-11-18

### Added

- On Linux and Windows the app checks for a new release on launch and daily, and shows a short notice when one exists. The notice only names the version and points to **Update and restart**; it never installs anything or stops a session. It is shown once per version, appears in Recent messages, and follows `automatic_update_checks`. It is hidden only by `toasts = "off"`.

### Changed

- The activity monitor derives every seat's state from one rule. A seat is stuck only when its turn is in flight and neither an event nor pane output has followed for five minutes, so a seat whose hooks keep reporting no longer shows `stuck` beside a working lane. A finished turn settles to `idle` after five quiet minutes, and the lane always ends in the row's state.
- `stale` now means a seat's source has gone quiet (its host is disconnected or its session snapshot is old), not that the seat is quiet, so a seat waiting for input is no longer stale after 30 seconds.
- Medium and wide monitor layouts show each seat's source, and the event column shows the report the state comes from (or `no events`) instead of echoing pmuxd's snapshot or runtime events, which could contradict the row's state. A row's age is the time since its last progress.
- The Activity Monitor package is now 1.3.4 so its updated sources have a new immutable archive identity.

### Fixed

- This release embeds official plug-in catalog 1.3.4, which adds activity-monitor 1.3.4 and keeps the earlier packages.

## [0.3.69-rc.1]

Release candidate for 0.3.69, with the [same changes](#0369---2026-11-18).

## [0.3.68] - 2026-11-17

### Changed

- The activity monitor shows a seat whose agent has exited as `no agent` instead of `idle`, and `x` hides that row without stopping its session; the row returns if an agent starts there. `R` rescans the live panes on demand.
- `stuck` now means a turn started and nothing happened for five minutes. An agent that finished its turn and waits for mail shows as `idle`.
- The `unknown` row for events with no seat disappears five minutes after its last event.
- The Activity Monitor package is now 1.3.3 so its updated sources have a new immutable archive identity.

### Added

- The macOS app menu has **Restart…**. It previews what `pmux restart --plan` reports, saves a session configuration snapshot, then runs `pmux restart` without stopping any session. **Roll Back Last Update…** now saves a snapshot first too.
- A seat can set, clear, and show its current ticket with `pmux activity ticket`. `activity-emit` attaches that marker to the seat's activity events.

### Fixed

- A cursorless activity poll returns the newest retained page and the current session snapshot. The poll and recent results accept event detail and the session fields the feed already publishes. A poll that still fails names the schema path or the query error. The connector package is 1.0.2.
- This release embeds official plug-in catalog 1.3.3, which adds activity-connector 1.0.2 and keeps the earlier packages.
- A host restart keeps each session's own name in a split tab, so restore does not attach those sessions a second time.
- Restoring a saved command that contains a line break skips that command instead of aborting the restore. Saving a session no longer records a multi-line wrapper script as a pane's launch command.

## [0.3.68-rc.1]

Release candidate for 0.3.68, with the [same changes](#0368---2026-11-17).

## [0.3.67] - 2026-11-13

### Fixed

- Fetching release metadata for the plug-in bundle sends the job's GitHub token when `GITHUB_TOKEN` is set, so a release build is no longer refused by the GitHub API's anonymous rate limit. The token is only sent to `api.github.com`, is kept out of the process arguments, and a request the server rejects is retried once without it.

## [0.3.67-rc.1]

Release candidate for 0.3.67, with the [same changes](#0367---2026-11-13).

## [0.3.66] - 2026-11-13

### Fixed

- A quiet Windows install no longer waits for the installer to time out after starting `pmuxd`. The start script now launches `pmux up` through the shell, so the install finishes when the script does.
- The Windows installer's version number can now encode releases after 0.3.64. Releases from 0.3.65 on use a higher MSI major version, so they upgrade installers built for 0.3.63 and earlier, and the ones before them keep their existing numbers.

## [0.3.66-rc.1]

Release candidate for 0.3.66, with the [same changes](#0366---2026-11-13).

## [0.3.65] - 2026-11-13

### Fixed

- The release text check accepts ordinary desktop compositor prose while still rejecting uppercase Windows machine identifiers.
- The Activity Monitor package is now 1.3.2 so its updated sources have a new immutable archive identity.
- The terminal presenter preserves split arrow and Alt sequences, delivers lone Escape without waiting for another key, and keeps an idle bracketed paste open.
- Windows updates restore a missing Activity Monitor command forwarder after verifying the installed frontend.

## [0.3.65-rc.1]

Release candidate for 0.3.65, with the [same changes](#0365---2026-11-13).

## [0.3.64] - 2026-11-12

### Added

- The Activity Monitor can remove one or all stopped sessions with confirmation. Live sessions cannot be removed, and untracked historical rows can be hidden without daemon cleanup.
- `pmux-mcp --activity-only --listen 127.0.0.1:PORT` serves the four read-only activity tools over streamable HTTP, for clients that reach the machine through a tunnel. It is off unless configured, binds loopback only, requires a bearer token from `--token-env` or `--token-file` (the file form is refused on Windows, where its access rights cannot be checked), and refuses to start together with `--as`, `--plugin` or `--supervise`.

### Fixed

- The live sidebar tab row shows a tab's fixed name; unnamed tabs keep their derived label.
- Escape closes every dialog, menu and overlay even when the platform reports it as text or only by its physical key, or while a modifier is held or stuck. The command palette, the Space picker and its delete confirmation, tab and Space rename, and the Space rail previously ignored Escape under Ctrl, Alt or Super.
- The launch splash and the command palette fit small windows. A window too narrow or short for the block wordmark shows a two-row logo, then a one-line wordmark, and the splash copy wraps or is cut with an ellipsis instead of running off the edge. A fractional display scale gives fewer columns and rows for the same pixels, so it now picks the smaller forms where it must. A short window keeps the palette's command list by leaving out its detail panel, a narrow palette drops a row's keybinding when it would squeeze the name, and the palette's footer is cut with an ellipsis.

## [0.3.64-rc.1]

Release candidate for 0.3.64, with the [same changes](#0364---2026-11-12).

## [0.3.63] - 2026-11-11

### Changed

- Attached-pane log replay no longer redraws panes when the visible content is
  unchanged.

### Fixed

- Startup waits for the helper's started marker before reading it.
- Updated rustix to 1.1.6 to address an xattr advisory.

## [0.3.63-rc.1]

Release candidate for 0.3.63, with the [same changes](#0363---2026-11-11).

## [0.3.62] - 2026-11-10

### Fixed

- The activity monitor package is now 1.2.0, so the block and ASCII graph views and the braille default are not hidden behind an older 1.1.0. The daemon moves an enabled default plug-in that sits on an older version than the bundled one to the bundled version at start, keeping its grants; a disabled plug-in stays disabled. `pmux-activity-monitor` falls back to the default view, with a note, when the installed package lacks the requested graph view. CI now refuses plug-in sources that change under a version the pinned bundle already holds, and release branches and tags refuse a source version the pin does not hold.
- This release embeds the official 1.2.0 plug-in catalog, so core builds ship activity monitor 1.2.0 and keep earlier packages for rollback.

## [0.3.62-rc.1]

Release candidate for 0.3.62, with the [same changes](#0362---2026-11-10).

## [0.3.61] - 2026-11-10

### Fixed

- Activity hook observation now shares one two-second deadline across stdin and the activity exchange.
- `pmux mail watch` and connected clients now distinguish a quiet mailbox from a daemon that exited, and return promptly when the daemon stops.
- Escape closes the pane menu and control panel even when a modifier appears held, the menu has no rows, or the platform reports Escape as a control character. The host also clears held modifiers when its window loses focus.

## [0.3.61-rc.1]

Release candidate for 0.3.61, with the [same changes](#0361---2026-11-10).

## [0.3.60] - 2026-11-08

### Changed

- The activity monitor uses braille graphs by default. Settings, `activity_graph_style` and `--graph-style` can select braille, block or ASCII; `TERM=dumb` selects ASCII.

### Fixed

- On Windows, Update and Restart relaunches saved agent commands from the current executable after an updater renames the running executable, instead of leaving agent panes as bare shells.

## [0.3.60-rc.1]

Release candidate for 0.3.60, with the [same changes](#0360---2026-11-08).

## [0.3.59] - 2026-11-07

### Added

- The command palette has an `activity_monitor` entry that opens a Space named Activity Monitor, or switches to it when it already exists. The Space holds one session running the activity monitor. The monitor starts again when it was quit. `pmux space monitor` does the same from a terminal. The entry has no default shortcut; bind one with `activity_monitor` under `[keys]`. `PMUX_ACTIVITY_MONITOR` overrides the monitor path. Opening it on a fresh install installs and enables the two activity plug-ins with the local read grant, and no other grant.
- Plug-in views get mouse input. The plug-in API is now `pmux:plugin@2.0.0` and the view interface `pmux:view@2.0.0`, with a `mouse` event carrying a press, release or wheel turn and its cell. A new event case breaks components built for 1.x, so plug-ins built for 1.x are listed as incompatible until they are rebuilt. Hosts forward presses, releases and the wheel but not pointer motion. In the activity monitor, a click selects a seat, a second click on it opens its details, the wheel moves the selection or scrolls the timeline and details, and a right-click goes back to the list where the terminal passes it through. The desktop app keeps plain right-click for its pane menu; Shift+right-click passes through and returns the monitor to its list, as does Esc. The activity monitor package is now 1.1.0 and the connector 1.0.1, both built for the new interface. An enabled plug-in whose selected package is incompatible moves to the newest bundled version that runs on this core, keeping its grants; older packages stay listed as incompatible, and nothing moves when no compatible version is bundled.

### Changed

- Session labels preserve mixed case and spaces by default. Set `allow_mixed_case_session_names = false` under `[mux]` to use the previous mailbox-address format.

### Fixed

- Blank terminal panes remain visible when switching to a previously inactive Space.
- Removing managed activity hooks restores the original provider settings shape, including absent keys, empty objects and empty arrays.

### Testing

- Release checks cover executable version agreement, sessions, mail, saved Spaces, and Update and Restart with program restoration across the supported platforms.

## [0.3.59-rc.1]

Release candidate for 0.3.59, with the [same changes](#0359---2026-11-07).

## [0.3.58] - 2026-11-05

### Changed

- The activity monitor and activity connector plug-ins are ready with no setup. The first time a daemon built with the official bundle finds either one with no saved state, it installs the bundled version and enables it with local activity access only, so `pmux-activity-monitor` works in a pane on a fresh install. Disabling either one in Settings > Plug-ins or with `pmux plugin disable` keeps it off across restarts and updates. Remote endpoints still need explicit grants, and packages installed by hand still start disabled.
- The activity feed is on by default. pmuxd serves seat activity metadata without any setup, and `experimental_activity = false` under `[mux]`, in the settings panel or the config file, turns it off live. Configs that already contain `experimental_activity = false`, including ones written by earlier versions, keep the feed off. The feed carries no command text, paths, prompts, tool output or mail bodies, and monitor and query access are still granted separately in Settings > Plug-ins.

### Fixed

- Space rename, deletion, undo and pane-title changes run on a worker thread. Uncached daemon snapshots and Space directory reads also stay off the window thread.
- Start fresh saves an empty host view, so restarting the app or daemon does not reopen the previous Space. Saved Space definitions and daemon sessions remain available for explicit reopening.
- The settings panel shows the built-in default for `[mux]` keys that are not in the config file, so the first Enter on a boolean changes it.
- On Windows, opening the activity monitor no longer opens an empty console window. pmuxd now starts its plug-in worker, webhook sender and default-Space `pmux` calls without a console window.
- Restarting pmuxd with a session configuration, as Update and Restart does, no longer empties the Spaces. The restart used to stop each session while Space autosave was still running, so autosave saved every Space without its sessions. The restored sessions then belonged to Spaces whose files no longer listed them. Autosave now stays off for those Spaces from the restart until `pmux session-config restore` has put every session back.
- `pmux stop` no longer reports a failure when pmuxd exits between the check that it is running and the signal to stop it.
- Session restoration preserves pane working directories and original explicit launch arguments for ordinary programs. Known coding agents keep supported conversation selectors and options and resume without replaying startup prompts. Missing directories are reported while valid sessions restore, and partially restored Spaces stay held until a successful retry.
- Plug-in selections, grants and activity endpoints survive a reboot or logout. Each daemon keeps them in its instance directory under the data directory instead of beside its socket, whose runtime directory the system clears, and moves a journal that an earlier version kept beside the socket on first use.

### Documentation

- Documented which activity hooks and metadata fields each supported harness provides.

## [0.3.57] - 2026-11-04

This hotfix replaces 0.3.56, withdrawn because of excessive Windows pmuxd CPU
use and an Update and Restart crash.

### Fixed

- Choosing Update and Restart in the command palette keeps the app open and opens its submenu when Full Settings is enabled. Layout and Recent Messages menus also remain available.
- pmuxd no longer keeps a CPU core busy on Windows with many panes while the activity feed is on, and the activity monitor no longer times out there. On Windows, seat status takes one process snapshot for all panes instead of several per pane, and pmuxd's own session tracking takes one such snapshot per second. On every platform, activity reads within two seconds of each other share one read of the panes' processes, as long as the set of seat panes is unchanged.
- `pmux doctor` reports the running daemon version alongside the installed pmux version so an update mismatch is visible.
- Combined release checksums list only real asset names. Temporary checksum output stays outside the asset directory and the finished list replaces the old one atomically.

## [0.3.56] - 2026-11-03

Withdrawn because of excessive Windows pmuxd CPU use and an Update and Restart crash.

This release replaces 0.3.55, which was tagged but not published, and includes
its [changes](https://github.com/moonbase2090/Prismattyc/blob/v0.3.55/CHANGELOG.md#0355---2026-11-03).

### Erratum

- The published `SHA256SUMS` also names `SHA256SUMS.tmp`, which was not uploaded. Digests for the real assets are correct; skip the temporary-file entry when verifying the full list.

### Fixed

- Publication of 0.3.55 stopped because the official plug-in catalog pin was missing. Core builds now select the reviewed immutable `pmux-plugins-v1.0.0` catalog, with the same verified archive bytes across platforms.
- Release branches check for the official pin before bundle preparation. Native CI uses the same pinned bundle as public releases; unpublished guest changes use explicit candidate builds.

### Changed

- The host connects pmuxd panes and promotes them to log replicas on worker threads by default, so a slow or busy daemon no longer pauses the window while panes open. Set `PRISMATTYC_ASYNC_PANE_CONNECT=0` to keep the main-thread connect.

## [0.3.55] - 2026-11-03

### Added

- Versioned contained plug-ins for activity views and queries. Installations start disabled; enabling a plug-in selects an exact version and grants its endpoints explicitly. Settings and `pmux plugin` manage access, and workers stop when access is revoked.
- Signed asynchronous activity webhooks, time-based activity cursors, and a one-command hook installer for supported harnesses.
- The activity monitor discovers current agent sessions even when they have no recent hooks or their events have expired from history.
- Named activity seats survive daemon restarts and show whether they are working, waiting, idle, stuck, or down. Seat details show structured activity and report harness, model, and project when available.

### Changed

- The activity monitor launcher can repair its frontend on Linux and Windows without changing the six-executable core update and rollback transaction.
- Activity plug-ins must be installed and explicitly enabled after upgrading from the standalone monitor. Collection opt-in does not grant plug-in access.
- Cell glyphs and shaped emoji are rasterized once per font and reused.
- Font changes from configuration reload, zoom, and display scale load off the window event thread. Repeated changes keep only the newest pending request.
- Seat details group activity by task and pair operation starts with their results. Each action shows its outcome, available file or command, duration, and failure exit status. The details view scrolls and keeps run and operation identifiers behind the diagnostic toggle.

### Fixed

- Login restore keeps working after an agent harness updates itself by resolving a saved stable command through the restored shell's `PATH`.
- Reopening a saved Space keeps its restored panes when a snapshot refresh arrives during restore.
- Hook installation and removal reject settings files larger than 1 MiB without changing them, including when a file changes during an atomic update.
- macOS app signing signs the main executable after the helper binaries.

### Development

- Windows builds cover every workspace target with clean compiler lint checks.
- Native grid protocol types and performance baseline probes prepare for future native rendering work.
- CI checks published package links and external links, and makes pane template and daemon readiness tests more reliable.

## [0.3.54] - 2026-11-01

### Added

- An opt-in activity feed: set `experimental_activity = true` under `[mux]`, in the settings panel or the config file, and the running pmuxd starts serving seat activity metadata within a second, with no restart. Setting it back to `false` stops the feed and discards its history. It is off by default and carries no command text, paths, prompts, tool output or mail bodies.
- `pmux-activity-monitor` ships in the macOS app, the Linux tarball and the Windows ZIP and MSI, and is on PATH. It shows each seat's state and recent activity across one or more hosts, fits the pane it runs in, and explains what to do when the feed is off.
- Kitty graphics raw RGB and RGBA uploads render, as well as PNG, so pixel widgets such as the monitor's activity lanes draw as images.

### Fixed

- Windows panes again detect when their program exits, keep the last output, and clean up the session.

### Known issues

- On Linux, `pmux update` does not fetch `pmux-activity-monitor` yet. Copy it from the release tarball's `bin` directory next to `pmux`.

## [0.3.53] - 2026-10-31

### Changed

- The sidebar fold control sits beside the Spaces title, and tree rows show a right chevron when collapsed and a down chevron when expanded.
- Discrete settings cycle through their values with Enter.
- One pmuxd snapshot connection is kept on by default.

### Fixed

- The Spaces title remains visible beside the expand/collapse-all control when the sidebar is docked on either side.
- Palette panels no longer count the horizontal row inset twice when sizing to their content.
- Command+letter shortcuts no longer reach the pane as typed text.
- Focus color changes persist across restarts.
- The attached view's Space name follows a rename.
- Space panel result text stays visible after a resize.
- Spawned child processes receive only their own file descriptors (vendored portable-pty).

## [0.3.52] - 2026-10-28

### Added

- Standard macOS menus expose application actions and configured shortcuts, and a native dialog saves session configurations.

### Changed

- Session configuration restore now preserves names, working directories, and commands without replaying command text.

## [0.3.52-rc.1]

### Added

- Standard macOS menus expose application actions and configured shortcuts, and a native dialog saves session configurations.

### Changed

- Session configuration restore now preserves names, working directories, and commands without replaying command text.
- The host keeps one pmuxd snapshot connection for periodic polls by default; set `snapshot_client = false` to opt out.

## [0.3.51] - 2026-10-28

### Added

- Panes in the same tab can be reordered by dragging a pane's handle onto another pane. Dropping a pane on itself leaves the order unchanged.

## [0.3.50] - 2026-10-28

### Changed

- Complete updates now offer to save sessions, continue without saving, or cancel before anything stops. After the installed components restart, the app offers to restore the saved sessions and view, including directories, foreground commands, layout and agent bindings.
- An update restart checks the saved session configuration again right before it stops anything, stops only the saved sessions, and refuses to go ahead if the layout changed or a new session was started in the meantime, so no session is lost.
- Updates reject incomplete or mixed installations instead of reporting success.

### Fixed

- Mouse, focus and paste reporting modes are cleared when a pane's program is replaced or exits, so a restarted shell no longer receives escape-sequence junk from mouse movement.
- Pane titles skip characters the chrome font has no glyph for, so status symbols no longer draw as missing-glyph boxes.

## [0.3.49] - 2026-10-28

### Fixed

- Menus, pickers and popups now size to their longest row within the available screen width, so labels are no longer cut off with an ellipsis when there is room. When space is tight, shortened rows keep version suffixes and path basenames.

## [0.3.48] - 2026-10-28

### Added

- `pmux new` supports `--cwd DIR` to choose a session's starting directory and `--help`/`-h` to show its usage.

### Changed

- Font coverage is indexed once per font path, reducing repeated file reads during fallback lookup.

## [0.3.47] - 2026-10-28

### Added

- Clicking the Dock icon restores a minimized window, including when another window remains visible.

### Changed

- Paste handling and render-status and attach-cache writes use worker threads by default to keep the window responsive.
- Sidebar session labels stay stable when switching Spaces, and saved rows open the matching tab or pane.

## [0.3.46] - 2026-10-27

### Changed

- The host render thread bounds how much pane output it drains per pass, so a busy pane no longer holds up redraws of the rest of the window.

## [0.3.45] - 2026-10-27

### Added

- Added `pmux tab list` and `pmux tab name` commands to set, clear, and list fixed tab names.
- Mixed-case and spaced session labels can be enabled with `allow_mixed_case_session_names`; the setting defaults off.

## [0.3.44] - 2026-10-26

### Added

- An opt-in complete settings editor, enabled with `settings_panel = true`, edits every config key from the palette.

### Changed

- The transport harness reports child and reader state when a test fails.

## [0.3.43] - 2026-10-26

### Added

- The Spaces sidebar header has an expand-all and collapse-all control.

### Fixed

- Clicking a pane in an inactive Space focuses that session in that Space.
- Walkthrough "Show me" steps wait for the demonstrated action to finish before they advance.

## [0.3.42] - 2026-10-25

### Added

- pmuxd autosaves Space window layouts and preserves the saved layout when a restore is interrupted.
- `pmux space reset` resets a saved Space after confirmation and keeps a backup of the previous layout.
- A pane idle event fires once when a pane with output goes quiet, and re-arms when new output arrives.

### Fixed

- Spaces with windowless or stale saved entries now recover instead of failing to open.
- The Single, Split, and Grid arrangement controls now appear in the pane header in every window layout, including tabs, the top Space rail, and hidden tabs.

### Security

- Updated tokio and clipboard-win to clear a tokio I/O-safety advisory and a yanked clipboard-win release.

## [0.3.42-rc.1] - 2026-10-25

This build is a prerelease. A tag such as `v0.3.42-rc.1` is published with
`--prerelease --latest=false`. `pmux update` and the app menu do not offer it.
Install the assets from the release, or opt in with `pmux update --pre`.
The binaries report the base version, `0.3.42`.

## [0.3.41] - 2026-10-22

### Changed

- Fresh installs and configs without `theme` now use Prismattyc Dark instead of following the OS appearance. `theme = "prismattyc"` still follows the OS.

### Fixed

- The app starts pmuxd before its startup flows and recreates the default Space when none exists, including when pmuxd is already running.

## [0.3.40] - 2026-10-22

### Fixed

- Create a default Space when pmuxd starts and finds none, so a new install can open a session right away. Restarts never add a second default, and a Space is recreated if all Spaces were removed.

## [0.3.39] - 2026-10-20

### Added

- Track how long a pane remains at a confirmed empty prompt, with resets for input, output, pane changes, child processes, and uncertain or busy readiness.

## [0.3.39-rc.1] - 2026-10-20

This build is a prerelease. A tag such as `v0.3.39-rc.1` is published with
`--prerelease --latest=false`. `pmux update` and the app menu do not offer it.
Install the assets from the release, or opt in with `pmux update --pre`.
The binaries report the base version, `0.3.39`.

## [0.3.38] - 2026-10-14

### Fixed

- Installing a Windows MSI over another build of the same version now replaces the installed executables. Before, Windows Installer kept the old files because their file versions were equal.
- A quiet Windows install no longer hides a failed `pmuxd` start. The start script's warning and the `pmux up` exit code now go into the MSI log, and every install and logon start records its result in `%LOCALAPPDATA%\Prismattyc\pmuxd-start.txt`. The install still succeeds.
- On Windows, Open config with no `VISUAL` or `EDITOR` set opens `config.toml` in Notepad instead of trying to run `nano`. `VISUAL` and `EDITOR` still take precedence on every platform.

## [0.3.37] - 2026-10-14

### Fixed

- The Windows installer now adds pmux to PATH and starts the background service at install and at sign-in. Elevated installs no longer leave an unusable socket.
- A Windows MSI install prepends `%LOCALAPPDATA%\Programs\Prismattyc\cmd` to the user PATH, registers `pmuxd` to start at logon, and runs `pmux up` before the installer returns. If `pmux up` fails, the installer writes a warning and still finishes. An elevated install assigns the socket to the user instead of leaving it owned by `BUILTIN\Administrators`. A stale socket that already has that Administrators owner and the private user ACL can be replaced by a later `pmux up`. Uninstall removes that PATH entry and the logon registration. `ADDTOPATH=0` still leaves PATH unchanged and still starts `pmuxd`.

### Changed

- Walkthrough captions use sidebar row wording instead of the old rail and chip names. The tab-move step now says to move the tab down one row in the sidebar.
- Walkthrough narration is bundled. A step can set `spoken` to change what is voiced without changing its caption, so "pmux" is voiced as "P Mucks".
- Narration generation and demo recording tools are maintained outside this repository. Bundled walkthrough playback is unchanged.

## [0.3.36] - 2026-10-12

### Fixed

- The pmux-mcp tutorial uses a generic AWS profile name in its example.
- The release check scans published binaries without flagging build-runner paths, and checksums cover only regular release files.

## [0.3.35] - 2026-10-12 (not published)

### Changed

- Prismattyc is now licensed under the MIT license.

### Fixed

- `pmux doctor` prints the pane shell a new pane would start, including a configured `[mux] shell`, before it checks the daemon.
- The Windows `cmd` directory holds `prismattyc.exe`, `pmux.exe`, `pmuxd.exe`, `pmux-attach.exe`, and `pmux-mcp.exe`. Each one starts the matching program in `bin` directly. An upgrade removes the old `.cmd` shims. PATH still points at `cmd`, not `bin`. There is no host forwarder. When release signing is enabled, that forwarder is signed with the other tools and the package job verifies the five `cmd` copies.
- An unknown key in `[mux]` warns and is ignored. The known mux settings and the rest of the file stay in effect for the daemon and the host. Invalid TOML still drops the file. Unknown keys outside `[mux]`, including `[a11y]` and `[spaces]`, are still rejected.
- A pane label keeps its case, spaces, and other characters. The mailbox address is the lowercase form of that label.
- Windows line-oriented `pmux`, `prismattyc`, and `pmux-attach` output returns to column 0. Virtual-terminal processing no longer disables newline auto-return for those commands. An attached console disables auto-return only while its raw mode is open, then restores the prior mode.

### Windows

MSI PATH changes remain opt-in with `ADDTOPATH=1`. Installer verification now
checks that an opted-in upgrade leaves exactly one `cmd` entry, both commands
resolve to the `cmd` forwarders, and uninstall removes the entry.

### Windows

`[mux] shell` selects an explicit pane shell, such as `pwsh.exe` or `powershell.exe`. Leaving it unset preserves `COMSPEC` on Windows, falling back to `cmd.exe` only when `COMSPEC` is absent or blank. Unix keeps `SHELL` or `/bin/sh` when unset.

## [0.3.34] - 2026-10-10

### Fixed

- Sidebar rename of a local tab or pane opens the naming overlay. The tab strip is not painted in sidebar mode, so the old chip editor never appeared. An attached session still renames through the session overlay. IME commits type into an open tab or space name instead of the terminal. A right-click on the sidebar is not stolen by a pane cell under the pointer.
- A split pane row in the sidebar can be renamed from its menu. F2 renames the row under the pointer, or the focused space when the sidebar already has the keyboard. Space rename in the sidebar opens the naming overlay.

### Tests

- Tests open a real window and check how the space panel handles activation, typed keys, the input length cap, and clipboard paste. No user-visible change.
- Tests cover the find and theme picker overlays, including find staying closed over a fullscreen app on the alternate screen. No user-visible change.

## [0.3.33] - 2026-10-10

### Fixed

- The Windows Start menu shortcut names its icon `PrismattycIcon.exe` and takes that icon from `prismattyc-host.exe`. Windows no longer caches an extensionless icon for the shortcut.

### Tests

- A Linux test opens a real window and checks how bells, attention notices, mail counts, and window commands update it. No user-visible change.

## [0.3.32] - 2026-10-10

### Fixed

- Idle panes redraw only when something on screen changes. Rewriting the same cells, or moving the cursor back to where it started, no longer schedules another frame. A blinking caret, including a cursor-visibility sequence faster than 500ms, repaints on a 500ms timer.

### Windows

`ADDTOPATH=1` prepends the install `cmd` directory instead of `bin`.
That directory holds `prismattyc.cmd`, `pmux.cmd`, `pmuxd.cmd`,
`pmux-attach.cmd`, and `pmux-mcp.cmd`. Each shim forwards to the matching
executable in `bin`. There is no host shim. Install and uninstall remove
leftover `windows-preview-*` directories under
`%LOCALAPPDATA%\Programs\Prismattyc` when they are not reparse points,
along with their Start shortcuts and user PATH entries.

## [0.3.31] - 2026-10-09

### Windows idle CPU

An idle `prismattyc-host` on Windows no longer keeps a CPU core busy.
Resolving the mux socket applied an inheritable DACL to the runtime
directory on every call, and Windows then walked every child of that
directory on the UI thread. The directory is now secured once, and that
write does not propagate to existing children. The idle event loop waits
until the next deadline or a wake, and polls only while PTY output or a
wake is pending. macOS socket resolution does not rewrite directory
security.

The Windows foreground-process scan that identifies the agent running in
each pane now runs on a background worker instead of the UI thread.

### Appearance

The macOS DMG background uses a solid indigo drag arrow and underline.

### Testing and CI

The CRAP release gate is advisory: it reports a warning but never fails.
Legacy and Kitty disambiguate key encodings are covered by table tests.
Host transparency, side-rail clicks, and action dispatch have new tests.
The AL2023 smoke check pulls its image from the ECR public mirror. OSD
full-repaint diagnostics are clearer.

Windows packages remain unsigned while Azure Artifact Signing is pending.

## [0.3.30] - 2026-10-09

### Workspace recovery

**Start at login and restore workspace** starts pmuxd at login without a
host window and restores saved sessions, panes, tabs, and Space ownership.
Mail remains in its durable store. A supervisor restarts the daemon after
a crash, and concurrent starts cannot create duplicate sessions. The host
selects **Restore workspace** and restores after three seconds when the
setting is enabled.

New installations default to off. Existing saved workspaces default to on
at the first upgrade launch unless explicitly disabled. Restoring starts
new processes; it does not recover process memory or shell variables.
`pmux login` manages the setting, and `pmux doctor` reports its state.
Running `pmux` through a symlink now finds its companion executables.

### Rendering and responsiveness

Sustained terminal output no longer freezes painting on macOS. PTY draining
uses `pty_drain_budget_ms`, which defaults to 8 ms and can be changed live.

macOS has an optional IOSurface presentation backend. Set
`macos_present = "iosurface"` and restart to try it. The tile backend remains
the default. The new backend handles resize and scale changes and falls
back to tiles if allocation fails.

Space file reads, team descriptions, and autosave commands run on background
workers. Delayed saves stay with the Space visit that started them, and a
save reports an error if its private view cannot be written. Autosave keeps
newly moved sessions while attachment finishes.

Muse mail notifications and automatic pane submission now work when the
pane uses the Kitty keyboard protocol.

### Appearance

The Graphite sidebar uses distinct icons for Spaces, tabs, and panes in both
the expanded tree and collapsed strip. Live pane icons identify the running
agent from its foreground process. Set `sidebar_harness_icons = false` to
use generic pane icons.

Pane headers, status indicators, and animated focus rings now use shared
Graphite pane calculations. Splash lens flares paint behind the letters so
the wordmark remains legible.

### Windows

A per-user MSI installs the application and command-line tools, adds a Start
menu shortcut, and registers an Apps & features entry. Adding the tools to
PATH is optional. The installer supports upgrades and replacement builds
of the same version while leaving a running daemon alone. Detached daemon
starts no longer hold the launching command's standard handles open.

Windows builds embed the Prismattyc icon and version information in the packaged
executables, and the Start menu shortcut uses that icon. The GUI stays
`prismattyc-host.exe`. `prismattyc.exe` remains the CLI, with the file
description Prismattyc CLI, and is not a Start shortcut. Helpers the GUI starts
no longer open a console window. The login daemon starts detached, and the
installer's update-pointer script starts PowerShell hidden. The CLI tools
enable virtual-terminal processing. A pipe, `NO_COLOR`, or a console that
rejects it prints a plain page, and start and quit stay free of escape
sequences. Color follows stdout. A second bare launch of the GUI focuses the
existing window. A local daemon connect from the GUI gives up after two
seconds. The Apps & features entry points its icon at `prismattyc-host.exe`,
on the uninstall key the installer created. An elevated install writes that icon into the machine uninstall key while
it writes the registry. A non-elevated install skips that write, so a denied
machine-key update cannot roll the install back. It does not start a helper.

Windows builds in this release are not code-signed. Azure Artifact Signing
is awaiting Microsoft's organization validation, and the workflow skips
signing until it is configured. SmartScreen may warn on first run.

### Release versioning

Workspace versions now change only in release PRs. Feature and fix PRs
keep the current release version.

## [0.3.29] - 2026-10-08

### Since 0.3.3-rc.1

Graphite is now the default host chrome. The P1–P6 work moved Graphite’s
colors, token derivation, tabs, rail geometry, and sidebar layout into the
shared rendering path, pinned the graphite-core revisions used by each row,
and added the corresponding hit-testing, drag, resize, theme, transparency,
and light-cycle behavior. The sidebar supports live tabs, saved Spaces,
attention markers, collapsed mode, scrolling, arrangement controls, and
clickable chrome even when there are zero Spaces.

The dark Hive themes are lighter while preserving their contrast goals and ANSI
behavior. Theme, sidebar, and window screenshots cover the shipped palettes.

Space reopening after a pmuxd restart now reconnects existing sessions without
replaying commands into the wrong session, preserving panes, tabs, and saved
layout state. Cleanly exited attached sessions close their panes, remove stale
Space membership, and stop their daemon session; failed cleanup retries and
failed exits remain reopenable placeholders. The native regression covers the
failure-and-recovery lifecycle with a real host and daemon.

CI now installs Scorecard outside the checkout before the type and test gates,
keeps the intended diff base, and runs the release checks against the pinned
revision. The changelog’s former Unreleased sidebar-click note is included
above with the Graphite sidebar changes.

## [0.3.29-rc.2] - 2026-10-08

This build is a prerelease. A tag such as `v0.3.29-rc.2` is published with
`--prerelease --latest=false`. `pmux update` and the app menu do not offer it.
Install the assets from the release, or opt in with `pmux update --pre`.
The binaries report the base version, `0.3.29`.

### Since rc.1

macOS Wake starvation is fixed: `Wake` is notification-only and the loop
pumps from `about_to_wait` and `RedrawRequested`, so sustained PTY output
advances the raster (0 frames before, 400 frames with 20 raster advances
after in the 20-second native harness window). Each pump drains bounded
PTY batches under `pty_drain_budget_ms` (default 8 ms, 1–1000 ms,
hot-reloads).

macOS gains an IOSurface present backend behind startup-only
`macos_present = "iosurface"`, with readback, allocation fallback, and
scale/resize reallocation. `tiles` remains the default; the backend
switches after the dogfood period. Scenario (b) present p50 falls from
21.985 ms (tiles) to 1.222 ms (IOSurface); scenario (c) shows the same
shape with the render-thread row-2 work included.

Muse mail submission works in Kitty keyboard mode: doorbells go out as
bracketed paste and `pane write --submit auto` follows the pane's live
Kitty mode instead of sending a bare CR.

Space file reads, team describe, and autosave `pmux space save` run on a
worker thread per window while the main thread queues the job and applies
the report on a later pump. A Space save now fails loudly when its
owner-only private view cannot be written, and a delayed save stays on
the visit that started it.

## [0.3.29-rc.1] - 2026-10-08

This build is a prerelease. A tag such as `v0.3.29-rc.1` is published with
`--prerelease --latest=false`. `pmux update` and the app menu do not offer it.
Install the assets from the release, or opt in with `pmux update --pre`.
The binaries report the base version, `0.3.29`.

### Since 0.3.3-rc.1

Graphite is now the default host chrome. The P1–P6 work moved Graphite’s
colors, token derivation, tabs, rail geometry, and sidebar layout into the
shared rendering path, pinned the graphite-core revisions used by each row,
and added the corresponding hit-testing, drag, resize, theme, transparency,
and light-cycle behavior. The sidebar supports live tabs, saved Spaces,
attention markers, collapsed mode, scrolling, arrangement controls, and
clickable chrome even when there are zero Spaces.

The dark Hive themes are lighter while preserving their contrast goals and ANSI
behavior. Theme, sidebar, and window screenshots cover the shipped palettes.

Space reopening after a pmuxd restart now reconnects existing sessions without
replaying commands into the wrong session, preserving panes, tabs, and saved
layout state. Cleanly exited attached sessions close their panes, remove stale
Space membership, and stop their daemon session; failed cleanup retries and
failed exits remain reopenable placeholders. The native regression covers the
failure-and-recovery lifecycle with a real host and daemon.

CI now installs Scorecard outside the checkout before the type and test gates,
keeps the intended diff base, and runs the release checks against the pinned
revision. The changelog’s former Unreleased sidebar-click note is included
above with the Graphite sidebar changes.

## [0.3.25] - 2026-10-08

### Since 0.3.9

Attached-session cleanup remains owned by the final host window until
transient removal failures succeed, while already-destroyed sessions are
recognized as completed cleanup.

## [0.3.9] - 2026-10-07

### Since 0.3.8

When an attached session exits successfully, Prismattyc closes its pane,
removes the session from its saved Space, and tears down the live session.
Direct attachments without a saved Space are stopped by stable session ID, and
failed cleanup is retried. Failed attached clients remain available as
reopenable placeholders.

## [0.3.16] - 2026-10-07

### Since 0.3.3

The ten dark Hive themes are a little lighter. The terminal ground, chrome,
overlays, pane borders, and selection each move up 6 points of OKLCH
lightness with hue and chroma held, so the steps between surfaces stay the
same. High-Contrast Dual moves 3 points. Muted Professional moves 4.5 points,
which keeps the shared ANSI red at 4.5:1 on its ground. ANSI black follows
the ground, and bright black keeps its earlier contrast. Chrome text moves up
in the five themes where it would otherwise fall below 4.5:1. Body text,
chrome text, selection text, the cursor, and every ANSI color other than
black and bright black stay at 4.5:1 or more. High-Contrast Dual's body text
stays near 16:1. The three light Hive themes do not change.

## [0.3.3] - 2026-10-07

### Since 0.3.0

A plain click opens a link. This applies to OSC 8 links and detected
HTTP(S) URLs. The link opens on release only when the press and release stay
on the same link. Drags still select text, double- and triple-clicks still
select a word or line, and programs using mouse reporting still receive
unmodified clicks. `link_click = "modifier"` brings back Ctrl-click on Linux
and Command-click on macOS. The setting is hot-reloaded and appears in
Settings.

Right-click a space, session, or pane row in the sidebar or a vertical space
rail, or a space icon on the collapsed strip, to open a context menu. It
offers the existing open, save, rename, stop, move, and delete actions.
Destructive actions ask for confirmation. Close space… appears only for the
current space. Menu or Shift+F10 opens the menu from a focused rail, and the
unbound `space_rail_context_menu` action does the same. The sidebar and the
collapsed strip no longer show a pane row for a session with one pane. The
session row stands for that pane, and its menu adds Focus, Rename, Close
pane…, Stop…, and Move to space….

The Graphite sidebar marks the space, tab, and pane rows that need you. A
space row shows how many panes are waiting. Clicking a marker focuses the
next pane that needs attention, and opens its space first when that space is
not current. `jump_needs_you` (default `Ctrl+Shift+U`) and a command-palette
entry cycle through those panes. Attention clears when the pane prints more
output without a new attention request, so a badge no longer sticks after an
agent rings once and keeps working. Focusing the pane still clears it.

Pressing Enter on the placeholder for a saved Space session replays that
session's saved command instead of opening a bare login shell. The saved
layout and per-pane working directories come back too.
`pmux session reopen NAME --space SPACE` replays saved commands under the
same `space_open_runs_commands` policy as `pmux space open`. A seat that is
already live in an owned Space is not replayed. `--no-run` skips the
commands, and `--no-claim` reopens the session without changing the Space
file or the session's owner.

pmux mail reaches Muse panes. Doorbells used to wait because pmux did not
recognize the `muse-bin-<version>` foreground process. pmux now matches
`muse` and `muse-*` and submits with one carriage return.

Pixel alpha premultiplication is exact and faster. Each channel keeps
floor(channel × alpha / 255) for every 8-bit value, and fully opaque runs are
skipped. On a 3,528 × 1,764 frame on Apple silicon, the median opaque
conversion dropped from 2.45 ms to 0.67 ms, and alpha 128 from 2.74 ms to
2.27 ms. These times cover the conversion loop, not end-to-end presentation.

`pmux render-status --json` reports the main-thread pump phases and the count
and time of synchronous socket and subprocess waits. With `render_timer` on,
the log and the on-screen display show the pump duration and its slowest
phase, PTY parse time, and on macOS the presentation write and commit times,
tile counts, and bytes. Changed-pixel comparison follows the existing
`render_timer` modes, which default to off.

The nightly mutants in-diff job runs as 16 shards instead of one, so it
finishes inside the step timeout. Tests that could not fail now assert real
behavior. CI installs Noto CJK fonts and checks GPU adapter enumeration on
wgpu's Noop backend.

## [0.3.3-rc.1] - 2026-10-07

This build is a prerelease. A tag such as `v0.3.3-rc.1` is published with
`--prerelease --latest=false`. `pmux update` and the app menu do not offer it.
Install the assets from the release, or opt in with `pmux update --pre`.
The binaries report the base version, `0.3.3`.

### Since 0.3.0

A plain click opens a link. This applies to OSC 8 links and detected
HTTP(S) URLs. The link opens on release only when the press and release stay
on the same link. Drags still select text, double- and triple-clicks still
select a word or line, and programs using mouse reporting still receive
unmodified clicks. `link_click = "modifier"` brings back Ctrl-click on Linux
and Command-click on macOS. The setting is hot-reloaded and appears in
Settings.

Right-click a space, session, or pane row in the sidebar or a vertical space
rail, or a space icon on the collapsed strip, to open a context menu. It
offers the existing open, save, rename, stop, move, and delete actions.
Destructive actions ask for confirmation. Close space… appears only for the
current space. Menu or Shift+F10 opens the menu from a focused rail, and the
unbound `space_rail_context_menu` action does the same. The sidebar and the
collapsed strip no longer show a pane row for a session with one pane. The
session row stands for that pane, and its menu adds Focus, Rename, Close
pane…, Stop…, and Move to space….

The Graphite sidebar marks the space, tab, and pane rows that need you. A
space row shows how many panes are waiting. Clicking a marker focuses the
next pane that needs attention, and opens its space first when that space is
not current. `jump_needs_you` (default `Ctrl+Shift+U`) and a command-palette
entry cycle through those panes. Attention clears when the pane prints more
output without a new attention request, so a badge no longer sticks after an
agent rings once and keeps working. Focusing the pane still clears it.

Pressing Enter on the placeholder for a saved Space session replays that
session's saved command instead of opening a bare login shell. The saved
layout and per-pane working directories come back too.
`pmux session reopen NAME --space SPACE` replays saved commands under the
same `space_open_runs_commands` policy as `pmux space open`. A seat that is
already live in an owned Space is not replayed. `--no-run` skips the
commands, and `--no-claim` reopens the session without changing the Space
file or the session's owner.

pmux mail reaches Muse panes. Doorbells used to wait because pmux did not
recognize the `muse-bin-<version>` foreground process. pmux now matches
`muse` and `muse-*` and submits with one carriage return.

Pixel alpha premultiplication is exact and faster. Each channel keeps
floor(channel × alpha / 255) for every 8-bit value, and fully opaque runs are
skipped. On a 3,528 × 1,764 frame on Apple silicon, the median opaque
conversion dropped from 2.45 ms to 0.67 ms, and alpha 128 from 2.74 ms to
2.27 ms. These times cover the conversion loop, not end-to-end presentation.

`pmux render-status --json` reports the main-thread pump phases and the count
and time of synchronous socket and subprocess waits. With `render_timer` on,
the log and the on-screen display show the pump duration and its slowest
phase, PTY parse time, and on macOS the presentation write and commit times,
tile counts, and bytes. Changed-pixel comparison follows the existing
`render_timer` modes, which default to off.

The nightly mutants in-diff job runs as 16 shards instead of one, so it
finishes inside the step timeout. Tests that could not fail now assert real
behavior. CI installs Noto CJK fonts and checks GPU adapter enumeration on
wgpu's Noop backend.

## [0.3.0] - 2026-10-05

Graphite is the default chrome. To keep the previous look, add this line to
`~/.config/prismattyc/config.toml`. It applies live, without a restart:

```toml
chrome_style = "classic"
```

Rolling back to 0.2.30 keeps this config working. 0.2.30 parses `chrome_style`
and the other keys added since 0.2.29. A fresh install leaves `chrome_style`,
`bar_color`, `layout`, and `theme` commented out, so a later default change
reaches those installs. Classic stays selectable and tested.

This is a stable release. The tag `v0.3.0` contains no hyphen, so the publish
job does not add `--prerelease` or `--latest=false`. GitHub marks the release
Latest. `pmux update` and the app menu offer it. The binaries report `0.3.0`.

### Since 0.2.30

Unset `chrome_style` selects the Graphite tabs bar, pane title rows, spaces
bar, light-cycle focus ring, bar colors, pane-header handles, arrangement
actions, transparency dialog, and sidebar layout. The command palette, theme
picker, and other overlays use the Graphite surfaces.

Graphite chrome follows the selected theme. The tabs bar, spaces bar, side
rail, sidebar, pane title rows, chips, and overlays take their colors from
that theme. The Prismattyc themes keep their existing chrome. An explicit
`bar_color` still repaints the bars. Prismattyc Dark and Prismattyc Light
paint the chrome and the terminal from one palette. A `prismattyc` theme
follows the system appearance. `prismattyc-dark` and `prismattyc-light` pin
one side. The fresh-install template comments `theme` instead of writing
`theme = "prismattyc"`, so rolling back to 0.2.30 still loads the file.

The Space dropdown in the tabs rail opens the Space picker. Saved spaces can
be dragged into a new order on every rail, including the Graphite sidebar.
Shift+arrow moves the focused space the same way. Reordering stays off until
`space_reorder = true`. That setting defaults to false.

Saving a Space writes each tab's pane arrangement. Opening that Space puts
the splits back, including a grid, an even split, or a free-form ratio.
Spaces also autosave that arrangement when it changes. The write waits for
a short idle, then saves the live tree, including splits and ratios. Autosave
is on unless `[spaces] autosave` or the legacy `space_autosave` key turns it
off.

Graphite settings and the command palette include a Layout choice, Bars or
Sidebar. The choice applies live and is saved in the config. `layout` stays
`bars` by default.

The Graphite sidebar Arrange control shows icons for Single, Split, and Grid.
Hovering an icon shows its name. The selected icon follows the current pane
arrangement.

The Graphite transparency dialog scales its type with the window, so the
labels stay readable on a retina display. The frame stays the 760×460 design
size and scrolls inside.

Home, End, and the arrow keys follow DECCKM. With application cursor mode on,
unmodified keys use SS3. Otherwise they use CSI. On macOS, Option+Left and
Option+Right jump by word, and horizontal focus defaults to Ctrl+Option+Left
and Ctrl+Option+Right when `[keys]` does not set `focus_left` or
`focus_right`. With `macos_shortcuts = true`, Cmd+Left and Cmd+Right move to
the start and end of the line, and Cmd+Backspace sends `^U`. A config
generated by an older build that still has live `focus_left` and
`focus_right` lines keeps those chords until the lines are commented out.

The Jev shadow job labels missed mutants, scores a miss from the selected
test package, and reports a calibrated score. That score does not choose
mutants or tests. The nightly mutants in-diff job passes `--shard 0/1`,
which cargo-mutants requires whenever `--sharding` is set.

### Since 0.3.0-rc.3

The Spaces menu works with the mouse in Graphite and classic, including
while the window is translucent. Hovering a row uses the same highlight as
keyboard selection and the pointing-hand cursor. The search field uses the
text cursor. One click on a row opens that space and closes the menu. A
second click confirms a delete only on the armed row. A click outside the
panel closes the menu. The wheel and trackpad scroll the list inside the
fixed panel. A click in the search field focuses it.

With `layout = "sidebar"`, drag the grip between the sidebar and the panes
to resize it. The width is saved. It is clamped between 200 px and the room
the panes need: at least 320 px stay with the panes, and the stored width
never goes above 2000. Long names ellipsize. Double-click the grip to return
to 256 px. A chevron in the sidebar header, `sidebar_collapse`
(`Ctrl+Alt+Shift+S`), or a drag below 200 px collapses the sidebar to a
52 px icon strip. Expanding restores the last dragged width. The strip shows
an icon for each space and each session, and it scrolls inside that fixed
width. `space_rail = "right"` docks the sidebar on the right. `layout` stays
`bars` by default, so the sidebar stays off until it is selected.

Clicking a session row in the current space selects its tab and focuses that
pane. The sidebar handles the press, so the click does not type into the
pane. A session icon on the collapsed strip focuses that pane the same way.
A session row in another saved space opens that space and focuses the pane
once a live title matches. If zoom is hiding the pane, the click leaves zoom
and brings the saved arrangement back without rewriting layout ratios. A
click on the pane that is already zoomed leaves the zoom in place.

Status toasts can be turned down or off. `toasts` is `all` (the default),
`errors`, or `off`. `all` keeps the previous behavior. `errors` shows only
failures and refused requests. `off` shows no status toasts. Every status
message, shown or hidden, stays in Recent messages. Spaces settings lists
the three levels, and the unbound `recent_messages` action opens that list.
The gate runs before any painting, so Graphite and classic behave the same.

## [0.3.0-rc.3] - 2026-10-05

Rolling back to 0.2.30 keeps this config working. 0.2.30 parses `chrome_style`
and the other keys added since 0.2.29. A fresh install leaves `chrome_style`,
`bar_color`, `layout`, and `theme` commented out, so a later default change
reaches those installs. Classic stays selectable and tested.

This build is a prerelease. A tag such as `v0.3.0-rc.3` is published with
`--prerelease --latest=false`. `pmux update` and the app menu do not offer it.
Install the assets from the release, or opt in with `pmux update --pre`.
The binaries report `0.3.0-rc.3`.

### Since 0.3.0-rc.2

Graphite chrome follows the selected theme. The tabs bar, spaces bar, side
rail, sidebar, pane title rows, chips, and overlays take their colors from
that theme. The Prismattyc themes keep their existing chrome. An explicit
`bar_color` still repaints the bars.

Home, End, and the arrow keys follow DECCKM. With application cursor mode on,
unmodified keys use SS3. Otherwise they use CSI. On macOS, Option+Left and
Option+Right jump by word, and horizontal focus defaults to Ctrl+Option+Left
and Ctrl+Option+Right when `[keys]` does not set `focus_left` or
`focus_right`. With `macos_shortcuts = true`, Cmd+Left and Cmd+Right move to
the start and end of the line, and Cmd+Backspace sends `^U`. A config
generated by an older build that still has live `focus_left` and
`focus_right` lines keeps those chords until the lines are commented out.

Spaces autosave their pane arrangement when it changes. The write waits for
a short idle, then saves the live tree, including splits and ratios. Autosave
is on unless `[spaces] autosave` or the legacy `space_autosave` key turns it
off.

The Graphite sidebar Arrange control shows icons for Single, Split, and Grid.
Hovering an icon shows its name. The selected icon follows the current pane
arrangement.

The Jev shadow job labels missed mutants, scores a miss from the selected
test package, and reports a calibrated score. That score does not choose
mutants or tests.

## [0.3.0-rc.2] - 2026-10-05

Rolling back to 0.2.30 keeps this config working. 0.2.30 parses `chrome_style`
and the other keys added since 0.2.29. A fresh install leaves `chrome_style`,
`bar_color`, `layout`, and `theme` commented out, so a later default change
reaches those installs. Classic stays selectable and tested.

This build is a prerelease. A tag such as `v0.3.0-rc.2` is published with
`--prerelease --latest=false`. `pmux update` and the app menu do not offer it.
Install the assets from the release, or opt in with `pmux update --pre`.
The binaries report `0.3.0-rc.2`.

### Since 0.3.0-rc.1

The Space dropdown in the tabs rail opens the Space picker.

Saved spaces can be dragged into a new order on every rail, including the
Graphite sidebar. Shift+arrow moves the focused space the same way. The
behavior stays off until `space_reorder = true`. That setting defaults to
false.

Prismattyc Dark and Prismattyc Light paint the chrome and the terminal from
one palette. A new `prismattyc` theme follows the system appearance.
`prismattyc-dark` and `prismattyc-light` pin one side. The fresh-install
template comments `theme` instead of writing `theme = "prismattyc"`, so
rolling back to 0.2.30 still loads the file.

The Graphite transparency dialog scales its type with the window, so the
labels stay readable on a retina display. The frame stays the 760×460 design
size and scrolls inside.

Saving a Space writes each tab's pane arrangement. Opening that Space puts
the splits back, including a grid, an even split, or a free-form ratio.

Graphite settings and the command palette include a Layout choice, Bars or
Sidebar. The choice applies live and is saved in the config.

The nightly mutants in-diff job passes `--shard 0/1`, which cargo-mutants
requires whenever `--sharding` is set. The sharded jobs are unchanged.

## [0.3.0-rc.1] - 2026-10-04

Graphite is the default chrome. To keep the previous look, add this line to
`~/.config/prismattyc/config.toml`. It applies live, without a restart:

```toml
chrome_style = "classic"
```

Rolling back to 0.2.30 keeps this config working. 0.2.30 parses `chrome_style`
and the other keys added since 0.2.29. A fresh install leaves `chrome_style`,
`bar_color`, and `layout` commented out, so a later default change reaches
those installs. Classic stays selectable and tested.

This build is a prerelease. A tag such as `v0.3.0-rc.1` is published with
`--prerelease --latest=false`. `pmux update` and the app menu do not offer it.
Install the assets from the release, or opt in with `pmux update --pre`.
The binaries report `0.3.0-rc.1`.

### Graphite by default

Unset `chrome_style` now selects the Graphite tabs bar, pane title rows,
spaces bar, light-cycle focus ring, bar colors, pane-header handles,
arrangement actions, transparency dialog, and sidebar layout. The command
palette, theme picker, and other overlays use the Graphite surfaces. Screenshots
of that chrome are in `docs/design/`.

## [0.2.30] - 2026-10-04

### In-app updates

On macOS, the Prismattyc menu checks for a signed release, shows its version
and notes, and can install and relaunch. Automatic checks run on launch and
daily. Turn them off with `automatic_update_checks = false` or the menu item.
**Roll Back Last Update…** restores the previous verified app. `pmux update`
remains available on every platform.

### Graphite preview

The Graphite UI is available as an opt-in preview with
`chrome_style = "graphite"`. The default remains `classic`. A fresh install
writes `chrome_style = "classic"`. Graphite adds the redesigned tabs bar, pane
title rows, a scrolling spaces column in every rail position, the light-cycle
focus ring, Ctrl+Shift+B bar colors, pane-header drag handles, arrangement
actions, the transparency dialog, and a pointing-hand cursor on clickable
chrome. `layout = "sidebar"` is Graphite only. It replaces the bars with one
sidebar tree: space rows collapse, live rows select their tab, saved rows open
a Space, and the footer runs the same new-tab, palette, and arrange actions.
The pointer changes on those rows, and the panel scrolls.

### Command palette and dialogs

The command palette takes mouse clicks and keeps its place while the list
scrolls. The theme picker, Space pickers, session prompt, and restore prompt
use a fixed frame and scroll inside it.

### Terminal

Keyboard selection works in alternate-screen applications. A `[keys]` override
that hides a macOS Command shortcut prints a warning. Short-line scrolling,
resize reflow, and narrow-cell writes do less work.

### Jev

Jev shadow requests send AI Gateway authentication and accept a double-wrapped
gateway response (`result.result.answers`). A manual smoke workflow can make
one live call. Pull-request triage is advisory: it may add `triage:*` labels
and one comment, it stays off until `JEV_PR_TRIAGE_ENABLED` is set, and it
does not block a merge.
