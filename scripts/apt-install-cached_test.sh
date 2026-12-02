#!/usr/bin/env bash
# The cached install uses saved .deb files when they cover the install, falls
# back to a bounded download when they do not, and leaves the directory fit for
# actions/cache. Fake sudo and apt-get stand in for the real ones.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
helper="$root/scripts/apt-install-cached.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failures=0
mkdir -p "$work/bin"

fail() {
  echo "FAIL: $*" >&2
  failures=$((failures + 1))
}

cat >"$work/bin/sudo" <<'S'
#!/usr/bin/env bash
exec "$@"
S
# Logs each call. FAKE_OFFLINE=fail makes --no-download installs fail until a
# .deb is saved in the directory, and
# FAKE_UPDATE=fail makes every update fail. A download-only call saves a .deb
# in the directory named by -o Dir::Cache::archives=.
cat >"$work/bin/apt-get" <<'S'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_LOG"
dir=""
for arg in "$@"; do
  case "$arg" in Dir::Cache::archives=*) dir="${arg#Dir::Cache::archives=}" ;; esac
done
case " $* " in
  *" update "*) [ "${FAKE_UPDATE:-ok}" = fail ] && exit 100; exit 0 ;;
  *" --no-download "*)
    # Like apt: an offline install fails while the directory holds no package.
    if [ "${FAKE_OFFLINE:-ok}" = fail ] && ! compgen -G "$dir/*.deb" >/dev/null; then exit 100; fi
    exit 0 ;;
  *" --download-only "*) : >"$dir/pkg_1.0_amd64.deb"; exit 0 ;;
  *) exit 0 ;;
esac
S
chmod +x "$work/bin/sudo" "$work/bin/apt-get"

# Logs its call; FAKE_VERIFY=fail makes it refuse the saved lists and
# FAKE_VERIFY=crash makes it fail the way a broken verifier would.
cat >"$work/bin/verifier" <<'S'
#!/usr/bin/env bash
echo "verify $1" >>"$FAKE_LOG"
[ "${FAKE_VERIFY:-ok}" = fail ] && { echo "lists not verified" >&2; exit 1; }
[ "${FAKE_VERIFY:-ok}" = crash ] && { echo "Traceback: verifier crashed" >&2; exit 2; }
exit 0
S
chmod +x "$work/bin/verifier"

run() {
  local name="$1" code=0
  shift
  : >"$work/$name.log"
  FAKE_LOG="$work/$name.log" APT_LISTS_VERIFIER="$work/bin/verifier" PATH="$work/bin:$PATH" "$helper" "$@" >"$work/$name.out" 2>"$work/$name.err" || code=$?
  # The empty dpkg status file has a temporary name.
  sed -i.bak 's|Dir::State::status=[^ ]*|Dir::State::status=EMPTY|' "$work/$name.log"
  return "$code"
}

opts() { printf -- '-y -qq --no-install-recommends -o Dir::Cache::archives=%s -o Dir::State::lists=%s/lists' "$1" "$1"; }

# Warm: the saved lists verify and cover the install, so nothing is downloaded.
mkdir -p "$work/warm/partial" "$work/warm/lists/partial"
: >"$work/warm/lock"
: >"$work/warm/lists/lock"
: >"$work/warm/pkg_1.0_amd64.deb"
FAKE_OFFLINE=ok run warm "$work/warm" alpha beta || fail "warm: exit $?"
want="verify $work/warm"$'\n'"install $(opts "$work/warm") --no-download alpha beta"
[ "$(cat "$work/warm.log")" = "$want" ] || fail "warm: calls differ: $(cat "$work/warm.log")"
[ -f "$work/warm/pkg_1.0_amd64.deb" ] || fail "warm: saved package removed"
[ ! -e "$work/warm/lock" ] && [ ! -e "$work/warm/partial" ] || fail "warm: lock or partial left behind"
[ ! -e "$work/warm/lists/lock" ] && [ ! -e "$work/warm/lists/partial" ] || fail "warm: lists lock or partial left behind"

