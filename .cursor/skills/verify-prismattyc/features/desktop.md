# Desktop UI

The host presents terminals, space navigation, and naming overlays. Native input and the resulting presented frame are part of the behavior.

For the experimental direct local grid and image transport, use
[native terminal sessions](native.md), including source transitions and text
readers. The desktop fixtures below normally display the Classic source.

## Sub-features

- `rail-delete`: confirmation removes a saved space without losing live panes.
- `session-name`: naming and rename overlays preserve visible labels and derive mailbox addresses.
- `host-restart`: terminal state survives a host restart and is presented again.
- `complete-update`: session-stop consent, private configuration backup, full component restart, and an explicit restoration choice.
- `update-progress`: the Update and restart progress meter (download bytes, verify and restart counts, an install bar without a percentage, and a held failed step).
- `restart-modal`: the palette's Restart to update review (version change, three choices, sessions hidden behind Show and Hide).
- `one-confirm-restart`: Restart now and the post-update prompt list the running sessions and confirm Save and restart in that step. Restart when idle is the other choice.
- `window-restore`: a Dock click restores a minimized macOS window, including when another window remains visible.
- `plugin-settings`: install disabled, approve an exact package and endpoint grants, disable/revoke, and close a page with blocked socket work.

## How to get to it (user POV)

Open the host, use the space rail context menu to remove a saved space, use the pane/session Rename action, or use the component restart action. To restore a window, open a second window with New Window, minimize it with the yellow titlebar button, and click the app's Dock icon. The command palette lists action bindings; inspect this build's `prismattyc-host --list-bindings` rather than assuming customized shortcuts.

## Driving it with native fixtures

Preconditions: same-revision binaries from Launch. macOS recipes require a logged-in desktop with an active display. Rail deletion and Dock restoration require Accessibility permission for the runner. Dock restoration also requires permission to capture the screen. Linux real-window tests require Xvfb and the dependencies in `scripts/install-render-test-deps.sh`.

- On macOS, run `python3 tests/native/macos-space-delete-e2e.py --bins "$verify_bins" --out "$verify_evidence/rail-delete" --repeat 1`. It sends native keys only to its host PID, opens the real context menu, confirms deletion, and checks a later successful frame. It covers active, live inactive, last, and post-restart deletion under both `tiles` and `iosurface`. Inspect each `result.json`, `host.log`, and `present.png`.
- On macOS, run `python3 tests/native/macos-restart-e2e.py --bins "$verify_bins" --out "$verify_evidence/restart"`. Read its `result.json`, command records, and before/after PNGs. This checks presented pixels and retained live PTYs, not just process restart.
- On macOS, run `python3 tests/native/macos-window-restore-e2e.py --bins "$verify_bins" --out "$verify_evidence/window-restore" --revision "$(git rev-parse HEAD)"`. The fixture rejects a host whose embedded revision differs before sending input. It uses native Cmd+N, the yellow titlebar button, and its own Dock icon. Require `result.json` to report `PASS` for a visible sibling, normal activation, all windows minimized, and the last window. Inspect `native-result.json`, both render-status files, OS window screenshots, and `cleanup.json`. Window count must remain unchanged during restoration. This drive covers the Dock icon; minimized thumbnails and the Window menu need separate native checks when those entry points change.
- For Linux naming regression checks, run `cargo +1.90.0 test --locked -p prismattyc-host session_prompt::tests::real_window_session_naming -- --exact --nocapture` after building the binaries. Require one executed test. For a visible naming change, additionally drive the real Rename action, capture the overlay with the typed mixed-case/spaced label, accept it, and capture the resulting row. Check `pmux whoami` from that pane or a read-only snapshot for its derived mailbox. The fixture's internal dispatch alone is not native input proof.

## Plug-in management

The existing Settings page exposes Plug-ins without enabling `settings_panel`.
The full editor also has this section. Installation leaves a package disabled.
Enabling selects an exact installed version and only the checked grants.
Disabling stops its workers and revokes grants. Closing the page cancels its
pending socket request.

In an allocated clean macOS VM, run:

