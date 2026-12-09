---
name: verify-prismattyc
description: Verify Prismattyc desktop UI, sessions and mail, saved spaces, contained plug-ins, and packaging when preparing PR proof or checking runtime behavior.
---

# Verify Prismattyc

Read [the feature map](features/README.md), then select the entries affected by the PR. Record the tested commit, OS, presenter, commands, and results. Follow [REVIEW_POLICY.md](../../../REVIEW_POLICY.md) and [testing policy](../../../docs/testing-policy.md) for required gates; this skill supplies runtime proof, not a replacement for those gates.

## Launch

Run from the repository root with Python 3.11+ and a Unix shell. Rust 1.90.0 is the CI toolchain. Prepare the reviewed official bundle first. For private development, explicitly set `PRISMATTYC_PLUGIN_BUNDLE_DIR` to a verified candidate directory before these commands. A missing official pin stops preparation. Build all seven binaries together:

```sh
verify_repo=$(pwd)
verify_target=$(mktemp -d /tmp/prismattyc-target-XXXXXX)
export CARGO_TARGET_DIR="$verify_target"
verify_bundle=$(python3 scripts/release/plugin_bundle_provenance.py prepare)
export PRISMATTYC_PLUGIN_BUNDLE_DIR="$verify_bundle"
CARGO_ENCODED_RUSTFLAGS=$(python3 scripts/release/plugin_bundle_provenance.py flags)
export CARGO_ENCODED_RUSTFLAGS
cargo +1.90.0 build --release --workspace --bins --locked
cargo +1.90.0 build --release --manifest-path tools/activity-monitor/Cargo.toml --target-dir "$verify_target" --locked
verify_bins="$verify_target/release"
verify_evidence=$(mktemp -d /tmp/prismattyc-proof-XXXXXX)
git rev-parse HEAD > "$verify_evidence/revision.txt"
git diff --stat > "$verify_evidence/worktree.txt"
uname -sm > "$verify_evidence/platform.txt"
python3 scripts/release/plugin_bundle_provenance.py verify --bins "$verify_bins" --bundle "$verify_bundle" > "$verify_evidence/plugin-bundle.json"
```

Use an installed compatible compiler and SDK on macOS. If the active linker rejects SDK `.tbd` targets, select a matching Xcode/Command Line Tools installation or an already-installed compatible `SDKROOT`; preserve that choice in the build log. Do not prescribe an SDK path that does not exist on the test machine. On Linux, install the native dependencies in `scripts/install-render-test-deps.sh` before driving X11 windows.

