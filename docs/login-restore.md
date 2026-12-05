# Login and workspace restore

**Start at login and restore workspace** is in Spaces settings. The
`start_at_login` config key controls the same setting. New installations
default to `false`. On the first launch after an upgrade, an existing saved
workspace defaults to `true`. An explicit choice always wins. Registration
records that choice so a new installation stays opt-in after saving a Space.
CLI-only starts record the initial default beside the checkpoint before
creating sessions. An explicit config value overrides that record.

| Command | Effect |
| --- | --- |
| `pmux login enable` | Enable restore and register this instance at login. |
| `pmux login disable` | Remove its login registration and stop supervision. Live sessions continue. |
| `pmux login status` | Report the setting, registration, and saved workspace. |
| `pmux login sync` | Reconcile registration with config. The host runs this at startup and after a setting change. |
| `pmux doctor` | Include login restore status with daemon diagnostics. |

The usual `--instance NAME` and `--socket PATH` options select the instance.
The preference is shared by instances. Each registered instance has its own
service and checkpoint. After an explicit `pmux stop`, supervision stops
until the next login or service start. `pmux up` can start the daemon again.

## Crash supervision

The daemon always runs under a supervisor, whether or not start at login is
on. `pmux up`, the app, and every command that starts a missing daemon start
the registered login service when there is one (`launchctl kickstart` on
macOS, `systemctl --user start` on Linux), so the service's restart rules
apply. Without a registered service, and always on Windows, `pmux up` runs
the same supervisor as `pmux login supervise`, detached from the caller. A
daemon that was started some other way is adopted: the next `pmux up` or app
launch puts a supervisor in front of it. `pmux up -- PROGRAM` and
`PRISMATTYC_UNSUPERVISED=1` start an unsupervised daemon as before.

