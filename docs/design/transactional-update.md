# Transactional update with automatic rollback

Status: **plan, not shipped behavior.** This note changes no code. It says
how a pmux server update becomes a transaction: the new server runs as a
trial, commits only when it is healthy, and otherwise the previous verified
version comes back with the same running sessions. It ends with a failing
test matrix and one-seat slices.

Base: `origin/main` `5973d8e9`. References name the file and function. Each
slice re-checks the functions it names against `main` when it starts.

Goal: **a failed update leaves the user exactly where they were.** The same
release keeps running, the same programs keep running in the same panes, and
the receipt says the update was rolled back and why.

## How an update replaces the server today

`pmux update` installs the release (`release_update::run_install`, which
stages and verifies the binaries, then swaps the `current` link with
`activate`; on macOS `install_macos_bundle` replaces the app bundle). The
complete update then runs the new `pmux restart`
(`release_update::complete::restart`).

`pmux restart` with sessions running (`bin/pmux/lifecycle.rs`):

1. Writes the update workspace (`Workspace::for_update`), the fallback.
2. Probes the new `pmuxd` with `--handoff-probe` (`handoff::probe`, 5 s
   deadline) for the record formats it reads.
3. Sends `HandoffUpgrade`. The server quiesces its panes and, on unix, calls
   `handoff::exec`: it **execs the new binary in its own process**, with every
   PTY master, the listening socket and the instance lock kept open. On
   Windows it starts the successor and exits; pane holders keep each program
   for `HANDOFF_GRACE_MS` (30 s).
4. Waits for a server of the new version on the socket
   (`wait_for_new_server`). On `Lost`, it stops whatever is left, writes the
   workspace and restores the sessions with `up --restore-workspace`.

The exec is the point of no return. Its own comment says so: "Nothing can go
back to this server now. Exiting hangs up the panes; the saved workspace
restores them as after a restart." If the new server dies after the exec,
the kernel closes the last copy of every PTY master, every program gets a
hangup, and the restore starts fresh shells and relaunches saved commands.
The `current` link still names the new release, so the restore also runs the
release that just failed.

### The 0.3.89 failure

Update from 0.3.88 to 0.3.89 with 60 sessions:

1. The new `pmuxd` was **SIGKILLed while starting**, after the exec. Who sent
   the signal is not confirmed yet (a separate fix is in progress).
2. Every pane hung up.
3. The automatic fallback restore hit **EMFILE** at the launchd soft
   open-file limit of 256.
4. Every pane came back as a fresh shell, and saved agent commands were
   relaunched.

No step in this chain could bring the old server back, because the exec had
already replaced it. Raising the open-file limit (in progress separately,
and already partly on `main`: `rlimit::raise_nofile_limit` and the login
service limits) fixes step 3. It does not fix steps 1 and 2: any crash of the
new server during the hand-over still loses every running program.

## Other gaps found

- **`handoff::exec` failing exits the old server.** If `exec` itself fails
  (missing file, wrong architecture, permission), the old process is still
  intact with every descriptor, yet `pmuxd.rs` calls `exit(1)` and the panes
  hang up. The standby below covers this case: it sees the server exit and
  rolls back with the panes kept.
- **Update subprocesses without a deadline.** `complete::capture` runs the
  install, launcher repair, `versions` and `restart` steps with
  `wait_with_output` and no deadline. The app's `update_flow::run_with_progress`
  waits on `child.wait()` with no deadline. A hung step hangs the update and
  the dialog.
- **No durable record of an update in flight.** If the machine stops during
  the hand-over, the next start cannot tell an update in progress from a
  normal start. It runs whatever `current` names.
- **The rollback target is kept but not protected.** Linux and Windows keep
  the previous version directory behind the `previous` link. macOS keeps the
  displaced bundle as `previous_app` / `previous_version` in the macOS app
  state and discards only the bundle from the update before. But nothing
  verifies the target before a live update, a later update replaces it, and
  using it takes a manual `pmux update --rollback` that reports
  `restart_required`.