For the optional activity feed and contained monitor, follow
[agent activity](features/activity.md), including its
[terminal input drive](features/activity.md#verify-terminal-escape-disambiguation)
when changing the shared presenter or Lunatui input pin. The thin frontend has a separate
manifest and lockfile, covered by Launch above. The production runtime driver
installs and explicitly grants the packages inside its private daemon.

For short-lived CLI drives, the helper below starts a fresh private `pmuxd` for each feature and waits for its Unix socket. It clears inherited mux/application variables and isolates HOME, configuration, data, state, and runtime paths. A disposable shell wrapper bypasses login startup files, so they cannot reset the isolated HOME or prompt. It owns teardown. Run the drives serially:

```sh
.cursor/skills/verify-prismattyc/scripts/verify-cli.py \
  --bins "$verify_bins" --out "$verify_evidence/sessions-mail" --feature sessions-mail
.cursor/skills/verify-prismattyc/scripts/verify-cli.py \
  --bins "$verify_bins" --out "$verify_evidence/spaces" --feature spaces
.cursor/skills/verify-prismattyc/scripts/verify-cli.py \
  --bins "$verify_bins" --out "$verify_evidence/dir-list" --feature dir-list
```

Each `--out` must be new. A successful drive prints `"status": "PASS"`. For desktop UI, use the native fixture in [desktop](features/desktop.md); it owns separate host and daemon processes. For Windows use [Windows](features/windows.md), not this Unix launch recipe.

For direct local native grids, image uploads or displayed-source changes, run
the [native terminal session drive](features/native.md):

```sh
python3 .cursor/skills/verify-prismattyc/scripts/verify-native.py \
  --bins "$verify_bins" --out "$verify_evidence/native" --case all
```

It builds the pinned test producer and owns one isolated window session per
case. Its fixture crates have separate lockfiles and require their own test
and formatting commands from that feature page.

## CI and test portability

Run Unix permission-failure tests as an ordinary user. Root bypasses the file
mode restrictions those fixtures exercise. A fresh VM must also fetch enough
history for `git merge-base HEAD origin/main` before running the workspace
version check; fetching two unrelated shallow tips does not provide that base.

Full workspace tests build real version-matched component fixtures. Install the
Wasm standard library for the test toolchain first:

```sh
rustup target add wasm32-unknown-unknown --toolchain 1.90.0
```

A native-only toolchain otherwise reports missing `core` from fixture builds.
Using prebuilt production guests does not require rebuilding them for native
package runtime proof.

Host test fixtures use `CARGO_TARGET_DIR` when a build directory was created
before Cargo and has no `CACHEDIR.TAG`. Keep that variable absolute when running
tests through tools that prepare their own target directory.

The `check` job runs `scripts/check-test-rules.py` (with its
`scripts/check-test-rules_test.py`) against `.config/test-rules-baseline.toml`.
A PR that adds a fixed sleep to test code, a nextest retry, or a longer nextest
kill timeout fails there. A PR that removes sleeps runs
`python3 scripts/check-test-rules.py --write` and commits the lowered baseline.
See [fixed sleeps and retries](../../../docs/testing-policy.md#fixed-sleeps-and-retries).

The `check` job also runs `scripts/check-busy-io.py` (with its
`scripts/check-busy-io_test.py`). On the update path (including the app's
update flow) and in the CLI client, code that matches `ErrorKind::WouldBlock`
must also match `ErrorKind::TimedOut`, and the other way round, since a busy
server shows as either; such a match must also handle `ErrorKind::Interrupted`,
and raw errno numbers (`libc::EAGAIN`, `raw_os_error() == Some(35)`) are
refused. A match that is not about the server says why with a `busy-io:`
comment on the line or the line above. Run both scripts after changing those
files.

For changes to process-detection fixtures or Linux test runners, follow the
[session and mail portability checks](features/sessions-mail.md#linux-test-portability).
The Ubuntu 26.04 preview job in `.github/workflows/ci.yml` is advisory
(`continue-on-error: true`); record its actual result separately from required
CI. A green aggregate does not establish that the preview suite passed.

CI install steps run their downloads (apt index and packages, `rustup target
add`) through `scripts/fetch-with-time-limit.sh SECONDS ATTEMPTS COMMAND...`, so
a stalled mirror fails over in minutes instead of using up the job. Use it only
for fetching tools and packages, never around a test. `bash
scripts/fetch-with-time-limit_test.sh` checks it.

## Process launch changes

For changes to child launch, replacement, or native descriptor acquisition, run:

```sh
cargo fetch --locked
python3 scripts/check-process-boundary_test.py
python3 scripts/check-process-boundary.py
cargo +1.90.0 test -p prismattyc-process --locked
```

The boundary check lints all workspace targets, the patched `portable-pty`
library, and the separately locked activity monitor. The excluded library uses
`clippy-driver` through `cargo rustc` because cargo-clippy wraps workspace
members. Its check enforces the launch lint independently of upstream style
warnings. It also checks raw launch
FFI declarations and lint suppressions. The fixture script proves that direct,
aliased, and UFCS process launches fail while thread launches pass.

The host's normal dependency closure is recorded for Darwin and Linux in
`.config/process-runtime-audit.json`, with resolved features conservatively
including workspace feature unification. A changed source, version, feature,
or local package requires review of its launch paths before regenerating
`python3 scripts/check-process-boundary.py --write-audit`. The check requires
exactly one local `prismattyc-process` package in that closure. This records
dependency changes; it does not prove arbitrary third-party or framework code
uses the boundary.

Run the process tests on native macOS for descriptor creation and reception
races, close-on-exec, cleanup, and lock release during child wait. Linux proves
the atomic descriptor path; it does not exercise the Darwin mutex. Capture
stream and replacement tests run on all native platforms. Show each new test
failing against an intentional break before accepting the restored pass.

Use the session/mail and space drives after launch migrations. Exercise a real
PTY with inherited descriptors and a native restart for desktop replacement
changes. Record clean-VM results and platform gaps separately.

## Doctor

The CLI helper performs a read-only doctor before the drive, after success, and after a failed drive when the daemon is still alive: check its owned process, check the private socket, run that build's `pmux --version` and `pmux ls`. Inspect `doctor.jsonl` and compare the version with `revision.txt`; a response from an unrelated installed binary is not proof.

For a desktop fixture, inspect its process records/logs and query `pmux render-status --json` under **that fixture's environment**. Require the returned `host_pid` to equal the owned host PID, the intended space, and a recent successful frame. Use `kill -0` on the recorded PID on Unix. The CLI helper's temporary daemon no longer exists after it returns; do not query its deleted socket.

After surprising output, stop driving until doctor passes. A healthy process with a stuck overlay needs a reset or fresh isolated launch. Preserve failure artifacts and clean the failed run before retrying. Report a missing OS, display, Accessibility permission, SDK, or package as an unmet prerequisite with the attempted command.

## Drive

Use the exact recipes in the feature files. The CLI helper invokes production `pmux` commands and uses a read-only protocol snapshot to check session identity. Native keyboard/mouse events prove desktop actions; a CLI mutation alone does not prove that a UI menu or shortcut works. If several mapped entry points changed, cover each affected entry point.

## Release text

Run `bash scripts/check-release-text_test.sh` and the release text checker before
a release. The regressions must accept ordinary `desktop-compositor` prose and
reject uppercase Windows machine identifiers. On macOS also run
`CHECK_RELEASE_TEXT_BASH=/bin/bash bash scripts/check-release-text_test.sh`
to exercise the actual system Bash scanner rather than its shebang choice.
The publication workflow also
scans generated notes, tag text, and packaged assets with its configured private
denylist; a local generic-pattern test alone does not establish that final gate.
Run the checker on the repository root with your private denylist loaded too
(`scripts/check-release-text.sh --root .`); it must exit 0. A denylist term can
also be ordinary product text, such as a documented command. When such a line is
flagged, read it, then add the hash that `--review-hashes` prints for it to
`.config/release-text-reviewed.txt`. A reviewed line passes the denylist only;
generic patterns and packaged assets are always checked, and an edited line is
checked again. Remove anything else the checker flags instead.

## Evidence

Keep artifacts under `$verify_evidence`, outside disposable runtime state. The CLI helper writes `commands.jsonl` with arguments, stdout, stderr, and exit codes; `doctor.jsonl`; `pane.txt`; `daemon.log`; and `result.json`. The space drive also copies saved definitions before deletion.

UI proof includes the action or open overlay and the resulting screen, plus a read-only check of the changed state. `PRISMATTYC_DUMP_PRESENT` captures the frame passed to presentation, not desktop composition; label it accordingly. Capture OS screenshots when proving titlebar, taskbar, installer, or compositor behavior. Inspect images before publishing and use neutral session names and shell prompts.

Put artifact links and actual assertions/results in the PR Proof section. Preserve failures and distinguish retries from a clean first pass. A test selector that runs zero tests is not proof. Do not equate mocks, internal state setters, Linux rendering, or macOS captures with Windows runtime coverage. For a dry-run, inspect resulting files/processes/network or refs to establish what it actually skipped.

For release checksum changes, run `python3 scripts/release/write_checksums_test.py`.
Require only real asset names and literal expected digests in the output, no
temporary files left in the asset directory, and the same result on repetition.

## Cleanup

The CLI helper terminates and waits for only its own daemon, removes its scratch tree, and retains its evidence directory on success or failure. Confirm `daemon_reaped` and `scratch_removed` in `result.json`, then confirm `commands.jsonl` and `pane.txt` still exist after a successful run. Native fixtures own their teardown too; check their final status and inspect residual recorded PIDs if interrupted. Never use process-name kills or stop the user's mux.

After all drives and any re-proofs, remove only the build directory created in Launch if it is no longer needed. Keep `$verify_evidence` until the reviewer can access the proof. Evidence can contain shell output or paths; inspect it before uploading.

## Helpers

`scripts/verify-cli.py` is executable; its two invocations appear in Launch. It requires no third-party Python packages and performs no installer or updater actions. Existing native and packaging scripts are linked in the map instead of duplicated here.

Use `/maintain-verification-skill` when a PR changes how the application builds, runs, or is tested. Its maintenance pass must exercise every mapped feature, or report the concrete platform/prerequisite that blocked coverage.