# Files that do not verify are never used: no offline install is tried, the
# saved packages are deleted, and fresh lists and packages are fetched before
# the final offline install.
mkdir -p "$work/unverified/lists"
: >"$work/unverified/poisoned_1.0_amd64.deb"
: >"$work/unverified/lists/stale_Packages"
FAKE_VERIFY=fail FAKE_OFFLINE=ok run unverified "$work/unverified" alpha beta || fail "unverified: exit $?"
[ ! -e "$work/unverified/poisoned_1.0_amd64.deb" ] || fail "unverified: a package that failed verification was kept for apt to reuse"
[ ! -e "$work/unverified/lists/stale_Packages" ] || fail "unverified: a saved index that failed verification was kept for apt to reuse"
o="$(opts "$work/unverified")"
want="verify $work/unverified"$'\n'"update -qq -o APT::Update::Error-Mode=any -o Dir::State::lists=$work/unverified/lists"$'\n'"install $o --download-only -o Dir::State::status=EMPTY alpha beta"$'\n'"install $o --no-download alpha beta"
[ "$(cat "$work/unverified.log")" = "$want" ] || fail "unverified: calls differ: $(cat "$work/unverified.log")"
grep -q "lists not verified" "$work/unverified.out" || fail "unverified: reason not shown: $(cat "$work/unverified.out")"

# A verifier that errors is treated the same way: nothing restored is reused.
mkdir -p "$work/crashed/lists"
: >"$work/crashed/poisoned_1.0_amd64.deb"
: >"$work/crashed/lists/stale_Packages"
FAKE_VERIFY=crash FAKE_OFFLINE=ok run crashed "$work/crashed" alpha beta || fail "crashed: exit $?"
[ ! -e "$work/crashed/poisoned_1.0_amd64.deb" ] && [ ! -e "$work/crashed/lists/stale_Packages" ] \
  || fail "crashed: restored files were kept after the verifier failed"
if grep -q -e 'no-download' "$work/crashed.log" && [ "$(grep -c -e 'no-download' "$work/crashed.log")" -ne 1 ]; then
  fail "crashed: an offline install was tried before fresh packages: $(cat "$work/crashed.log")"
fi

# Cold: verified lists that do not cover it, so update, download, then install
# offline. The index update is strict and the final install does not download.
FAKE_OFFLINE=fail run cold "$work/cold" alpha beta || fail "cold: exit $?"
o="$(opts "$work/cold")"
want="verify $work/cold"$'\n'"install $o --no-download alpha beta"$'\n'"update -qq -o APT::Update::Error-Mode=any -o Dir::State::lists=$work/cold/lists"$'\n'"install $o --download-only -o Dir::State::status=EMPTY alpha beta"$'\n'"install $o --no-download alpha beta"
[ "$(cat "$work/cold.log")" = "$want" ] || fail "cold: calls differ: $(cat "$work/cold.log")"
[ -f "$work/cold/pkg_1.0_amd64.deb" ] || fail "cold: downloaded package not kept for the cache"

# An index that never updates stops the install before any package is fetched.
code=0
FAKE_OFFLINE=fail FAKE_UPDATE=fail run broken "$work/broken" alpha || code=$?
[ "$code" -eq 100 ] || fail "broken: exit $code, want 100"
[ "$(grep -c '^update' "$work/broken.log")" -eq 3 ] || fail "broken: want 3 update attempts: $(cat "$work/broken.log")"
if grep -q -e '--download-only' "$work/broken.log"; then
  fail "broken: downloaded after the index failed"
fi

for args in "" "$work/x"; do
  code=0
  # shellcheck disable=SC2086
  "$helper" $args 2>/dev/null || code=$?
  [ "$code" -eq 2 ] || fail "usage '$args': exit $code, want 2"
done

if [ "$failures" -ne 0 ]; then
  echo "$failures check(s) failed" >&2
  exit 1
fi
echo "apt-install-cached: all checks passed"