- **"Skip and continue"** in the app's preflight dialog
  (`update_flow::Action::SkipAndContinue`) continues into `begin_install`,
  which restarts a server that KeepAlive brought back. The acceptance rule is
  that Skip never stops the server. The matrix below adds a test for every
  Skip, Later and Cancel choice.

## Options considered

| Option | Why not |
|---|---|
| **Better fallback restore only** (raise limits, restore faster) | Restores the layout and relaunches commands, but every running program and its unsaved state is still lost. It is the current fallback made more reliable, not a rollback. |
| **Start the new server as a separate process, old one waits** | The programs are children of the server process. A separate new server cannot wait for them or get their exit status, and the old process would have to stay alive as their parent indefinitely. The in-place exec exists to keep that parent. |
| **Probe harder before the exec** (run the new binary longer, check signatures) | Worth doing, and the probe already runs the binary. But the 0.3.89 kill happened after a successful probe. Any check before the exec leaves the window after it unprotected. |
| **Updater (the new `pmux`) holds the panes** | The updater is a separate process with no access to the server's PTY masters. Only the server can hand them on. |

## Recommended approach: trial, standby, commit

The exec stays, because it keeps the programs' parent. What changes is that
the exec is no longer the point of no return.

### 1. A durable pending-update record

Before the old server is touched, the updater writes
`{stem}.update-pending.json` beside the socket: write to a temporary file,
fsync it, rename it over the target, fsync the directory. It holds:

- `from_version`, `to_version`;
- the **rollback target**: the previous verified install (version directory
  on Linux and Windows, the kept app bundle on macOS), with the digests
  checked at install time;
- `phase`: `installed` → `trial` → `committed` or `rolled_back`;
- `trial_deadline` and `attempts`;
- the workspace snapshot path written by `Workspace::for_update`.

Every phase change is another atomic write. The record is deleted after
`committed` or `rolled_back` is reported in the receipt.

### 2. A standby that keeps the panes

Just before the exec, the old server starts a **standby**: the previous
`pmuxd` binary (the rollback target, not the running file) with
`--update-standby`. It inherits duplicates of every PTY master, the listening
socket, the instance lock and the handoff record descriptor. It opens nothing
else, so it needs only `panes + 8` descriptors and cannot hit EMFILE where the
server did not.

While the standby lives:

- the PTY masters stay open, so **no program gets a hangup** even if the new
  server dies. The standby inherits every descriptor at the **same number**
  (they are passed without remapping), so the record's descriptor numbers
  stay valid for the rollback exec below;
- the standby **leaves the service job**. It calls `setsid` first, so it is in
  its own session and process group. The launchd job already sets
  `AbandonProcessGroup` and the systemd unit `KillMode=process`
  (`login.rs`), so when the job's process is killed or restarted, the job's
  other processes are left running. Slice 4 makes both settings a tested
  requirement, and rows 8 and 19 run under a real launchd job and a real
  systemd user unit. A full logout or shutdown still ends it; that is the
  no-standby case in section 5;
- the instance lock stays held, so a supervisor restart (launchd KeepAlive,
  systemd `Restart=on-failure`) cannot start a fresh server that restores
  over the top. A `pmuxd` that finds the lock held and a record in `trial`
  waits for the standby to finish instead of failing;
- the standby does nothing on the input or render path. It sleeps on two
  events: the commit signal and the server process ending (`kqueue`
  `EVFILT_PROC` on macOS, `pidfd` on Linux, a process handle on Windows),
  with the trial deadline as a timeout.

### 3. The trial and the commit

The new server adopts the panes exactly as today (`handoff::adopt`). It is
**healthy** when it has adopted every pane the record names, answers
`ServerInfo` with its version on the socket, and has saved the workspace
once. It then writes `phase: committed` to the record and signals the
standby, which closes its duplicates and exits. Writing the record first
means a lost signal cannot cause a rollback of a healthy server: before
acting, the standby rereads the record and asks the socket itself.

### 3a. The updater during the trial

Today, when `wait_for_new_server` returns `Lost`, `pmux restart` stops what is
left, writes the workspace and runs `up --restore-workspace`. With a standby
that is rolling back, that would stop the server and restore over it.

So the updater reads the record before any fallback:

