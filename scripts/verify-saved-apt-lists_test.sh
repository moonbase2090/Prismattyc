#!/usr/bin/env bash
# The check accepts signed, matching package lists and saved packages, and
# refuses anything else: a changed Packages file or package, a changed or
# foreign-signed InRelease, an index with no signed InRelease, or a compressed
# index. It uses real gpg signatures.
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

# Build a cache directory: a signed InRelease ($2 signs it) listing a Packages
# file, which lists one package whose .deb is saved next to the lists.
mklists() {
  local dir="$1" signer="$2" l="$1/lists"
  mkdir -p "$l"
  printf 'deb bytes\n' >"$dir/alpha_1%3a1.0_amd64.deb"
  local dsize ddigest
  dsize=$(wc -c <"$dir/alpha_1%3a1.0_amd64.deb" | tr -d ' ')
  ddigest=$(shasum -a 256 "$dir/alpha_1%3a1.0_amd64.deb" | cut -d' ' -f1)
  printf 'Package: alpha\nVersion: 1:1.0\nArchitecture: amd64\nSize: %s\nSHA256: %s\nFilename: pool/main/a/alpha/alpha_1.0_amd64.deb\n' \
    "$dsize" "$ddigest" >"$l/mirror.example_ubuntu_dists_noble_main_binary-amd64_Packages"
  local size digest
  size=$(wc -c <"$l/mirror.example_ubuntu_dists_noble_main_binary-amd64_Packages" | tr -d ' ')
  digest=$(shasum -a 256 "$l/mirror.example_ubuntu_dists_noble_main_binary-amd64_Packages" | cut -d' ' -f1)
  printf 'Origin: Test\nSuite: noble\nSHA256:\n %s %s main/binary-amd64/Packages\n' \
    "$digest" "$size" >"$work/release"
  GNUPGHOME="$signer" gpg --batch --quiet --clearsign --output "$l/mirror.example_ubuntu_dists_noble_InRelease" "$work/release"
}

PK=mirror.example_ubuntu_dists_noble_main_binary-amd64_Packages
IR=mirror.example_ubuntu_dists_noble_InRelease

expect() {
  local label="$1" want="$2" dir="$3"
  local code=0
  python3 "$verify" "$dir" --keyring "$work/good/ring.gpg" >"$work/out" 2>"$work/err" || code=$?
  if [ "$code" -ne "$want" ]; then
    fail "$label: exit $code, want $want: $(cat "$work/err")"
  fi
}

mklists "$work/ok" "$work/good"
expect "signed and matching lists and packages are accepted" 0 "$work/ok"

mklists "$work/changed" "$work/good"
printf 'Package: alpha\nVersion: 1:2.0\nArchitecture: amd64\nSize: 10\nSHA256: 00\nFilename: x\n' >"$work/changed/lists/$PK"
expect "a changed Packages file is refused" 1 "$work/changed"

mklists "$work/samelen" "$work/good"
python3 - "$work/samelen/lists/$PK" <<'PY'
import sys
p = sys.argv[1]
data = bytearray(open(p, "rb").read())
data[data.index(b"1.0")] = ord("2")
open(p, "wb").write(data)
PY
expect "a Packages file changed to the same length is refused" 1 "$work/samelen"

# A file name may carry a variant label (amd64v3) that only Filename names.
mklists "$work/variant" "$work/good"
mv "$work/variant/alpha_1%3a1.0_amd64.deb" "$work/variant/alpha_1%3a1.0_amd64v3.deb"
python3 - "$work/variant/lists/$PK" "$work/good" "$work/variant/lists/$IR" "$work" <<'PY'
import hashlib, subprocess, sys
pk, home, ir, work = sys.argv[1:5]
text = open(pk).read().replace("alpha_1.0_amd64.deb", "alpha_1.0_amd64v3.deb")
open(pk, "w").write(text)
data = text.encode()
release = f"Origin: Test\nSuite: noble\nSHA256:\n {hashlib.sha256(data).hexdigest()} {len(data)} main/binary-amd64/Packages\n"
open(work + "/release3", "w").write(release)
subprocess.run(["gpg", "--batch", "--quiet", "--yes", "--clearsign", "--output", ir, work + "/release3"],
               env={"GNUPGHOME": home, "PATH": "/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin"}, check=True)
PY
expect "a package file named with a variant label from Filename is accepted" 0 "$work/variant"
mv "$work/variant/alpha_1%3a1.0_amd64v3.deb" "$work/variant/alpha_1%3a1.0_amd64v9.deb"
expect "a package file with a label no entry names is refused" 1 "$work/variant"

mklists "$work/badpkg" "$work/good"
printf 'tampered\n' >"$work/badpkg/alpha_1%3a1.0_amd64.deb"
expect "a saved package that differs from its Packages entry is refused" 1 "$work/badpkg"

mklists "$work/samepkg" "$work/good"
printf 'DEB BYTES\n' >"$work/samepkg/alpha_1%3a1.0_amd64.deb"
expect "a saved package changed to the same length is refused" 1 "$work/samepkg"

mklists "$work/unlisted" "$work/good"
printf 'deb bytes\n' >"$work/unlisted/beta_1.0_amd64.deb"
expect "a saved package no Packages entry lists is refused" 1 "$work/unlisted"

mklists "$work/resigned" "$work/good"
sed -i.bak 's/^Suite: noble/Suite: other/' "$work/resigned/lists/$IR"
expect "an edited InRelease is refused" 1 "$work/resigned"

mklists "$work/trailing" "$work/good"
printf 'SHA256:\n 00 1 main/binary-amd64/Packages\n' >>"$work/trailing/lists/$IR"
expect "text after the signature is refused" 1 "$work/trailing"

