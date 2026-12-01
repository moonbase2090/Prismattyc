#!/usr/bin/env bash
# Install apt packages from a directory of saved .deb files when it holds the
# versions apt wants, and download only when it does not. CI keeps that
# directory in actions/cache, so a warm run never touches the package mirror,
# and a cold run bounds each network step and retries it.
#
# Usage: apt-install-cached.sh DEB_DIR PACKAGE...
#
# DEB_DIR holds the .deb files and the package lists they were resolved from
# (DEB_DIR/lists), so a runner image with older lists still resolves to the saved
# versions. It is left owned by the calling user, with no lock or partial files,
# so actions/cache can save it.
set -euo pipefail

if [ "$#" -lt 2 ]; then
  echo "usage: $0 DEB_DIR PACKAGE..." >&2
  exit 2
fi
dir=$1
shift

privilege=()
if [ "$(id -u)" -ne 0 ]; then
  privilege=(sudo)
fi
fetch="$(dirname "$0")/fetch-with-time-limit.sh"
opts=(-y -qq --no-install-recommends -o "Dir::Cache::archives=$dir" -o "Dir::State::lists=$dir/lists")

mkdir -p "$dir/lists/partial"

tidy() {
  "${privilege[@]+"${privilege[@]}"}" chown -R "$(id -u):$(id -g)" "$dir"
  find "$dir" "$dir/lists" -mindepth 1 -maxdepth 1 \( -name lock -o -name partial \) -exec rm -rf {} +
}

# Offline first: apt resolves against the saved package lists and fails at once,
# without a download, when a needed .deb is not in the directory.
log="$(mktemp)"
trap 'rm -f "$log"' EXIT
if "${privilege[@]+"${privilege[@]}"}" apt-get install "${opts[@]}" --no-download "$@" >"$log" 2>&1; then
  echo "apt-install-cached: installed from the saved packages"
  tidy
  exit 0
fi

echo "apt-install-cached: saved packages do not cover this install; downloading. Offline attempt said:"
tail -n 5 "$log" | sed 's/^/  /'
rm -f "$log"
"$fetch" 60 3 "${privilege[@]+"${privilege[@]}"}" apt-get update -qq -o "Dir::State::lists=$dir/lists"
"$fetch" 240 3 "${privilege[@]+"${privilege[@]}"}" apt-get install "${opts[@]}" --download-only "$@"
"${privilege[@]+"${privilege[@]}"}" apt-get install "${opts[@]}" "$@"
tidy