When the daemon dies without an orderly stop, the supervisor writes
`<socket>.crash.json` with the time, a short cause (for example "too many
open files", a panic message, or "killed by SIGKILL"), and the daemon's last
log lines. It starts the daemon again with the saved workspace, which then
records how many sessions it restored. The app shows a notice that does not
take focus: "Server restarted after a crash at 6:06 (too many open files);
126 sessions restored". A click dismisses it, and it stays in Recent
messages.

Restarts back off from 1 second, doubling to at most 30 seconds. A daemon
that ran for a minute resets the count. After 5 quick crashes in a row the
supervisor stops and keeps the cause: the app's server card shows it, and
`pmux up` and `pmux restart` print it with the last log lines before trying
again. A start that fails at once reports the cause and the log tail instead
of only a generic failure.

## Login services

| Platform | Registration | Restart behavior |
| --- | --- | --- |
| macOS | Per-user LaunchAgent named `dev.prismattyc.pmuxd.<instance-hash>.plist` | RunAtLoad, KeepAlive on failure, 10-second launchd throttle. |
| Linux | A systemd user unit with the same name and a `.service` extension | Enabled for `default.target`, restart on failure after 10 seconds. Requires a user service manager. |
| Windows | Per-user Startup shortcut with the same name and a `.lnk` extension | Starts the supervisor at login. The supervisor restarts a crashed daemon. |

The generated macOS LaunchAgent and Linux user unit set the open-file limit
to 8192, or to the hard limit when that is lower. The next `pmux login sync`,
including the one the host runs at startup, rewrites an existing registration.
No prompt is shown.

Each registration runs the installed `pmux login run` supervisor without a
host window. The supervisor adopts an existing daemon or starts one, and
handles crashes as described under [Crash supervision](#crash-supervision).
A second supervisor exits without starting children.

The daemon takes an OS file lock before it creates PTYs, then checks the
socket. The lock file stays in place after exit so concurrent starters
cannot lock different files. Only the bound daemon publishes its PID.
Concurrent `pmux up` callers wait for the lock owner to finish startup.

Registration uses the stable installed launcher when an update receipt is
available. `pmux uninstall` unloads and removes these registrations before
removing the executable. `--keep-data` preserves the workspace checkpoint.

## Saved state

A daemon its supervisor started (the default, see
[Crash supervision](#crash-supervision)) checkpoints its workspace whether or
not start at login is on, and starts from the saved workspace, so a crash, a
stop and a later `pmux up` all bring the sessions back. Start at login then
only decides whether the daemon starts when you log in. A daemon started some
other way checkpoints and restores only while start at login is on.

The daemon checkpoints right after it starts, then once per second when
something changed, and at orderly shutdown. If the supervisor adopted a
daemon that did not keep the checkpoint current and that daemon crashes, the
supervisor does not restore the older saved workspace: it starts the next
daemon fresh and moves the old file to `workspace-set-aside-<time>.json` in the
same directory. If the file cannot be moved, the next daemon still starts
fresh without it. The
checkpoint never changes the start at login setting or its default. The
private, versioned JSON file is under the Prismattyc data
directory's `workspaces/<instance-hash>` directory. Atomic replacement keeps
a partial write from replacing the last complete checkpoint. The key stays
stable when reboot removes the runtime directory or its socket.

The checkpoint contains session, window, and pane IDs; the next unused IDs;
names and titles; split layouts and sizes; launch specifications and working
directories; agent names; Space ownership; and the last registered host's
tabs and focus. Headless mailbox sessions are included. Mail remains in the
existing durable mailbox database. Controller leases and PIDs are never
restored.

The first restore without a checkpoint imports this instance's saved Spaces
and opens the most recently saved Space in the host. Older files receive
stable ownership IDs under the Space mutation lock before clients attach.
Conflicting session
names in those files produce an error. Later restarts use the exact
checkpoint, including an intentionally empty workspace. A malformed
checkpoint produces an error before starting children and remains available
for repair.

Restoration starts new processes from the saved launch specifications.
Foreground jobs in interactive shells follow `mux.space_open_runs_commands`:
agent sessions by default, all sessions with `"all"`, or no foreground replay
with `"none"`. The policy is checked again at restore time. Explicit launch
arguments remain the pane's launch specification. In-memory application
state, shell variables, and terminal scrollback are not process checkpoints.
When capture replaces a versioned executable path with a stable alias, it
accepts only an executable symlink found on the process's `PATH`. Restore
resolves that saved alias against the restored shell's `PATH`.
An abrupt crash can lose changes since the last checkpoint.

An already running older daemon continues undisturbed. It begins writing
checkpoints after it next starts with the new executable. Its saved Spaces
provide the initial migration state.

## Saving when the system ends the server

The server saves its workspace and every pane's scrollback before it stops
when the system ends it, whether or not start at login is on:

- SIGTERM and SIGHUP (launchd sends SIGTERM at logout and power-off on
  macOS; systemd sends it when it stops a service or shuts down; a plain
  `kill` does too) end the server in order, as `pmux stop` does, after a
  save.
- On Linux the server holds a systemd-logind delay inhibitor for shutdown
  ("Saving terminal sessions" in `systemd-inhibit --list`). When logind
  announces the shutdown, the server saves and releases the inhibitor at once;
  logind waits at most its `InhibitDelayMaxSec` (5 seconds by default).
  Without logind or a system bus the server runs as before and SIGTERM still
  saves.
- On Windows a hidden window receives the session-end message (logoff,
  restart, shut down). The server saves and lets Windows go on within 5
  seconds. It never blocks the logoff.

The log says what ended the server and how many sessions it saved, for
example `pmuxd: SIGTERM: saved 4 sessions before stopping`. The next start
with the saved workspace (`pmux up --restore-workspace`, or any start while
start at login is on) brings back the layout and the scrollback.

## Layout history

Whenever the checkpoint changes, the server also keeps a copy of it in
`snapshots/` beside the checkpoint, at most one every 15 minutes, and keeps
the newest 48 (about twelve hours of changes).

| Command | Effect |
| --- | --- |
| `pmux workspace snapshots` | List the snapshots, newest first: ID, time, session count and names. `--json` prints them as JSON. |
| `pmux workspace snapshots restore ID` | Make snapshot ID the saved workspace. The server must be stopped (`pmux stop --save`); the workspace it replaces is kept as a new snapshot. Then `pmux up --restore-workspace`. |

## Host startup

The host offers **Restore workspace** as its first action. With login restore
enabled, it starts or connects to the daemon in the background and restores
after three seconds. Keyboard navigation cancels the countdown. **Esc**
keeps a fresh window and saves an empty host view for the next launch.
Running sessions stay alive and leave that saved Space, so they can be
attached again. They are not stopped. The choice waits until daemon startup
finishes, so a restore cannot put those sessions back afterwards.
`space_startup = "fresh"` overrides automatic host
restore. The daemon can restore and run sessions while the host is closed.

Host-owned blank terminals retain the separate
[`restore_blank_terminals` setting](config.md#restore-blank-terminals-after-restart).

## Verification

`cargo test -p prismattyc-mux --test workspace_restart` exercises the real
daemon and CLI in private directories. The `sigterm-save` case sends SIGTERM
while a pane writes output and checks the layout and the scrollback tail
after the restore; `snapshots-cli` lists and restores layout snapshots.
`python3 scripts/test-save-on-shutdown.py --bins DIR` ends a private server
the way each OS does (SIGTERM, or WM_ENDSESSION on Windows) and runs in CI
on Linux, macOS and Windows. The cases cover duplicate daemon
starts, concurrent CLI starts, reboot with runtime-directory deletion,
foreground replay and policy changes, crash supervision, intentional stop,
Space migration, explicit opt-out, and malformed checkpoint preservation.
The `up-crash-restart` case SIGKILLs a daemon started by plain `pmux up` and
checks that it comes back with its sessions and a recorded cause. The
`crash-loop` case makes every restart fail with "Too many open files" and
checks the backoff, the stop after 5 crashes, and the cause that `pmux up`
and `pmux restart` print.

`python3 tests/native/login-restore-e2e.py --bins target/debug --host` also
opens the real host and checks automatic restore through its render status.
The `--case service` mode installs, exercises, and removes a private macOS
LaunchAgent. Other cases do not register a login service.

The neutral Linux demo uses `--case reboot --host --capture FILE.mp4` under
Xvfb. It records the restore prompt and the restored workspace.