- While the phase is `trial`, it waits for `committed` or `rolled_back`, up
  to the trial deadline plus 30 s, and **never** runs the stop-and-restore
  fallback. `committed` reports `updated_live`. `rolled_back` reports
  `rolled_back` with the reason.
- If neither comes by then, it reports `undecided`, stops nothing and leaves
  the standby or the next start to decide. The receipt says to run
  `pmux versions`.
- The stop-and-restore fallback runs only when no record is in `trial`: the
  hand-over was refused before the exec, or the server is from a version
  without the standby.

### 4. Rollback

On the server ending, or the deadline passing with no commit (default 20 s,
longer than the slowest adopt measured on the proof machines, then fixed by
the proof):

1. If the server process is still alive (hung), the standby kills it.
2. The standby reinstalls the rollback target (`release_update::rollback` on
   Linux and Windows; restore the kept bundle on macOS) and verifies its
   digests.
3. The standby execs itself into the previous `pmuxd` with `--handoff-fd`
   and the original record. That version wrote the record, so it reads it.
   It adopts the panes from the standby's descriptors.
4. The record moves to `rolled_back` with the reason. `pmux restart` and the
   app report "Update to X was rolled back: <reason>. Your sessions kept
   running on Y."

**Scrollback.** The record carries each pane's screen snapshot and recent
output log (`PaneHandoff::snapshot` and `tail`), so everything up to the exec
comes back. During the trial the new server reads the PTYs, which consumes
that output. It writes what it reads to the pane-log checkpoint as it does
after any start, and the rolled-back server replays checkpoint frames newer
than the record's `snapshot_seq`. Output the new server read but had not
checkpointed when it died is lost from the scrollback; the program itself is
unaffected. Slice 4 measures how much can be lost, and the proof prints a
marker during the trial and reports whether it survived.

Programs whose server died are re-parented to the system. The rolled-back
server sees their output and their end through the PTY, but not their exit
status. The receipt says so for those panes. This needs a check in slice 4
that adopted panes do not depend on `waitpid` to notice an exit.

### 5. When there is no standby

If the machine stops, or the user logs out, during the trial, no pane
survives. The next start finds the record in `trial`:

- **First attempt:** start the new release as a trial again, restoring from
  the snapshot. Commit when healthy.
- **It fails again** (`attempts` ≥ 1, or the deadline passes): roll back the
  binaries and restore the snapshot on the previous version.

A start never loops on a crashing release. A record in `installed` (the
update stopped before the server was touched) is completed or discarded,
and the server is never touched by it.

### 6. Deadlines and Skip

- Every update probe gets a deadline and is killed when it passes:
  `pmux update --check` and `pmux plugin pending` (120 s), `pmux versions` and
  `pmux restart --plan` (30 s), in the app and in `pmux update`, plus the
  existing `handoff::probe` and `wait_for_new_server`. Steps that change state
  (install, restart, save, restore) are not killed halfway; the trial covers
  them.
- Skip never stops the server. "Skip and continue" runs the rest of the
  update hand-over-only: a running server is handed over, and if it refuses,
  the update defers to "Restart when idle". The exception is a user who
  already chose "Restart without saving". Later, Cancel, Close and Restart
  when idle already never stop it.
- A failed `exec` is not resumed in the old process: re-entering the
  server's one-time startup in place is risky, and the standby handles it.

### Older servers

The standby is started by the **old** server, so the full rollback protects
updates whose starting version already has it. Updating from a version
without it gets the parts the new updater owns: the pending record, deadlines,
Skip, and on failure binary rollback plus a snapshot restore on the previous
version. The receipt says which kind of protection applied.

## What the user sees

- A good update: unchanged. Sessions keep running, the receipt says
  `updated_live`.
- A failed update: same sessions, same programs, same scrollback, on the
  version they had. A one-line notice: "The update to X did not start
  (<reason>) and was rolled back. Nothing was lost." The receipt status is
  `rolled_back`. `pmux versions` shows the previous release.
- After a rollback the app shows that notice and tries the same release
  once more at the next idle restart, after the last session ends. If it is
  rolled back again, the automatic update check stops offering it; an update
  the user starts still installs it, and a newer release clears this.
