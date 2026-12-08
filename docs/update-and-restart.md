# Update and restart Prismattyc

On macOS, choose **Check for Updates…** from the Prismattyc app menu. The
check runs on launch and daily when **Automatically Check for Updates** is
enabled, which is the default. Turn it off in the app menu or set
`automatic_update_checks = false` in `config.toml`. Manual checks remain
available either way.
When a release is available, Prismattyc shows its version, up to three
highlights, and **Release Notes**, which opens the full notes in the browser.
Choose **Review Update** to open one dialog. It lists the running sessions,
and **Save and restart** confirms the pmux server restart in that step.
**Update and restart** in the command palette still opens the full review on
all platforms. **Roll Back Last Update…** restores the previous verified app.
The command-line update path remains available on all platforms.

With live updates on (the default), **Review Update**, the Linux and Windows
update notice and **Restart now** on the Plug-ins page skip that dialog: the
running sessions move to the new pmux server and keep running, so there is
nothing to confirm, and the dialog shows the update's progress instead. If the
hand-over cannot happen, nothing is stopped: the sessions keep running on the
old server, and the dialog opens with the reason, so you choose whether to
stop them and bring them back as with **Save and restart**. With
`live_update = false` the dialog asks as described below.

On Linux and Windows the app runs the same check (`pmux update --check --json`)
on launch and daily while `automatic_update_checks` is on. When a newer release
exists it shows one notice naming the version and its top change, then stays
quiet about that version until the app restarts. Click the notice to list the
running sessions and confirm **Save and restart** in that same step. **Restart
when idle** is the other choice: nothing stops now, and the pmux server
restarts after the last session ends. **Update and restart all components**
in the command palette still opens the full review below. The notice's
**Release notes** link is on that dialog and opens the full notes. The notice
itself does not install anything and never stops a session; nothing changes
until you choose an action. It is kept in Recent messages and is
hidden only by `toasts = "off"`.

## Restart now

On the Plug-ins page, **Restart now** opens the same one-step dialog when
official plug-ins are waiting for the pmux server. The running sessions are
listed immediately. **Save and restart** saves them and updates the pmux
server in that step. On macOS and Linux they keep running through it; when
they cannot, they come back from the saved configuration. **Restart when idle** leaves them
running and restarts the pmux server after the last one ends, so a pending
official plug-in can apply. That choice remembers the release and the pending
official plug-ins that were shown. It restarts only if those are still the
ones waiting when the last session ends. A newer release, or a different
plug-in set, drops the request and shows the dialog again. **Cancel** (or Esc)
withdraws a pending idle restart, and so does any completed restart. Deleting
the `restart-when-idle` file next to this server's saved spaces withdraws it
while sessions are still running. The server program is still named `pmuxd`.

## Restart without stopping sessions