```sh
python3 tests/native/macos-plugin-settings-e2e.py --bins "$verify_bins" \
  --out "$verify_evidence/plugin-settings-native" --revision "$(git rev-parse HEAD)"
```

This fixture needs Python 3.11+, an unlocked display, Accessibility and screen
capture permission, and matched binaries embedding production monitor 1.0.0.
This intentionally exercises the retained historical package for Settings
management. It does not prove selection of the newest monitor. Use the
[production activity drive](activity.md#build-and-drive-the-actual-packages)
with the reviewed official bundle to verify the current release package.
Use `--check-desktop-only` to check Accessibility and an unlocked desktop
without launching processes. This check does not test screen capture permission;
the full fixture attempts capture later. Host permissions do not allocate its
desktop for input.

Require overall and per-chrome PASS, `host_reaped`, and `daemon_reaped`.
Inspect classic and Graphite owned-window captures and frame records. Require
the selected version/digest, only `activity.read:local` after Enable, stopped
state with empty grants after Disable, reset draft on reopen, and two cancelled
blocked List requests per chrome. `settings_panel` stays absent. The displayed
pane's literal text and every session/window/pane/child-PID tuple must survive.
This dedicated fixture does not prove every complete-editor control below.

## Complete update and restoration

`tests/native/full-update-restart-e2e.py` uses private runtime, configuration,
and data paths. It records commands, before/after snapshots, a result file,
and terminal output. Each output directory must be new. Use a dedicated build
directory with no other running fixture. Teardown tracks child process groups
and exact build executable paths, including replacement processes. SIGTERM
and SIGHUP run the same teardown and retain the result file.

- On Linux or macOS, run `python3 tests/native/full-update-restart-e2e.py --bins "$verify_bins" --out "$verify_evidence/update-cli"` for daemon replacement, restored directories and commands, retry behavior, and mailbox durability. The current-build drive also checks same-layout directory and resume-command autosave, then prunes a closed session from its saved Space. Inspect `binary_version` in `result.json` against the intended revision. This fixture rejects Windows.
- On a logged-in macOS desktop with Accessibility permission, add `--native` with a separate output directory. The fixture sends native keys to its owned host PID, checks cancellation preserves sessions, chooses Save and restart in the Restart to update modal, and waits for the replacement app's restore result: the restarted daemon brings the session back by itself and the app must not ask again. Inspect the consent and result PNGs and JSON snapshots. Match each capture to the host instance, PID, and capture sequence in its frame sidecar; sequence numbers reset on exec. The PNGs show presented app pixels, not OS composition.
- In a disposable clean macOS VM only, install the released 0.3.38 app and run the CLI fixture with `--upgrade-app /Applications/Prismattyc.app`. This performs a real release download, verification, and app replacement. It then restarts the private daemon from the installed app and restores the saved configuration. Retain the initial app checksum and actual updater output. This command changes that VM's app installation.

Inspect `initial_daemon` and `replacement_daemon` in `result.json`. Their
executable paths must match the intended build or disposable installed app.
Require `cleanup_remaining_pids` to be empty and `scratch_removed` to be true,
including after an interrupted run. To prove interruption cleanup, start a
separate CLI drive, wait for `metadata-before.json`, then send SIGTERM or SIGHUP
to that Python PID. Require exit status 128 plus the signal number and inspect
the retained result and actual process images before starting another drive.

The native fixture's current-release restart path and the real installer
path are separate drives. Record which ran. Neither one substitutes for
clean-VM UI proof. A guest with no active display can supply CLI evidence
only; record the failed capture command and missing display prerequisite.
A Windows desktop and a separate Windows driver are required to prove the
Windows replacement-host path; the CLI fixture above does not provide one.

## Loaded live hand-over

For changes to the hand-over record or restart wait, run the [loaded Update
and Restart check](../../../../docs/release-smoke.md#macos-loaded-update-and-restart)
from the exact revision in a clean macOS VM: both the CLI case and the
app-driven `update-progress-e2e.py --save --load 60`. Keep the elapsed time,
receipt, and pane identity, history and input checks. The CLI case runs with
pane-log checkpoints on (`PMUX_PANE_LOG`), as an installed server has them; a
hand-over change that lays a checkpoint over a running pane fails its history
check, and `update_record_cli`'s full-screen hand-over test. CI runs the CLI
case on Linux and macOS (the `update-under-load` job). Run the lifecycle and
`update_record_cli` tests for transient IPC errors and an older writer with
no pending-update record.

The app-driven run reads each loaded pane's history while the consent dialog
is open, after the app has opened and sized its windows, and compares it after
the relaunch; a failure prints both pane sizes and the last lines. With
`--key-relay DIR`, a host-side relay answers each key request in
`DIR/requests` with a VNC key press and a line on `DIR/acks`. A VM run that
starts the drive right after boot finishes in about a minute.

## Update progress meter

`tests/native/update-progress-e2e.py` drives Update and restart in a real
window, chooses Restart without saving in the Restart to update dialog, and
keeps every presented frame (`frames/frame-NNNNNN.png`), the change lines it
waited on (`events.jsonl`), a capture per dialog step (`running-stepN.png`,
`failed-stepN.png`) and `result.json`. It runs a real update to the newest
public release, so use a disposable machine only.

The drive never sleeps or polls. It sets `PRISMATTYC_UI_EVENTS=1`, under which
the app prints `prismattyc-host: ui: {json}` after a presented frame whenever
the update panel or the dialog changes state. The line holds positions and
states only (page, selected row index, dialog state, step number) and the
frame's dump sequence. Before printing it, the app publishes render status and
waits for that write, so render status read after the line is current. The
drive waits for a line after every key, reads the rows it checks from render
status, and treats a second `font` line as the relaunch. Timeouts only bound a
hung run. `PRISMATTYC_DUMP_PRESENT` with `{seq}` in the path writes each frame
to its own file.

- On Linux and Windows the fixture copies `--bins` into `OUT/install/bin` (the
  updater refuses a build tree). For an update those binaries must report a
  version older than the newest release; a proof build may lower the
  workspace version and must say so. A build at or above the newest release
  runs Restart components, which exercises the branch's own restart code;
  only `--fail-download` requires an older build.
- On macOS the updater replaces the installed `Prismattyc.app`, which must be
  older than the newest release. Put the branch binaries (built as that older
  version) inside the installed app's `Contents/MacOS` and pass that folder as
  `--bins`, so the app updates itself as a user's would; run from elsewhere,
  the version check after install finds the wrong `pmux`. A guest without
  Accessibility takes keys through `--key-relay DIR`: the drive writes one
  JSON line per key to the named pipe `DIR/requests` and waits, bounded, for a
  line on `DIR/acks`, which the VM console's controller answers after typing
  the key. A relay that is absent, stalls or closes fails the run at the bound.
- `--save` chooses Save and restart and checks that sessions come back. It
  opens a plain session and a split one as two tabs and prints a one-time
  `KEEP-…` marker into each of the three panes, waiting for each through a
  watching `pmux attach --watch --json`. After the relaunch it requires the
  same session and pane IDs, every marker in its pane's `save-buffer
  --history`, the same tab titles in `pmux tab list --json`, and the result
  notice, and keeps `before.json`, `after.json`, `before.png`,
  `after-notice.png` and `after.png`. The save and restore run from the
  installed release, so a branch build reports the newest version (no lowered
  version); the flow is then Restart components and `stages` is `Restart`.
- On Linux, `--fail-download NAME` cuts the download of one component's
  release file short. Require `Failed at step 1 of 4: Download`, the
  component's download line, its download error and `Check again` in
  `final_rows`.
- On every platform, `--fail-changed-sessions` starts one more session while
  the dialog is open. Require `Failed at step 1` on `Checking the sessions`,
  the receipt line `failed at Checking the sessions`, the error `The running
  sessions changed since confirmation. No sessions were stopped.`, and every
  session still running with its IDs; keep `failed.png`.
- Every successful run checks the progress across the relaunch: the
  relaunched app must show the finished meter on `Opening the windows (n of
  n)` with every receipt line `done` (`receipt_rows`, `after-receipt.png`),
  and `restart_steps` must list the restart's steps once each and in order,
  from both apps' step lines: Saving the sessions, Stopping the old daemon,
  Starting the new daemon, Checking the restored sessions (with `--save`; or
  Stopping the sessions, Starting the new daemon without it), then
  Reconciling the official plug-ins, Restarting the MCP adapter, Relaunching
  the app, Opening the windows. Escape closes the receipt first; the notice
  stays.

Require `status` PASS and `stages` in order (`Download`, `Verify`, `Install`,
`Restart` for an update; `Download` for the failure drive; the first stage
for `--fail-changed-sessions`). `stages` comes from
`step_log`, the app's own `update progress:` lines, which record every step
however briefly it shows. Require at least two download lines in `step_log`.
Inspect the step captures: the bar is drawn, not text, and the install bar
moves without a percentage.

## One-step update

`pmux update` with no options installs the newest release, includes its
monitor launcher on Linux and Windows, runs the safe restart, and prints one
receipt. `pmux update --json` stays install-only (the app's flow and other
drives depend on that); `--json --restart` prints the receipt as JSON. Unit
tests: `cargo test -p prismattyc-mux --lib release_update::complete`.

`tests/native/one-step-update-e2e.py` proves it on a disposable machine that
has an older public release installed by the platform's own installer, with
the newest public release newer than it. Build this branch with the workspace
version lowered to that older release (the updater installs only a newer
release and never from a build tree), then replace the installed `pmux` with
it: that is a user on a release carrying this change. Say so in the proof.

```
python3 tests/native/one-step-update-e2e.py --pmux ~/.local/bin/pmux \
  --notice-host target/release/prismattyc-host --again-pmux target/release/pmux \
  --out results/one-step --notice --screenshots
```

- `--pmux` is the installed `pmux` carrying this change (Linux
  `~/.local/bin/pmux`, Windows the installer's `pmux.exe`, macOS
  `/Applications/Prismattyc.app/Contents/MacOS/pmux`). Its sibling, the
  installed release's own `prismattyc-host`, is opened on a session so the
  update restarts it. After the update that `pmux` is the newest release's,
  so `--again-pmux` (this build) runs the second update.
- `--notice` (Linux, Windows) opens this build's app, waits for the update
  notice in the change lines (`toasts`: kind, chip rectangle, `opens_update`),
  clicks the chip, waits for the one-confirm dialog (title "Restart the pmux
  server", sessions listed, Save and restart, and Restart when idle), then
  closes it with Escape. Toast text never appears in change lines. The
  palette's Update and restart all components path still opens the folded
  Restart to update review.
- The receipt must name the core and launcher on the new release and the
  daemon deferred with its next step. The open older window must be
  restarted (then `pmux versions` shows it on the new release), or named
  `deferred` with its own reason and "Fix what the window names", or, when
  that release's app stopped renewing its registration while idle, named
  `idle` with "Close and reopen that window". Its session prints steadily so
  it usually stays registered. On macOS the windows the drive opens start
  with automatic update checks off (a private `PRISMATTYC_CONFIG`): the
  launch update prompt there is modal and would hold their main loop. Every installed component must be on the new
  release and the sessions keep running. A second run must find the core and
  launcher current.
- `--idle-host` (macOS; Linux and Windows use the `--notice` window) runs this
  build's app on an idle session and checks that it stays registered past
  the five seconds a registration lasts.
- `--screenshots` captures `screen-notice`, `screen-notice-review`,
  `screen-before-update` and `screen-after-update`; on a macOS guest without
  screen recording, `--key-relay DIR` asks the VM console's controller for
  them as `{"snap": NAME}` lines.

## One-confirm restart

Restart now, and the post-update prompt, open one dialog. It lists the running
sessions, and Save and restart applies the pmux server in that step. Restart
when idle waits until the last session ends and does not stop anything now.
The command palette's Update and restart all components path still opens the
folded review below.

On a logged-in macOS desktop with Accessibility permission, build this branch
older than the newest public release (say so; do not commit the lowered
version) and run:

```sh
python3 tests/native/one-confirm-restart-e2e.py --bins "$verify_bins" \
  --out "$verify_evidence/one-confirm"
```

The drive uses a private daemon and two sessions. It presses Review Update on
the automatic update alert, keeps `sessions.png`, `idle-choice.png`, and
`idle-waiting.png` (presented frames, not the desktop), and requires PASS:
the dialog title is "Restart the pmux server", both sessions are listed, Save
and restart is the first choice, Restart when idle is the next, and choosing
it leaves both sessions running. The remembered request starts with `v1` and
names the release. It does not install a release. A clean guest must also
show Save and restart bringing the sessions back, and Restart when idle
restarting after the last session closes. The Linux or Windows notice click
is the other required drive.

## Restart to update modal

`python3 tests/native/restart-modal-e2e.py --bins "$verify_bins" --out "$verify_evidence/restart-modal"`
opens Update and restart in a real window with a private daemon and
`--sessions` sessions, then keeps `collapsed.png`, `expanded-keyboard.png` and
`expanded-mouse.png` with their render-status JSON. It never installs or
restarts. Require PASS: the modal opens collapsed with every session counted
and none shown, Show and Hide work from the keyboard and from a mouse click on
the link, and Escape cancels with every session still running. Binaries older
than the newest release show "Restart to update OLD → NEW"; a proof build may
lower the workspace version and must say so. Keys and clicks use xdotool on
Linux and SendInput on Windows; a macOS guest without Accessibility uses
`--key-relay DIR --keyboard-only` with input sent from the VM console.

`--restart-without-saving` (disposable machines only) then reopens the dialog,
chooses Restart without saving and waits for the app to relaunch; on Linux and
Windows it first copies `--bins` into `OUT/install/bin`, because the updater
refuses a build tree. With binaries older than the newest release this runs
the real update; require the PASS line naming the relaunched daemon's version.
This is the Windows proof that the app is not left waiting on the daemon
restart step. The
drive opens the menu with Ctrl+Shift+Y (Option+letter can be a dead key over a
console) and follows render-status `space_details.selected` to the row it needs.

## Modal scrim

Every modal (palette, pickers, settings, Transparency, the update panel and
dialog, the new-space prompt, context menus) paints over one shared scrim,
`modal_scrim.rs`: it dims the frame and blurs it slightly, fading in unless
`reduced_motion = true` or the system asks for reduced motion, and dimming
without the blur when the system asks for reduced transparency (read when the
modal opens or one dialog replaces another, menus included;
`--system reduce-motion|reduce-transparency|both` tells the drive
which setting the operator turned on first and what to require, and on Linux
`--handover-system MODE` changes it just before the update panel
hands over to the restart confirmation, which must follow the new setting). `python3 tests/native/modal-scrim-e2e.py --bins
"$verify_bins" --out "$verify_evidence/scrim" --screenshots` opens eight of
them in a real window over a session showing text. It keeps `before.png`,
one PNG per modal, `after.png`, and with `--screenshots` the whole screen at
each step (`screen-*.png`). Require PASS. For each modal, the left strip of the
window must be dimmed to between 45% and 85% of its earlier brightness, and
blurred: its edge contrast must fall well below the dimming alone. The change
line must say the scrim blurs, and Escape must leave no scrim and the strip's
old brightness. The drive waits on `PRISMATTYC_UI_EVENTS` lines; their `modal`
and `scrim` (`settled`, `blur`) fields name the open modal and its scrim. On a
macOS guest, pass `--key-relay DIR`: the relay then also answers
`{"snap": NAME}` with a console screenshot. Show the owner the captures for
any change to the scrim's look.

## Gotchas

Keep fixture environments separate from the running desktop. Read `host_pid`, expected space, and a successful frame in `render-status` before injecting events. The present PNG is the host framebuffer, not an OS-level screenshot. Mac presenters, X11, native Wayland, and Windows are distinct proof targets. Existing scripts under `tests/native/docker/` cover Linux native paths; follow `docs/testing-policy.md` for their serialized execution and compositor limits.

## Complete settings and fonts

The `space_settings` command-palette action and a Space chip's **Spaces
settings…** menu open the existing settings page while `settings_panel` is
absent or false. **Enable full settings (preview)** enables the complete
editor. The new editor can disable or reset its own gate.

Run these non-window probes with the same Rust toolchain and build environment
as Launch:

```sh
PRISMATTYC_DUMP_SETTINGS="$verify_evidence/settings-painter" \
  cargo +1.90.0 test -p prismattyc-host settings::tests --locked -- --test-threads=1
cargo +1.90.0 test -p prismattyc-mux config::tests --lib --locked -- --test-threads=1
python3 scripts/check-settings-mutations.py --revision HEAD \
  --target "$verify_target" --out "$verify_evidence/settings-mutations"
```

The first command traverses actual section/editor rows, enters literal values,
saves and loads every setting, captures every binding, and checks reset,
compound edits, list/remote order, invalid known values, unknown fields,
comments, conflicts, and coalesced reload receipts. The mutation driver creates
an isolated detached worktree, runs a passing baseline, then requires behavioral
assertion failures for a missing control, writer, finite choice, and newly
accepted field without a control. It retains baseline, failure logs, and
`result.json`, then removes its owned worktree. Serialize this command with
other builds using the same Cargo target.

Inspect the classic and Graphite sections/font-size PNGs from the first command.
They are offscreen painter output, with selected-row hit tests and visible-label
assertions. They are not native desktop captures.

After desktop allocation, use Python 3.11 or newer for the dedicated native fixture:

```sh
python3 tests/native/macos-settings-e2e.py --bins "$verify_bins" \
  --out "$verify_evidence/settings-native" --revision "$(git rev-parse HEAD)"
```

The headless fixture-boundary checks can run without a desktop:

```sh
python3 tests/native/macos-settings-e2e_test.py
```

It checks its own host PID/frame, uses native keys for enablement/navigation/text
and Accessibility actions for visible editor commands, captures only owned
windows, checks durable values and unchanged session/PTY content, and compares
both bundled fonts on identical terminal content. Inspect its captures and
`result.json`; an unexecuted fixture is not proof. The read-only
`--check-desktop-only` option checks prerequisites without starting processes.

These probes do not prove desktop pixels or native input routing. Existing
rail-delete and restart fixtures do not cover the settings editor. Native
settings proof needs an isolated owned host and daemon, the doctor above, and
native input for each of these steps under both classic and Graphite chrome:

1. Begin without `settings_panel`, open the existing page, enable the preview,
   and capture the complete editor.
2. Use plain Left/Right on the section row, Down into rows, and Up back to the
   section row. On a boolean or finite-choice setting, verify Enter cycles
   forward, Left/Right cycle in both directions, and Shift+Enter opens the
   detailed editor. On a numeric or text setting, verify Enter opens the editor
   and arrows move the text caret. Bind these keys to conflicting terminal
   actions in the fixture and verify the modal consumes them without PTY input.
3. Enter `font_px = 18.5`, save, and inspect both the durable file and a later
   successful frame. Reset and verify the key disappears. Exercise compound
   colors, ordered lists, bindings, and destination changes through visible
   action rows; capture action and resulting state.
4. Compare the default, `bundled:ibm-plex-mono`, and `bundled:commit-mono` using
   identical neutral terminal content, size, theme, and Graphite chrome. Record
   the actual loaded face, environment override precedence, and fallback after
   an unreadable custom path. Keep the default unchanged. Retain package license
   listings and measured binary/package sizes from comparable release builds.
5. Disable or reset `settings_panel`, reopen settings, and verify existing-page
   routing. Separately check live changes after watcher reload and controls
   labeled for the next startup or daemon start.

For **Settings > Multiplexer** on Linux, run the dedicated drive with Xvfb,
Openbox, xdotool, and ImageMagick. Use an isolated display for each chrome.

```sh
for chrome in graphite classic; do
  xvfb-run -a -s '-screen 0 1600x980x24' sh -c '
    openbox >/dev/null 2>&1 &
    python3 tests/native/multiplexer-settings-e2e.py \
      --bins "$1" --out "$2" --revision "$3" --chrome "$4"
  ' sh "$verify_bins" "$verify_evidence/multiplexer-$chrome" "$(git rev-parse HEAD)" "$chrome"
done
```

The drive checks the running badge, cancellation and confirmation with two
sessions, and the stopped badge. It stops and starts the private server with
keys and clicks, checks both sessions are restored, and opens the first two
settings editors. The PNGs are X11 window captures.

For a long result in the Space panel (for example, Update source results),
resize the host narrower and wider while the result is open. Confirm the text
rewraps to the available panel width, the action row remains visible and
selected, and Graphite chrome does not ellipsize full-width result rows. A
terminal-grid resize alone is insufficient coverage: change the physical
window width while keeping the terminal cell count constant as well.

No host or VM input is permitted without the coordinator's desktop allocation.
A missing allocation, display, Accessibility permission, or relevant OS is an
unmet prerequisite. Report it separately from passing non-window probes.

## Measure launch time

`PRISMATTYC_LAUNCH_TIMING=1` makes the app print `prismattyc-host: launch:` lines at
process entry (`main`), when each window exists and is visible
(`window_created`) and at each window's first presented frame (`first_frame`),
with `unix_ms` and `since_main_ms`. Nothing is printed by default.

`tests/native/launch-timing.py --bins "$verify_bins" --out "$verify_evidence/launch" --runs 5`
measures, on a private profile with the splash off:

- cold: no pmux server running;
- warm: a server already running (the launch shows the restore prompt);
- second: a second window from the new-window key, after closing that prompt.

It writes `result.json` and a median table in `result.md`. Each figure runs
from the drive's own clock before it spawns the app or presses the key. On
Linux, run it under Xvfb with Openbox as in the drives above; the figures then
reflect software rendering. On macOS in a VM, pass `--key-relay DIR` with a
relay that sends the keys over VNC. Never run it in the owner's session.

## Terminal GPU renderer

Use an opaque window. Build the host and mux binaries with the default Cargo
features in release mode. Run the two presenters against the same terminal
updates on macOS, or in a clean Linux desktop with Mesa and a display:

```sh
python3 tests/native/pane-latency.py --bins "$verify_bins" --rounds 5 --samples 20
```

Each JSON record identifies the presenter and reports the median host time to
record or rasterize the dirty row, composite chrome, and submit the surface for
presentation. The GPU record also names the adapter, backend, device type and
upload size. The clock stops at submission. The fixture requires one uploaded
GPU row or one rasterized CPU row per sample. Startup or layout paints appear
under `other_paints`, and updates without a paint under `no_paint`. Both restart
the three one-row warmup paints. The drive
fails if partial updates never stabilize, upload a full chrome surface, or
never reuse the chrome. A reused chrome layer must upload zero bytes.

To count host presents per actual key, run this in a private X11 display:

```sh
xvfb-run -a python3 tests/native/pane-latency.py --bins "$verify_bins" --x11-key-census --rounds 1 --samples 40
```

The terminal acknowledges each key. The drive records all host presents through
250 ms after its echo and counts zero-row, one-row, and full paints. It also
reports the idle present rate from the two seconds before typing.

For pixel evidence, set `PRISMATTYC_GPU_PROOF_DIR` to a fresh directory and run
`cargo test --release -p prismattyc-host --locked pane_gpu::tests -- --nocapture`.
The generated image pairs compare offscreen composited GPU pixels to the CPU
rasterizer. The host's CPU framebuffer dump contains the chrome layer when GPU
panes are active.

On Linux, check the modal scrim separately from the one-row timings:

```sh
cargo test --locked -p prismattyc-host --features gpu render_window_tests::modal_scrim_blurs_gpu_pane_cells -- --exact
```

The fixture opens a Space prompt in a private X11 window and samples a pane
cell outside the prompt card. While the modal is open, the host keeps pane
cells in the composited buffer so the scrim can blur and dim them. The sampled
cell must stay opaque.

## Measure keystroke latency

A change that could touch typing (the server, `pmux attach`, the host input
path) shows keystroke latency unchanged. `tests/native/keystroke-latency.py`
runs a private pmuxd with `cat` in one pane and `pmux attach` in a
pseudo-terminal it owns. It types one key at a time and times each echo back
through the server and the attach, after the previous output goes quiet:

```sh
python3 tests/native/keystroke-latency.py --bins target/release --keys 300
```

It prints `median_ms`, `p95_ms` and `max_ms`. Build release binaries for main
and for the branch, then alternate the two `--bins` for four rounds each on a
quiet machine; a single run's max is noisy. macOS and Linux only.