- A crash of the whole machine during an update: on next login, sessions come
  back from the snapshot on a version that starts, as they do today after a
  restart, never on a release that has already failed twice.
- Skip, Later and Cancel: the server keeps running with nothing restarted.

## Failing-update test matrix

"Main today" is what current source does, read from the code. Each row is a
test that must fail on `main` before its slice lands, except the rows marked
as guards (they pass today and must keep passing) and the rows marked as new
behavior (there is nothing to fail on `main`; they are written with the
feature). Fault injection uses a
debug-only `PMUX_TEST_UPDATE_FAULT` read at `pmuxd` start, the same pattern
as `PMUX_TEST_PREVIOUS_GENERATION`. Release builds never read it.

| # | Failure | Main today | Expected | Test | Slice |
|---|---|---|---|---|---|
| 1 | New server SIGKILLed at start, before adopting (0.3.89 step 1) | Panes hang up; fallback restores fresh shells on the new release | Standby rolls back; previous version serves the same panes; a `sleep` keeps its pid; scrollback marker present; receipt `rolled_back` | `PMUX_TEST_UPDATE_FAULT=kill-at-start`, private socket, two sessions | 4 |
| 2 | New server killed mid-trial, after adopting, before commit | Same as 1 | Same as 1 | `kill-after-adopt` | 4 |
| 3 | New server hangs, never answers `ServerInfo` | `wait_for_new_server` reports `Lost` after its wait; panes lost when the server is stopped | Standby kills it at the deadline, rolls back | `hang-after-adopt`, short test deadline | 4 |
| 4 | New server rejects the record (format) after the exec | Exits; panes hang up | Rolled back as 1 | `refuse-record` | 4 |
| 5 | `exec` fails (missing or non-executable binary) | Old server exits; panes hang up | The standby sees the exit and rolls back with the panes kept | Make the live-update binary non-executable after the probe | 4 |
| 6 | Fallback restore under a 256 open-file soft limit (0.3.89 step 3) | EMFILE | Rows 1–4 never reach the restore. The restore itself is fixed separately; this row is a guard. | Run rows 1 and 2 under `ulimit -n 256` with 60 panes | 4 |
| 7 | Machine stops during the trial (no standby) | Next start runs `current` with no idea an update was in flight | Retry the trial once from the snapshot, then roll back | Write a `trial` record, start `pmuxd` with a crashing new binary twice | 2, 4 |
| 8 | The service job restarts `pmuxd` during the trial | A fresh server may race the hand-over and restore over it | The job's new `pmuxd` waits while the lock is held and the record is `trial`; the standby survives the job restart and rolls back | Under a **real launchd job** (macOS VM) and a **real systemd user unit** (Linux VM): `kill -9` the new server during `hang-after-adopt`, let the job restart it | 4 |
| 9 | Commit signal lost while the server is healthy | New behavior | No rollback: the standby rereads the record and probes the socket | `drop-commit-signal` | 4 |
| 10 | Rollback target missing or fails verification | New behavior | No live update starts; deferred with the reason. The server is never touched. | Remove the `previous` link (Linux) or `previous_app` (macOS) before `pmux restart` | 3 |
| 11 | macOS: app bundle replaced, new `pmuxd` killed | `previous_app` is kept, but panes are lost and restoring it is a manual `pmux update --rollback` plus restart | `previous_app` verified and restored by the standby; previous `pmuxd` adopts the panes | Row 1 on the macOS VM with a real release pair | 3, 4 |
| 12 | Windows: new server dies inside the holders' grace | Holders end their programs after 30 s; restore | Standby re-adopts the holders on the previous version | Row 1 on Windows | 5 |
| 13 | Hung update step (`versions`, install, launcher repair, the app's update command) | Waits forever | Killed at its deadline; the update reports which step timed out; server untouched | Fake `pmux` that sleeps, short test deadline | 1 |
| 14 | Hung `--handoff-probe` | Times out after 5 s (guard) | Same | Existing behavior, kept as a test | 1 |
| 15 | Skip, Later, Cancel in each update dialog | `SkipAndContinue` can restart a server KeepAlive brought back | Server pid and sessions unchanged | Host dialog test per choice, server pid compared | 1 |
| 16 | Install fails during download or verify | Staging discarded; server untouched (guard) | Same, plus no pending record left in `trial` | Existing install tests plus a record check | 2 |
| 17 | Update from a server without the standby | Today's fallback | Binary rollback plus snapshot restore on the previous version; receipt names the kind of protection | Previous-generation path (`PMUX_TEST_PREVIOUS_GENERATION`) with `kill-at-start` | 4 |
| 18 | `pmux restart` sees `Lost` while the record is `trial` | Stops what is left and restores over it | Waits for `committed` or `rolled_back`; never runs the fallback; `undecided` if neither comes | `kill-after-adopt` with the CLI restart; check the server pid and that no restore ran | 4 |
| 19 | The service job is stopped (not restarted) during the trial | The job's other processes stay (`AbandonProcessGroup`, `KillMode=process`), but nothing rolls back | The standby, in its own session, survives and rolls back; the next job start finds the previous version serving | `launchctl kickstart -k` / `systemctl --user restart` and `stop` during `hang-after-adopt` on the VMs | 4 |

Rows 1, 2 and 15 are the ticket's named tests ("kill the new server
mid-trial", "Skip leaves the server running", "a hung probe times out" is
row 13).

