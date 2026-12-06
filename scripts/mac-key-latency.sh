#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Keystroke-to-paint latency of the windowed host on a real Mac display.
#
#   scripts/mac-key-latency.sh [SAMPLES] [PROGRAM...]
#
# Builds the host in release mode, opens a real window with a private HOME,
# posts real key events to it, and prints p50/p95 per stage from the host's
# `PRISMATTYC_KEY_TRACE` lines. The display's refresh rate is measured first
# and printed: a 120 Hz claim needs a panel that actually ticks at 120 Hz.
# Needs Accessibility permission for the terminal that runs this script.
set -euo pipefail

samples="${1:-200}"
shift || true
program=("${@:-/bin/cat}")
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/.." && pwd)"
work="$(mktemp -d)"
host_pid=""
cleanup() {
  [ -z "$host_pid" ] || kill "$host_pid" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

swiftc -O "$here/mac-key-latency/typer.swift" -o "$work/typer"
swiftc -O "$here/mac-key-latency/display-hz.swift" -o "$work/display-hz" 2>/dev/null
echo "display: $("$work/display-hz")"

(cd "$root" && cargo build --release -p prismattyc-host)
mkdir -p "$work/home"
HOME="$work/home" PRISMATTYC_KEY_TRACE=1 PRISMATTYC_E2E_DISMISS_SPLASH_MS=500 \
  "$root/target/release/prismattyc-host" -- "${program[@]}" 2>"$work/trace.log" &
host_pid=$!
sleep 5
osascript -e "tell application \"System Events\" to set frontmost of (first process whose unix id is $host_pid) to true"
sleep 1
"$work/typer" "$host_pid" 10 # warm up the first frames
: >"$work/trace.log"
"$work/typer" "$host_pid" "$samples"
python3 "$here/mac-key-latency/summarize.py" "$work/trace.log"
