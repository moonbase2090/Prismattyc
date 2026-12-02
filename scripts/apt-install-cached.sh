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
# versions. Restored files are not trusted as they stand: before the privileged
# install, verify-saved-apt-lists.py checks the lists' signatures and digests and
# every saved .deb's digest offline (apt does not check packages already in its
# archive directory). When that fails or cannot run, the whole restored
# directory is emptied and fresh lists and packages are downloaded and
# authenticated by apt as usual. DEB_DIR is left owned by the calling user, with no lock or partial
# files, so actions/cache can save it.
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
here="$(dirname "$0")"
fetch="$here/fetch-with-time-limit.sh"
# The tests replace the verifier with a stub.
verify="${APT_LISTS_VERIFIER:-$here/verify-saved-apt-lists.py}"
opts=(-y -qq --no-install-recommends -o "Dir::Cache::archives=$dir" -o "Dir::State::lists=$dir/lists")

mkdir -p "$dir/lists/partial"

tidy() {
  "${privilege[@]+"${privilege[@]}"}" chown -R "$(id -u):$(id -g)" "$dir"
  find "$dir" "$dir/lists" -mindepth 1 -maxdepth 1 \( -name lock -o -name partial \) -exec rm -rf {} +
}

# Offline first: check the saved lists against their signed metadata, then let
# apt resolve against them. apt fails at once, without a download, when a needed
# .deb is missing or does not match the hash in those lists.
log="$(mktemp)"
trap 'rm -f "$log"' EXIT
if "$verify" "$dir" >"$log" 2>&1; then
  if "${privilege[@]+"${privilege[@]}"}" apt-get install "${opts[@]}" --no-download "$@" >>"$log" 2>&1; then
    echo "apt-install-cached: installed from the saved packages"
    tidy
    exit 0
  fi
else
  # The check failed or could not run. Nothing restored is trusted, so start
  # from an empty directory: apt must not reuse a saved index or package.
  find "$dir" -mindepth 1 -delete
  mkdir -p "$dir/lists/partial"
fi

echo "apt-install-cached: saved packages are missing, unverified or do not cover this install; downloading. The offline attempt said:"
tail -n 5 "$log" | sed 's/^/  /'
rm -f "$log"
# A failed index fetch is an error here, so the time limit and retries apply.
"$fetch" 60 3 "${privilege[@]+"${privilege[@]}"}" apt-get update -qq -o APT::Update::Error-Mode=any -o "Dir::State::lists=$dir/lists"
# Download with an empty dpkg status, so the saved files are everything these
# packages need, not just what this runner image happened to lack; another
# image, with other packages installed, can then install from them offline.
status="$(mktemp)"
trap 'rm -f "$log" "$status"' EXIT
"$fetch" 240 3 "${privilege[@]+"${privilege[@]}"}" apt-get install "${opts[@]}" --download-only -o "Dir::State::status=$status" "$@"
# Everything is on disk now; no further network work happens outside the limits.
"${privilege[@]+"${privilege[@]}"}" apt-get install "${opts[@]}" --no-download "$@"
tidy