## Snappiness

Nothing here runs on the input or render path. The standby is a separate
process that sleeps on two events. The trial adds one health check and one
record write after adopt. Each trunk PR shows input latency unchanged with
the existing latency harness, before and after.

## Clean-VM proof

On a disposable macOS VM, a clean Linux VM and a Windows VM, each with a
private `PMUX_SOCKET`:

1. Install release A. Start two sessions: one runs `sleep 6000`, one prints
   a marker. Record the `sleep` pid and `pmux versions`.
2. Stage release B with a `pmuxd` that kills itself at start (a real release
   pair, fault injected only through the staged binary).
3. Run `pmux update` to B, with a loop printing a second marker every 100 ms
   during the trial. Expect the receipt `rolled_back`, `pmux versions` on A,
   the same `sleep` pid, the first marker in scrollback, and the app notice.
   Record how many trial markers survived.
4. Repeat 3 with the app's login service running (launchd on macOS, systemd
   on Linux), and let the job restart `pmuxd` during the trial (row 8).
5. Stage a good B. Update. Expect `updated_live` and the same `sleep` pid.
6. Open the update dialog and choose Skip, Later and Cancel in turn. Expect
   the server pid unchanged each time.

Record the receipts and a screenshot of the rolled-back notice.

## Slices

Each is one PR for one seat, in order, on by default.

1. **Deadlines and Skip** (trunk: update flow). Deadlines on every update
   probe, and Skip hands over only. Rows 13, 14, 15. Row 5 moves to slice 4.
2. **Pending-update record** (trunk: update state). Durable writes, phases,
   and the start-up decision as a pure function with a table test. Rows 7
   (decision only) and 16.
3. **Pin and verify the rollback target** (trunk: install). The target
   already exists (`previous` link on Linux and Windows, `previous_app` on
   macOS). Verify it before a live update, keep the next update from
   replacing a target still in `trial`, and defer with the reason when it is
   missing. Rows 10, 11 (install half).
4. **Standby, trial and commit on macOS and Linux** (trunk: server
   lifecycle). The standby, its own session, the updater's wait during
   `trial`, and tests that the service settings stay. Rows 1–9, 11, 17–19.
   Depends on 2 and 3.
5. **Windows standby** (trunk). Row 12. Depends on 4.
6. **Proof** (docs). The clean-VM proof above on all three platforms, under
   `docs/proof/`.

Slices 1, 2 and 3 can run in parallel. The open-file limit fix for the
restore path is separate work and lands independently.

## Open questions for the owner

1. **Trial deadline.** 20 s by default, then set from the proof machines'
   slowest adopt. Should it be configurable?
2. **After a rollback.** Decided: offer the same release once more, at the
   next idle restart. After a second rollback it is held until the user
   updates by hand or a newer release appears.
3. **Notice.** A one-line notice after a rollback (recommended), or also a
   system notification when no window is open?