On macOS, choose **Restart…** from the Prismattyc app menu. A dialog shows
what `pmux restart --plan` reports: the running sessions, which keep running,
and the app windows and MCP adapters that will restart. Choose **Restart** to
save a session configuration snapshot and then run `pmux restart`. If the
snapshot cannot be saved, nothing restarts. Running sessions move to the new
pmux server with their programs (see [Keeping programs running](#keeping-programs-running));
if that cannot happen they are saved and restored. **Roll Back Last Update…**
also saves a snapshot first and reports where it was written or why it was not.

## Update and restart all components

Choose **Update and restart all components** in the update panel. The app
checks the latest release and opens **Restart to update** with the installed
and new versions (or **Restart components** when you already have the newest
release). Restarting the app restarts its local terminals. With **Save and
restart** on macOS and Linux the programs in your sessions keep running (see
[Keeping programs running](#keeping-programs-running)); otherwise restarting
stops them. Save unsaved work in your programs first.

The footer counts the running sessions. Choose **Show** (click it, or move to
it and press Enter) to list their names, and **Hide** to fold the list again.

Choose one of these actions:

- **Save and restart** keeps your sessions. On macOS and Linux the new pmux
  server takes them over with their programs still running. When it cannot,
  they come back by themselves after the restart, with their names, split
  panes, working directories, Space ownership, agent bindings, and scrollback,
  and their programs start again. A session configuration file is also saved.
- **Restart without saving** updates and restarts without keeping the
  sessions. They are discarded.
- **Cancel** (or Esc) leaves the sessions and running components alone.

The updater downloads and verifies the release before stopping sessions.
It installs the release, then on Linux and Windows the matching official
monitor launcher (see [the command line](#check-and-install-a-release)). A
launcher that cannot be replaced is kept and named in the result with the
command to fix it; it does not stop the update. It then restarts the daemon
and supervised MCP adapters,
asks every other open Prismattyc app process to restart, and relaunches the
app you used. The result panel reports versions and failures in
full-width text. An app window that cannot restart yet (for example one that
owns blank terminals) keeps its current version. The panel then names it, shows
the version it still reports, and gives the next action: fix what it names and
choose **Update and restart all components** again, or close and reopen that
window. The update is never reported as complete while another app process
is still running the old release. A missing MCP server is reported as having nothing to restart.

While it runs, the dialog shows each step: the session check, the download,
verification, installation, and each step of the restart. With **Save and
restart** on macOS and Linux the restart steps are Saving the sessions,
Handing the sessions to the new pmux server, Checking the restored sessions,
Reconciling the official plug-ins, Restarting the MCP adapter, Relaunching the
app and Opening the windows. If the hand-over cannot happen, Stopping the old
daemon and Starting the new daemon follow it, and on Windows they replace it.
**Restart without saving** stops the sessions instead of saving them and has
no check. The relaunched app continues the same
meter, takes the last step, and shows **Update finished** (or **Restart
finished**) with one line for each step's outcome. Enter or Esc closes it;
the result panel stays open beside it. If a step fails, the dialog stays on
that step, names it, lists which steps finished and which did not start,
and shows the error with **Check again** or **Close**. A session started
while the dialog is open fails the first step, Checking the sessions, and
nothing is stopped.

`pmux restart` prints the same restart steps as lines on stderr, for example
`Starting the new daemon (3 of 5)`; `pmux restart --progress` reports them as
`pmux-progress` JSON lines instead, as `pmux update --progress` does for the
download, verify and install stages. `pmux update` without `--progress` also
prints its verify and install steps.

If the daemon still owns its instance lock but does not answer, the session
check retries before reporting an error with its command and PID. It does not
show an empty session list or stop sessions on that failure. Update, restart,
and daemon locks retry for five seconds before naming the process blocking them.
On macOS, the updater keeps a displaced app bundle while a process still maps
its executables. The result names the retained bundle and the processes using it.
Restart those components before removing the retained bundle.

## Keeping programs running

`pmux restart`, `pmux update` and **Save and restart** first ask the running
pmux server to hand its sessions to the new one. On macOS and Linux the new pmux server takes over each pane's
terminal in the same process; on Windows it is a new process that reconnects
to each pane's holder (see below). Either way the programs in your panes keep running with
their screens, scrollback and unsaved state. Nothing is restarted: the
result says the pmux server moved to the new version without stopping, and
names the sessions that kept running. App windows reconnect to their
panes by themselves. On macOS and Linux an interactive `pmux attach` in another
terminal also reconnects to its current pane, repaints the screen, and accepts
input again. If the server process is replaced or the pane no longer exists,
the attach ends. On Windows the server process always changes, so an
interactive `pmux attach` ends; run it again to reach the same pane.

How an interactive attach recovers from a lost connection:

- It retries for 5 seconds, counted from the moment it sees the connection
  drop. Each try must reach the same server process (the update keeps its
  process ID) and find the same pane.
- A different server at the same socket ends the attach at once with
  `attach server was replaced`, even if it reuses the pane's number. Keys
  typed into that attach never reach the new server.
- After one recovery, the attach must paint a frame before it can recover
  again. A connection that registers but cannot paint ends the attach. A
  server that paints and then drops again is followed again each time, still
  only while it is the same process.

The old server checks first that the new one can take its sessions. If it
cannot (an older release on either side, or a pane that does not pause in
time), nothing changes and the restart below runs instead. If the new server
does not answer within 20 seconds, the restart cannot tell whether it is
still taking over the panes. On macOS and Linux the new server runs in the old
server's process, so while that process still holds the server lock it is left
running with the sessions, and the restart fails with the reason and where the
saved sessions are. If it never answers, `pmux stop` ends it and the programs
in its panes, and `pmux up --restore-workspace` then brings the sessions back
from their last save. On Windows the new server is a process of its own: when the old one
still holds the lock and does not answer, it is stopped and the sessions come
back from the saved workspace as after a restart. A new server that answers
after those 20 seconds has the sessions: it is left running and the restart
reports them as kept. The restart stops the old server only while it runs
exactly the sessions and panes it saved, and waits for that server alone to
exit. When a session was opened or closed in the meantime, the server keeps
running and the restart is deferred. When another server holds the socket by
the time the old one is gone, it is left running and the restart fails. Set `live_update = false` in the `[mux]`
section of the config file to always restart instead.

### Pane holders on Windows

On Windows each pane's console and program run in a small pane holder
process (`pmuxd --pty-holder`) instead of inside the pmux server. A Windows
console cannot move from one process to another, so this is what lets a
server update keep Windows programs running.

In a live update on Windows the old server pauses every holder, so no output
is lost, and writes what the new server needs (each pane's screen, recent
output and holder) to a file next to the socket that only your user can read.
It tells each holder to keep its program for 30 seconds, starts the new
server and exits. The new server reads and deletes that file, reconnects to
each holder and takes over the socket. A pane whose holder it cannot reach
starts again as after a restart. Panes that run without a holder
(`pty_holder = false`) cannot be handed over, so the update restarts instead.

- The server talks to each holder over a named pipe that only your user can
  open and that refuses connections from other machines.
- When the server stops, crashes, or loses its pipe, the holder ends its
  program after a few seconds, as a pane always ended with the server before.
- Each holder runs the `pmuxd.exe` of the release that started it. Updates
  install every release into its own folder and never delete one, so a
  running holder never blocks an update.

To run panes inside the server instead, set `pty_holder = false` in the
`[mux]` section of the config file. New panes follow the setting; panes that
already run keep how they started.

## Restarting the sessions

With **Save and restart**, when the sessions are not handed over, the updater
records the sessions before stopping the daemon, stops it in order so every pane's scrollback is written, and
starts the new daemon with that workspace. Sessions keep their IDs, so the
relaunched app reopens your tabs on them without asking again. Each pane
starts in its saved directory and runs what it was running: the foreground
command of an interactive shell, or the pane's own launch command. Programs
start fresh; unsaved program state is not kept. The result names the sessions
that came back and any that did not.

The session configuration file stays available. If the relaunched app comes
from a release that cannot restore sessions by itself, it offers **Restore
sessions** or **Keep configuration for later** instead. That restoration
recreates missing sessions in their saved directories and relaunches their
commands, without their scrollback. It leaves existing sessions alone, so
retrying does not replay a command into a running session.

A program that reports how to resume itself (see
[Program resume](program-resume.md)) comes back with the command it reported,
when that command is trusted. For a program launched directly in a pane, saving preserves its original
command and arguments. For an interactive shell, it captures the current
foreground command instead. Known agents omit their startup prompt when
restored. Claude, Codex, and Hermes keep an explicit saved conversation
selector and recognized model, configuration, and permission options. Hermes
also keeps its profile and provider options. Without a saved selector, Claude
uses `--continue` and Codex uses `resume --last`. Hermes replaces a startup query
with `chat --continue`. Without a query or selector, Hermes reopens an ordinary
chat, which also works for profiles with no conversation history. Hermes drops
query files, attachments, and single-query output modes. Its non-chat
subcommands keep their arguments. Other known agents reopen
without startup arguments. For Claude, Codex, and Hermes, unknown options and
subsequent arguments are omitted because their meaning cannot be determined
safely.

Restore reports sessions with unavailable working directories and continues
restoring the other sessions. It checks every pane's saved directory before
creating that session. Recreate a missing directory or correct its path in a
copy of the configuration, then retry. Existing sessions are left alone.

To save or restore a configuration from the command line:

```bash
pmux session-config save session-configuration.json
pmux session-config restore session-configuration.json
```

Save requires a new filename. Restore runs saved commands, so use a file you
trust. If an update or restart fails, the result names the failure and the
saved configuration location. A failed installation leaves sessions running.

## Check and install a release

```bash
pmux update --check
pmux update
pmux versions
```

`pmux update` is the one command for an update. It installs the newest
release, includes its official monitor launcher on Linux and Windows, restarts
what can restart, and ends with one receipt:

```text
Updated Prismattyc 0.3.72 to 0.3.73.
  Core: installed 0.3.73
  Monitor launcher: installed 0.3.73
  Daemon: updated_live
  Sessions: kept (kept running: work, notes)
  Official plug-ins: reconciled
  App window 4211: restarted
  MCP adapter: restarted
```

Sessions keep running. The restart is the same as `pmux restart`: app windows
and MCP adapters restart, and running sessions move to the new pmux server.
Anything that has to wait is listed under **Next** with what to do. When the
newest release is already installed, the command still checks the monitor
launcher and restarts only components still running an older release.

- `pmux update --no-restart` installs the release and the launcher without
  restarting anything. The receipt lists the components still on the old
  release.
- `pmux update --json` keeps the install-only report that apps use. Add
  `--restart` or `--no-restart` for the complete update with a JSON receipt.
- The command exits non-zero when a step failed, after printing the receipt. A failed official plug-in reconciliation is one of those steps: the receipt names each failure.

The launcher step uses the new release's updater. An existing launcher is
replaced only when it has a repair receipt or matches the official launcher
of the release installed before the update; otherwise it is kept and the
receipt names the repair command below. An updater from 0.3.72 or earlier
installs only the core; run `pmux update` once more after it to include the
launcher and restart.

The release channel starts at **0.2.0** in **Moonbase2090/Prismattyc**.
That repository will start with fresh git history. Update uses release
versions and assets. It does not need a checkout or shared commit history.
Before the first release exists, the check reports that no usable release
is available. It leaves your installation unchanged.

Update accepts stable, immutable releases from the configured repository.
A release tag without a hyphen, such as `v0.3.0`, is offered by `pmux update`
and the app menu. Prereleases such as `v0.3.0-rc.1`, `v0.3.0-rc.2`, and
`v0.3.0-rc.3` are not offered. Opt in with
`pmux update --pre`, which selects the newest immutable release, including
prereleases. The app menu stays on the stable channel.
On Linux and Windows it downloads the six binaries for your platform.
On macOS it downloads the universal app zip. It verifies asset names,
origins, sizes, and SHA-256 digests. Linux and Windows also check the
reported version of each binary. macOS checks the app's code signature,
Developer ID Team ID, Gatekeeper assessment, and the reported version of
`pmux` inside the bundle. All checks must pass before activation. The update
lock prevents concurrent installations and rollbacks.

GitHub supplies the metadata over HTTPS. This verifies integrity against
that metadata; it is not an independent signature verification or a full
TUF implementation. Release maintainers must protect the publishing account
and enable immutable releases.

On Linux and Windows, the release installer manages a complete existing binary installation.
It keeps version directories under `$XDG_DATA_HOME/prismattyc/updates`
(default: `~/.local/share/prismattyc/updates`). It preserves the original
binaries for rollback. A failed or interrupted download does not activate
partial binaries. Retry `pmux update` after correcting the reported problem.
Use `--bin-dir /absolute/path` to select the installation when running from
a build tree. An incomplete existing installation must be repaired first.

Linux release assets use `x86_64-unknown-linux-gnu` or
`aarch64-unknown-linux-gnu`. Windows uses `x86_64-pc-windows-msvc`.

### Replace an older activity monitor launcher

`pmux update` includes the launcher. Repair it by hand when the receipt says
the existing launcher was kept, or after an updater from 0.3.72 or earlier.
On Linux and Windows, update the core first. Then start a second command
to repair `pmux-activity-monitor` for that installed core release:

```bash
pmux update
pmux update --repair-monitor-launcher --from-monitor-version 0.3.52 --check
pmux update --repair-monitor-launcher --from-monitor-version 0.3.52
```

Replace `0.3.52` with the official version of your existing monitor executable.
The older updater only knows its six core executables. The second command
uses the new updater even when the core is already current. It selects the
exact installed core tag and verifies the downloaded frontend's embedded
plug-in bundle against that core. It leaves sessions and the daemon running.
On macOS, replace the verified application bundle instead.

The source version hint establishes ownership by comparing the existing
file with its immutable official asset. Repair never runs the old monitor.
It refuses unknown bytes, symlinks, reparse points, and files from another
installation. Preserve an unknown file before moving it out of the way.
When the launcher is absent or has a repair receipt, omit the source hint.
`--bin-dir` must match the active core receipt. `--check` verifies the repair
without replacing the launcher or writing its receipt and backup.

Repair keeps the previous verified bytes and a separate receipt under
`prismattyc/updates/monitor-launcher`. Retry after a sharing or replacement
failure. A prepared receipt accepts its recorded old or new bytes and
refuses an unrelated change. Core rollback restores its six executables
and preserves this separate launcher, receipt, history, and backup. After
core rollback, use a launcher compatible with the selected core before
opening the monitor. Repair requires a core that supports contained plug-ins.

On macOS, the updater downloads `Prismattyc-<tag>-macos-universal.zip`.
It checks that zip against the GitHub asset digest and against
`SHA256SUMS-macos`. When the release publishes
`manifest-macos-universal.json`, that hash must match too. The updater
unpacks the zip in a temporary directory, checks its Developer ID Team ID
with `codesign`, and checks Gatekeeper with `spctl`. It verifies the release
version inside the bundle before and after the swap. If a check or swap fails,
it restores the installed app. After a successful update, it keeps the
previous app bundle for rollback. Releases from v0.2.21 onward publish the
universal zip and `SHA256SUMS-macos`.

The app menu and maintenance panel share the complete update flow above.
`pmux update` installs and restarts without stopping sessions. Use the app's
complete update flow when you are ready to save, stop and restore sessions so
they run on the new release too.

The maintenance panel shows the update source, versions and explanations as
details, not as menu rows. A result starts with a status: Up to date, Update
available, Restarted, Restart incomplete, Restart failed or Failed. Only the
actions can be selected, with the arrow keys or the pointer, and each action
keeps its description. When an update is available, the result offers
**Update and restart all components** first, then **Back to update and
restart**. Escape closes the panel as before.

The bundle that gets replaced is the `Prismattyc.app` that contains the
running command. Otherwise the updater uses `/Applications/Prismattyc.app`
when that app exists, then `~/Applications/Prismattyc.app` when that app
exists. A first install uses `/Applications/Prismattyc.app` when that
folder is writable, and `~/Applications/Prismattyc.app` when it is not.
When the chosen app's folder is not writable, the update stops. The
installed app stays where it is. The error names the app and the folder,
and tells you to run the update with admin rights or to move
`Prismattyc.app` to `~/Applications` and update again.

If no asset matches, or more than one asset matches, the error names the
platform and target, lists the release asset names, and prints the DMG
and zip links so you can replace the app by hand.

Restore the previous installation on any platform:

```bash
pmux update --rollback
```

On Linux and Windows, update and rollback change installed binaries.
On macOS, update and rollback replace the app bundle. A running host keeps
its current code until it restarts. The in-app complete update flow asks for permission to stop sessions and
restart the daemon. The separate safe restart command leaves a daemon with
active sessions on its current version.
`pmux versions` reports both.
MCP reports the adapter version separately from its long-lived supervisor.
Restart updated hosts before upgrading a daemon from a pre-reflow version.
New hosts replay resize events from older daemons with their original grid
semantics. Reflow starts when the daemon also runs the new build.

## Restart components

```bash
pmux restart --plan
pmux restart
pmux restart --host
pmux restart --mcp
pmux restart --daemon
```

| Component | Restart behavior |
| --- | --- |
| Host | Save window views, replace the host process, and reconnect to live mux sessions. Defer if a window owns blank terminals, has an unfinished Space operation, or displays an exact secondary pane that the session-based cache cannot restore. A window from 0.3.72 or earlier that has had nothing to draw for a few seconds stops answering; it is reported as `idle`; close and reopen it to run the new release. |
| MCP | Restart registered supervised adapters. Keep the client connection. Report interrupted requests; never replay tool calls. |
| Daemon | With no sessions, restart. With running sessions, hand them to the new pmux server. If it refuses, or does not answer within 20 seconds, save the sessions, stop the old server in order and start the new one with them. Defer only when both fail, and say why. |

The default restarts every safe component. The receipt's `sessions` entry
names the sessions that kept running (`kept`), the ones that came back from
the saved workspace with their programs started again (`restored`), and any
that did not come back (`failed`). The save, ordered stop and start run in a
detached helper, so they finish even when the calling pane is one of the
sessions; the command waits up to a minute for its result and otherwise
names the helper and its log. A deferred component remains
running. Close blank terminals before restarting their host. Older hosts
and unsupervised MCP adapters must be restarted through their launcher.
The daemon checks that it is empty atomically and refuses later requests
once shutdown starts. An older daemon cannot perform this safe idle restart.
Use its existing stop procedure or explicitly select `--stop-sessions`.
A timeout means that the result is unknown. Inspect the reported receipt
and running versions before attempting another restart.

To deliberately stop every daemon session and restart it:

```bash
pmux restart --daemon --stop-sessions
```

This command terminates running programs in every session. It starts a
detached helper so the restart can finish even when the calling pane closes.
The command reports the helper PID and log path. The complete update flow selects this option only after you confirm the
listed sessions may be stopped.

## Build from development source

```bash
pmux update --source --all
pmux update --source --host
pmux update --source --mux
```

`--source` explicitly selects the developer workflow. It pulls and builds
source. Ordinary Update uses release artifacts.
The source workflow verifies the reviewed plug-in bundle before installing
any binary and passes the same bundle to each build. `--mux` also installs
the thin activity monitor launcher. If the checkout has no reviewed bundle
pin, preparation stops before installation. An explicit private candidate
can be selected with `PRISMATTYC_PLUGIN_BUNDLE_DIR` for development.


## Uninstall

`pmux uninstall` (equivalently `prismattyc uninstall`) is one shared command,
like `update`. It removes everything Prismattyc installed or wrote on this
machine, on macOS, Linux and Windows.

```bash
pmux uninstall --dry-run     # list what would be removed; remove nothing
pmux uninstall               # remove everything, after a prompt
pmux uninstall --yes         # remove everything, no prompt
pmux uninstall --keep-data   # remove everything except Spaces and config
```

Behavior:

- The daemon and sessions are stopped first, after a printed warning. A
  runtime directory that still hosts a live daemon is **refused** (never
  deleted) with an error telling you to stop it first — uninstall can never
  pull a live socket out from under a running daemon.
- The full list of paths is printed, grouped by category, before anything is
  removed.
- Without `--yes`, it asks for confirmation. `--yes` (or `-y`) skips the
  prompt. In a non-interactive context, confirmation is required, so pass
  `--yes` in scripts.
- `--dry-run` (or `-n`) prints the plan and exits without removing anything.
- The default removes everything, **including** Spaces and config data.
  `--keep-data` keeps Spaces, layouts, the mailbox, session state and
  `config.toml`.
- Anything that cannot be removed is reported with **what** could not be
  removed, **why**, and the **fix**; every other item is still removed.
- The exit status is non-zero if anything is left behind. The command ends by
  confirming Prismattyc is fully gone, or by naming the leftovers.

Path safety: only paths in the computed inventory are removed. There is no
globbing outside Prismattyc's own directories, and symlinks are removed as
links — the target a symlink points at is never followed or deleted. Host-global
paths (`/Applications`, the shared `/tmp/prismattyc-<uid>` runtime dir) are
included only when your user directories are at their real defaults; an
invocation with a redirected (sandboxed) `HOME`/XDG never targets the real
system app or the shared runtime dir. Empty `prismattyc/` parent directories
inside a shared config or data home may remain; they hold nothing and are safe
to leave or remove by hand.

### What is removed (inventory)

The inventory is computed from the same base directories the installer and
self-updater use (`$HOME`, `$XDG_CONFIG_HOME`/`%APPDATA%`,
`$XDG_DATA_HOME`/`%LOCALAPPDATA%`, `$XDG_RUNTIME_DIR`, `$CARGO_HOME`), so it
follows your environment overrides.

| Category | Paths |
| --- | --- |
| Binaries / launchers | `pmuxd`, `pmux-attach`, `pmux-mcp`, `prismattyc`, and `prismattyc-host` in `~/.local/bin` and `$CARGO_HOME/bin` (default `~/.cargo/bin`). Linux and Windows also remove `pmux` and `pmux-activity-monitor` from those directories. |
| App-managed `pmux` link (macOS) | `~/.local/bin/pmux` and `/usr/local/bin/pmux` only when each is a symlink to the app's bundled executable with a matching `.pmux-prismattyc-shim.json` record. Other `pmux` files and links, including `~/.cargo/bin/pmux`, are left alone. |
| App-managed `pmux-activity-monitor` link (macOS) | The same directories, only when the link points at the app's bundled monitor with a matching `.pmux-activity-monitor-prismattyc-shim.json` record. |
| App bundle (macOS) | `~/Applications/Prismattyc.app`, `/Applications/Prismattyc.app` |
| Install tree (Windows) | `%LOCALAPPDATA%\Programs\Prismattyc`, `%LOCALAPPDATA%\Prismattyc\run` |
| Self-update store | `$XDG_DATA_HOME/prismattyc/updates` (versions, `current`/`previous`/`legacy` links, `installation.json`, `update.lock`) |
| Runtime state | `$XDG_RUNTIME_DIR/prismattyc/` and `/tmp/prismattyc-<uid>/` (sockets, `*.pid`, `*.log`, `*.host.pid`, `*.host.ack`) |
| Data (`--keep-data` keeps) | `$XDG_DATA_HOME/prismattyc/{mail.db,session-agents.json,walkthrough.json,spaces/,layouts/}` |
| Config (`--keep-data` keeps) | `$XDG_CONFIG_HOME/prismattyc/config.toml` |
| OS integration | Linux `.desktop` entry and hicolor icons under `$XDG_DATA_HOME`; `~/.config/systemd/user/pmuxd.service`; man pages under `$XDG_DATA_HOME/man/man1`; `~/.terminfo/p/prismattyc*` |

### Manual uninstall

If the command is unavailable (for example, the binaries are already gone),
remove the same inventory by hand. Adjust the base directories for your
environment overrides. On macOS, uninstall removes `pmux` only when its link
and `.pmux-prismattyc-shim.json` record identify the app-managed link. It
leaves `~/.cargo/bin/pmux` and other unowned `pmux` files alone. When you clean
up by hand, check the link and record before removing either `pmux` link.

macOS / Linux:

```bash
# Stop the daemon first.
pmux stop 2>/dev/null || true

# Linux binaries and launchers.
if [ "$(uname -s)" = Linux ]; then
  rm -f ~/.local/bin/{pmux,pmuxd,pmux-attach,pmux-mcp,prismattyc,prismattyc-host}
  rm -f ~/.cargo/bin/{pmux,pmuxd,pmux-attach,pmux-mcp,prismattyc,prismattyc-host}
fi

# macOS launchers other than pmux.
if [ "$(uname -s)" = Darwin ]; then
  rm -f ~/.local/bin/{pmuxd,pmux-attach,pmux-mcp,prismattyc,prismattyc-host}
  rm -f ~/.cargo/bin/{pmuxd,pmux-attach,pmux-mcp,prismattyc,prismattyc-host}
fi

# macOS app bundle.
rm -rf ~/Applications/Prismattyc.app /Applications/Prismattyc.app

# Self-update store, data and config.
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}"
rm -rf "$DATA/prismattyc/updates"
rm -rf "$DATA/prismattyc/spaces" "$DATA/prismattyc/layouts"
rm -f  "$DATA/prismattyc/mail.db" "$DATA/prismattyc/session-agents.json" "$DATA/prismattyc/walkthrough.json"
rm -f  "$CONFIG/prismattyc/config.toml"

# Runtime state.
rm -rf "${XDG_RUNTIME_DIR:-/tmp}/prismattyc" "/tmp/prismattyc-$(id -u)"

# OS integration (Linux desktop entry, icons, systemd unit, man pages, terminfo).
rm -f "$DATA/applications/prismattyc-host.desktop"
rm -f "$DATA"/icons/hicolor/*/apps/prismattyc.png "$DATA"/icons/hicolor/scalable/apps/prismattyc.svg
rm -f "$CONFIG/systemd/user/pmuxd.service"
rm -f "$DATA"/man/man1/{prismattyc,prismattyc-host,pmux,pmuxd,pmux-attach,pmux-mcp,pmux-pane-write}.1
rm -f ~/.terminfo/p/prismattyc ~/.terminfo/p/prismattyc-host
```

Windows (PowerShell):

```powershell
Remove-Item -Recurse -Force "$env:LOCALAPPDATA\Programs\Prismattyc"
Remove-Item -Recurse -Force "$env:LOCALAPPDATA\Prismattyc\run"
Remove-Item -Recurse -Force "$env:LOCALAPPDATA\prismattyc\updates"
Remove-Item -Force "$env:APPDATA\prismattyc\config.toml"
# Remove the Start Menu shortcut and the user PATH entry that the preview installer added.
```

## When the pmux server is stopped

The app starts the pmux server on every launch. If that start fails, the
window still opens and shows the reason, with **Try again** (Enter) and
**Open a local shell**. While the server is stopped, starting or failed to
start, a window with no local shell shows one card in place of its session
panes; a short gap during a restart does not show it. **Start the pmux
server** (Enter) starts it again and the Space's sessions reattach. While the
server is down, the new-tab key opens a local shell instead of a new session.