mklists "$work/leading" "$work/good"
{ printf 'SHA256:\n 00 1 main/binary-amd64/Packages\n'; cat "$work/leading/lists/$IR"; } >"$work/lead.tmp"
mv "$work/lead.tmp" "$work/leading/lists/$IR"
expect "text before the signed block is refused" 1 "$work/leading"

mklists "$work/foreign" "$work/other"
expect "an InRelease signed by an untrusted key is refused" 1 "$work/foreign"

mklists "$work/orphan" "$work/good"
cp "$work/orphan/lists/$PK" "$work/orphan/lists/elsewhere.example_dists_jammy_main_binary-amd64_Packages"
expect "a Packages file with no InRelease is dropped, the verified repository kept" 0 "$work/orphan"
[ ! -e "$work/orphan/lists/elsewhere.example_dists_jammy_main_binary-amd64_Packages" ] || fail "orphan Packages file was kept"
[ -e "$work/orphan/lists/$PK" ] || fail "the verified Packages file was removed"

# Two repositories: one signed by an untrusted key is dropped, the other kept,
# and a package only the dropped one lists is still refused.
mklists "$work/two" "$work/good"
cp "$work/two/lists/$PK" "$work/two/lists/second.example_dists_noble_main_binary-amd64_Packages"
GNUPGHOME="$work/other" gpg --batch --quiet --clearsign --output "$work/two/lists/second.example_dists_noble_InRelease" "$work/release"
expect "a repository signed by an untrusted key is dropped and the rest kept" 0 "$work/two"
[ ! -e "$work/two/lists/second.example_dists_noble_InRelease" ] && [ ! -e "$work/two/lists/second.example_dists_noble_main_binary-amd64_Packages" ] \
  || fail "the unverified repository's lists were kept"
[ -e "$work/two/lists/$IR" ] || fail "the verified repository's InRelease was removed"

mklists "$work/onlybad" "$work/good"
printf 'beta bytes\n' >"$work/onlybad/beta_1.0_amd64.deb"
bsize=$(wc -c <"$work/onlybad/beta_1.0_amd64.deb" | tr -d ' ')
bdigest=$(shasum -a 256 "$work/onlybad/beta_1.0_amd64.deb" | cut -d' ' -f1)
printf 'Package: beta\nVersion: 1.0\nArchitecture: amd64\nSize: %s\nSHA256: %s\nFilename: x\n' "$bsize" "$bdigest" \
  >"$work/onlybad/lists/second.example_dists_noble_main_binary-amd64_Packages"
psize=$(wc -c <"$work/onlybad/lists/second.example_dists_noble_main_binary-amd64_Packages" | tr -d ' ')
pdigest=$(shasum -a 256 "$work/onlybad/lists/second.example_dists_noble_main_binary-amd64_Packages" | cut -d' ' -f1)
printf 'Suite: noble\nSHA256:\n %s %s main/binary-amd64/Packages\n' "$pdigest" "$psize" >"$work/release2"
GNUPGHOME="$work/other" gpg --batch --quiet --clearsign --output "$work/onlybad/lists/second.example_dists_noble_InRelease" "$work/release2"
expect "a package only a dropped repository lists is refused" 1 "$work/onlybad"

mklists "$work/compressed" "$work/good"
: >"$work/compressed/lists/$PK.xz"
expect "a compressed index is refused" 1 "$work/compressed"

mkdir -p "$work/bare/lists"
printf 'x\n' >"$work/bare/lists/$PK"
expect "lists with no InRelease are refused" 1 "$work/bare"

mkdir -p "$work/empty/lists"
expect "an empty lists directory is refused" 1 "$work/empty"

# Without --keyring the trusted keys come from apt's own configuration.
mklists "$work/viasource" "$work/good"
mkdir -p "$work/apt/sources.list.d" "$work/apt/trusted.gpg.d"
printf 'Types: deb\nURIs: http://mirror.example/ubuntu\nSuites: noble\nSigned-By: %s\n' "$work/good/ring.gpg" >"$work/apt/sources.list.d/one.sources"
code=0
python3 "$verify" "$work/viasource" --apt-dir "$work/apt" >"$work/out" 2>"$work/err" || code=$?
[ "$code" -eq 0 ] || fail "a key named by a source's Signed-By is trusted: exit $code: $(cat "$work/err")"

printf 'deb [arch=amd64 signed-by=%s] http://other.example noble main\n' "$work/other/ring.gpg" >"$work/apt/sources.list"
code=0
python3 "$verify" "$work/viasource" --apt-dir "$work/apt" >"$work/out" 2>"$work/err" || code=$?
[ "$code" -eq 0 ] || fail "a bracketed signed-by key is trusted too: exit $code: $(cat "$work/err")"

mklists "$work/nokey" "$work/good"
mkdir -p "$work/apt2/sources.list.d"
printf 'Types: deb\nURIs: http://mirror.example/ubuntu\nSuites: noble\n' >"$work/apt2/sources.list.d/one.sources"
code=0
python3 "$verify" "$work/nokey" --apt-dir "$work/apt2" >"$work/out" 2>"$work/err" || code=$?
[ "$code" -eq 1 ] || fail "with no trusted key configured the lists are refused: exit $code"

mklists "$work/wrongkey" "$work/other"
code=0
python3 "$verify" "$work/wrongkey" --apt-dir "$work/apt" >"$work/out" 2>"$work/err" || code=$?
[ "$code" -eq 0 ] || fail "a list signed by a key some source names is accepted: exit $code"

code=0
python3 "$verify" 2>/dev/null || code=$?
[ "$code" -eq 2 ] || fail "usage: exit $code, want 2"

if [ "$failures" -ne 0 ]; then
  echo "$failures check(s) failed" >&2
  exit 1
fi
echo "verify-saved-apt-lists: all checks passed"
