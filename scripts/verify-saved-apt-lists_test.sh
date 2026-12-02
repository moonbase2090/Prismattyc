#!/usr/bin/env bash
# The list check accepts signed, matching package lists and refuses anything
# else: a changed Packages file, a changed or foreign-signed InRelease, an index
# with no signed InRelease, or a compressed index. It uses real gpg signatures.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
verify="$root/scripts/verify-saved-apt-lists.py"
# A short path: gpg-agent sockets live under GNUPGHOME and have a length limit.
work="$(mktemp -d /tmp/vsl.XXXXXX)"
trap 'rm -rf "$work"' EXIT
failures=0

fail() {
  echo "FAIL: $*" >&2
  failures=$((failures + 1))
}

mkkey() {
  local home="$1"
  mkdir -m 700 "$home"
  GNUPGHOME="$home" gpg --batch --quiet --passphrase '' \
    --quick-generate-key "$2" default default never >/dev/null 2>&1
  GNUPGHOME="$home" gpg --batch --export >"$home/ring.gpg"
}

mkkey "$work/good" "archive@example.invalid"
mkkey "$work/other" "other@example.invalid"

# Build a lists directory whose InRelease (signed by $2) lists a Packages file.
mklists() {
  local dir="$1" signer="$2"
  mkdir -p "$dir"
  printf 'Package: alpha\nVersion: 1.0\n' >"$dir/mirror.example_ubuntu_dists_noble_main_binary-amd64_Packages"
  local size digest
  size=$(wc -c <"$dir/mirror.example_ubuntu_dists_noble_main_binary-amd64_Packages" | tr -d ' ')
  digest=$(shasum -a 256 "$dir/mirror.example_ubuntu_dists_noble_main_binary-amd64_Packages" | cut -d' ' -f1)
  printf 'Origin: Test\nSuite: noble\nSHA256:\n %s %s main/binary-amd64/Packages\n' \
    "$digest" "$size" >"$work/release"
  GNUPGHOME="$signer" gpg --batch --quiet --clearsign --output "$dir/mirror.example_ubuntu_dists_noble_InRelease" "$work/release"
}

expect() {
  local label="$1" want="$2" dir="$3"
  local code=0
  python3 "$verify" "$dir" --keyring "$work/good/ring.gpg" >"$work/out" 2>"$work/err" || code=$?
  if [ "$code" -ne "$want" ]; then
    fail "$label: exit $code, want $want: $(cat "$work/err")"
  fi
}

mklists "$work/ok" "$work/good"
expect "signed and matching lists are accepted" 0 "$work/ok"

mklists "$work/changed" "$work/good"
printf 'Package: alpha\nVersion: 2.0\n' >"$work/changed/mirror.example_ubuntu_dists_noble_main_binary-amd64_Packages"
expect "a changed Packages file is refused" 1 "$work/changed"

mklists "$work/resigned" "$work/good"
sed -i.bak 's/^Suite: noble/Suite: other/' "$work/resigned/mirror.example_ubuntu_dists_noble_InRelease"
expect "an edited InRelease is refused" 1 "$work/resigned"

mklists "$work/trailing" "$work/good"
printf 'SHA256:\n 00 1 main/binary-amd64/Packages\n' >>"$work/trailing/mirror.example_ubuntu_dists_noble_InRelease"
expect "text after the signature is refused" 1 "$work/trailing"

mklists "$work/leading" "$work/good"
{ printf 'SHA256:\n 00 1 main/binary-amd64/Packages\n'; cat "$work/leading/mirror.example_ubuntu_dists_noble_InRelease"; } >"$work/lead.tmp"
mv "$work/lead.tmp" "$work/leading/mirror.example_ubuntu_dists_noble_InRelease"
expect "text before the signed block is refused" 1 "$work/leading"

mklists "$work/foreign" "$work/other"
expect "an InRelease signed by an untrusted key is refused" 1 "$work/foreign"

mklists "$work/orphan" "$work/good"
cp "$work/orphan/mirror.example_ubuntu_dists_noble_main_binary-amd64_Packages" \
  "$work/orphan/elsewhere.example_dists_jammy_main_binary-amd64_Packages"
expect "a Packages file with no signed InRelease is refused" 1 "$work/orphan"

mklists "$work/compressed" "$work/good"
: >"$work/compressed/mirror.example_ubuntu_dists_noble_main_binary-amd64_Packages.xz"
expect "a compressed index is refused" 1 "$work/compressed"

mkdir "$work/bare"
printf 'x\n' >"$work/bare/mirror.example_ubuntu_dists_noble_main_binary-amd64_Packages"
expect "lists with no InRelease are refused" 1 "$work/bare"

mkdir "$work/empty"
expect "an empty lists directory is refused" 1 "$work/empty"

code=0
python3 "$verify" 2>/dev/null || code=$?
[ "$code" -eq 2 ] || fail "usage: exit $code, want 2"

if [ "$failures" -ne 0 ]; then
  echo "$failures check(s) failed" >&2
  exit 1
fi
echo "verify-saved-apt-lists: all checks passed"
