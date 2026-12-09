# Sessions and mail

A session keeps a shell alive while clients come and go. Its agent mailbox retains letters until they are claimed and committed.

## Sub-features

- `session-output`: sending text reaches a real shell and its output is readable.
- `mail-lifecycle`: send, claim, and commit preserve the literal message until acknowledgement.
- `session-identity`: mailbox activity preserves the session and shell process.

## How to get to it (user POV)

Use `pmux ls`, `pmux send PANE TEXT --enter`, and `pmux save-buffer SESSION -`. Use `pmux mail --as AGENT send`, `claim`, and `commit` for mail. Interactive attachment is a separate path through `pmux attach SESSION` and needs a real PTY when changed.

## Driving it with verify-cli.py

Preconditions: build and set the variables in the skill's Launch section; use a new output directory.

- Run `.cursor/skills/verify-prismattyc/scripts/verify-cli.py --bins "$verify_bins" --out "$verify_evidence/sessions-mail" --feature sessions-mail`.
- The helper creates `verify` with session `verifier`, sends `printf 'VERIFY_%s_OK\n' LIVE` to the discovered pane, and requires `VERIFY_LIVE_OK` in `save-buffer` output. The full marker is not present in the typed command.
- It sends body `literal-mail-proof`, claims exactly that letter, commits its returned ID, and requires the next claim to contain no letters.
- Inspect `commands.jsonl`, `pane.txt`, and `result.json`. The final snapshot must preserve the session ID and child PID. Cleanup must preserve those evidence files.

## OSC output and reattach

Use the OSC terminal and attach checks in [testing policy](../../../../docs/testing-policy.md#verify-osc-handling).
The attach test sends a child notification with an 8-bit ST terminator. It
checks the daemon snapshot, the live client notification, and a second client's
restored screen and notification. For a live capture, run `scripts/osc-demo.sh 99`
in a private pane while a second client is attached.

## Directory listings (`pmux dir list`)

The go-to-directory picker lists folders through `pmux dir list`, locally and over SSH. Run the helper with `--feature dir-list`:

- It sends `cd PROJECT` to the verifier pane, then requires `pmux dir list --pane ID` to list exactly `docs` and `src` there: the shell's own directory, before it reports one.
- It makes the shell report `file://elsewhere.example/srv` (OSC 7) and requires the `foreign_host` error, not a listing.
- It makes the shell report its local directory as `.../src/..` and requires the stdin request `{"version":1,"pane":ID,"hidden":true}` to list `.git`, `docs` and `src`.
- An unknown pane must reply `not_found`. Inspect `dir-list.json` and `commands.jsonl`.

On Windows there is no helper: build, then run `pmux dir list --path` and `--pane` against a private `pmuxd`, as in [Windows](windows.md).

## Gotchas

Pane IDs differ from session IDs. Never send to a guessed ID or use `--force` against another client. The helper is noninteractive and does not prove attach keyboard routing; use the existing PTY integration tests in `crates/prismattyc-mux/tests/interactive_attach.rs` when that path changes. Mail in this fixture stays inside its private daemon.

For mail-watch lifecycle changes, run `cargo +1.90.0 test -p prismattyc-mux
--test mail_cli --locked -- --test-threads=1` on native Linux and macOS.
The daemon-exit case observes the real watcher's socket before stopping its
owned daemon. Linux reads `/proc`; macOS reads the process FD list with
`proc_pidinfo` and does not require a `/proc` mount.

For interactive attach across a live server update on macOS or Linux, run
`python3 tests/native/login-restore-e2e.py --bins "$verify_bins" --case live-update-attach`.
It drives a real terminal, updates the private daemon, observes a fresh paint,
and sends input through the original attach process to the surviving shell.
The replacement case is `cargo test -p prismattyc-mux --test interactive_attach
attach_stops_instead_of_driving_a_replacement_daemon`: a different daemon at the
same socket must end the attach with `attach server was replaced`, and the keys
typed into that attach must not reach it.

The app's panes are different: after the server restarts (Save and stop then
Start, or a crash its supervisor recovers from), each pane's reader and writer
both reconnect to the server at the same socket, and a Space pane's writer is
scoped to its Space again before it sends a key. To prove typing still reaches
a restored session, run under Xvfb on Linux
`python3 tests/native/server-restart-keys-e2e.py --bins "$verify_bins" --out DIR`
and again with `--crash`. Both require PASS for "typing reaches the restored
session after the restart" and for the new-tab key acting after the restart.

## Linux test portability

When changing fake foreground-process metadata or the Linux CI runner, run:

```sh
cargo +1.90.0 test -p prismattyc-mux --lib --locked doorbell_ -- --test-threads=1
```

Require nonzero executed tests and inspect the foreground, background-only, and
foreground-versus-background submit-chord cases. These use real processes; a
mailbox-only drive does not exercise foreground process detection.

In `crates/prismattyc-mux/src/control.rs`, `fake_agent_sleep()` selects
`/usr/bin/gnusleep` when present, otherwise `/bin/sleep`. The fixture launches
that executable through a renamed symlink. Ubuntu 26.04's multicall sleep
rejects an unfamiliar executable name, so testing ordinary `sleep` alone does
not verify the fixture. Record which executable exists on the tested OS.

For the Ubuntu 26.04 preview, use that runner's workflow dependency setup
(tmux, real-window display dependencies, and CJK fonts), then run its workspace
test and GPU adapter enumeration commands from `.github/workflows/ci.yml`.
Record the runner OS and each job result. A macOS fallback pass does not prove
the GNU executable path or Ubuntu preview. If that runner is unavailable,
report Ubuntu coverage pending and retain the local targeted result.

## Pane inspection and lifecycle events

Run `cargo test -p prismattyc-mux --test umbrella_cli pane_queries_report_child_exit`
and `cargo test -p prismattyc-mux --test umbrella_cli pane_events_report` on
macOS or Linux. Each test starts a private daemon and stops it on exit.

- List the shell with `pmux pane list --json --session NAME`. Its row includes the live PID, executable basename and working directory.
- After the shell exits with status 7, `pmux pane inspect ID --json` retains the PID and status. Replaying `pmux events --json --after 0 --kind child_exited --pane ID --timeout 100` returns one matching event. The timeout is measured in idle milliseconds.
- Register two clients, disconnect one explicitly and close the other's socket. The stream distinguishes both reasons. A legacy event poll can advance beyond both disconnects.

## Waiting for pane programs

Run `cargo test -p prismattyc-mux --test wait_cli` on macOS or Linux. Each test
starts a private daemon, waits until `pmux wait` follows the event stream (a
debug-build line on stderr), then acts. Every test stops its daemon on exit.

- A program that exits 0 or 7 gives that status. One killed by SIGTERM gives 143. A later wait on the same pane answers at once from its retained exit.
- `--timeout 300ms` on a running program gives 124 and leaves the program running.
- A pane closed before its program exits gives 1 with reason `closed`. A server stopped mid-wait gives 1 with reason `server_stopped` within seconds.
- `--any` returns the first pane to exit and prints its ID. `--all` returns the first failing status in argument order.
- A live update (`pmux restart --daemon`) in the middle of a wait: the wait finds the new server, follows the stream again and returns the program's later exit code.
- A pane named by `SESSION:LABEL` or by a label held in one session is waited on like its ID, and the JSON report carries the address as `target`. A label held in two sessions gives 2 and lists both qualified names; an unknown label gives 2.
- A missing pane, an unknown name, two panes without a mode, or a bad duration gives 2.
