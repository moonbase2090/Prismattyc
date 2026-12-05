#!/usr/bin/env bash
# The check accepts package lists and saved packages that a repository's own
# configured source signed, and refuses or drops anything else: a changed
# Packages file or package, an InRelease signed by a key that belongs to a
# different source, lists that match no configured source, a compressed index.
# It uses real gpg signatures.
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

# apt configuration with one deb822 source per "host:keyring" argument; a keyring
# of "-" names no Signed-By, so that source uses the trusted keyrings.
mkapt() {
  local dir="$1"
  shift
  mkdir -p "$dir/sources.list.d" "$dir/trusted.gpg.d"
  : >"$dir/sources.list.d/test.sources"
  local spec host ring
  for spec in "$@"; do
    host="${spec%%:*}"
    ring="${spec#*:}"
    {
      printf 'Types: deb\nURIs: http://%s/ubuntu/\nSuites: noble\n' "$host"
      [ "$ring" = "-" ] || printf 'Signed-By: %s\n' "$ring"
      printf '\n'
    } >>"$dir/sources.list.d/test.sources"
  done
}

PK=mirror.example_ubuntu_dists_noble_main_binary-amd64_Packages
IR=mirror.example_ubuntu_dists_noble_InRelease

# Build a cache directory: an InRelease for host $3 (signed by the key home $2)
# listing a Packages file, which lists one package whose .deb is saved next to
# the lists.
mklists() {
  local dir="$1" signer="$2" host="${3:-mirror.example}" l="$1/lists"
  local pk="${host}_ubuntu_dists_noble_main_binary-amd64_Packages"
  local ir="${host}_ubuntu_dists_noble_InRelease"
  mkdir -p "$l"
  printf 'deb bytes\n' >"$dir/alpha_1%3a1.0_amd64.deb"
  local dsize ddigest
  dsize=$(wc -c <"$dir/alpha_1%3a1.0_amd64.deb" | tr -d ' ')
  ddigest=$(shasum -a 256 "$dir/alpha_1%3a1.0_amd64.deb" | cut -d' ' -f1)
  printf 'Package: alpha\nVersion: 1:1.0\nArchitecture: amd64\nSize: %s\nSHA256: %s\nFilename: pool/main/a/alpha/alpha_1.0_amd64.deb\n' \
    "$dsize" "$ddigest" >"$l/$pk"
  local size digest
  size=$(wc -c <"$l/$pk" | tr -d ' ')
  digest=$(shasum -a 256 "$l/$pk" | cut -d' ' -f1)
  printf 'Origin: Test\nSuite: noble\nSHA256:\n %s %s main/binary-amd64/Packages\n' \
    "$digest" "$size" >"$work/release"
  GNUPGHOME="$signer" gpg --batch --quiet --clearsign --output "$l/$ir" "$work/release"
}

# Add a second repository's InRelease and Packages (no package of its own).
addrepo() {
  local dir="$1" signer="$2" host="$3" l="$1/lists"
  local pk="${host}_ubuntu_dists_noble_main_binary-amd64_Packages"
  printf 'Package: beta\nVersion: 1.0\nArchitecture: amd64\nSize: 1\nSHA256: 00\nFilename: x\n' >"$l/$pk"
  local size digest
  size=$(wc -c <"$l/$pk" | tr -d ' ')
  digest=$(shasum -a 256 "$l/$pk" | cut -d' ' -f1)
  printf 'Suite: noble\nSHA256:\n %s %s main/binary-amd64/Packages\n' "$digest" "$size" >"$work/release2"
  GNUPGHOME="$signer" gpg --batch --quiet --clearsign --output "$l/${host}_ubuntu_dists_noble_InRelease" "$work/release2"
}

expect() {
  local label="$1" want="$2" dir="$3" apt="$4"
  local code=0
  python3 "$verify" "$dir" --apt-dir "$apt" >"$work/out" 2>"$work/err" || code=$?
  if [ "$code" -ne "$want" ]; then
    fail "$label: exit $code, want $want: $(cat "$work/err")"
  fi
  # A crash exits 1 like a refusal, so a refusal must name its reason.
  if grep -q 'Traceback' "$work/err"; then
    fail "$label: the verifier crashed: $(cat "$work/err")"
  fi
  if [ "$want" -eq 1 ] && ! grep -q 'not verified\|dropped' "$work/err" "$work/out"; then
    fail "$label: refused without a reason: $(cat "$work/err")"
  fi
}

mkapt "$work/apt" "mirror.example:$work/good/ring.gpg"

mklists "$work/ok" "$work/good"
expect "signed and matching lists and packages are accepted" 0 "$work/ok" "$work/apt"

mklists "$work/samelen" "$work/good"
python3 - "$work/samelen/lists/$PK" <<'PY'
import sys
p = sys.argv[1]
data = bytearray(open(p, "rb").read())
data[data.index(b"1.0")] = ord("2")
open(p, "wb").write(data)
PY
expect "a Packages file changed to the same length is refused" 1 "$work/samelen" "$work/apt"

mklists "$work/badpkg" "$work/good"
printf 'tampered\n' >"$work/badpkg/alpha_1%3a1.0_amd64.deb"
expect "a saved package that differs from its Packages entry is refused" 1 "$work/badpkg" "$work/apt"

mklists "$work/samepkg" "$work/good"
printf 'DEB BYTES\n' >"$work/samepkg/alpha_1%3a1.0_amd64.deb"
expect "a saved package changed to the same length is refused" 1 "$work/samepkg" "$work/apt"

mklists "$work/unlisted" "$work/good"
printf 'deb bytes\n' >"$work/unlisted/beta_1.0_amd64.deb"
expect "a saved package no Packages entry lists is refused" 1 "$work/unlisted" "$work/apt"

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
expect "a package file named with a variant label from Filename is accepted" 0 "$work/variant" "$work/apt"
mv "$work/variant/alpha_1%3a1.0_amd64v3.deb" "$work/variant/alpha_1%3a1.0_amd64v9.deb"
expect "a package file with a label no entry names is refused" 1 "$work/variant" "$work/apt"

mklists "$work/resigned" "$work/good"
sed -i.bak 's/^Suite: noble/Suite: other/' "$work/resigned/lists/$IR"
expect "an edited InRelease is refused" 1 "$work/resigned" "$work/apt"

mklists "$work/trailing" "$work/good"
printf 'SHA256:\n 00 1 main/binary-amd64/Packages\n' >>"$work/trailing/lists/$IR"
expect "text after the signature is refused" 1 "$work/trailing" "$work/apt"

mklists "$work/leading" "$work/good"
{ printf 'SHA256:\n 00 1 main/binary-amd64/Packages\n'; cat "$work/leading/lists/$IR"; } >"$work/lead.tmp"
mv "$work/lead.tmp" "$work/leading/lists/$IR"
expect "text before the signed block is refused" 1 "$work/leading" "$work/apt"

mklists "$work/foreign" "$work/other"
expect "an InRelease signed by a key its source does not name is refused" 1 "$work/foreign" "$work/apt"

mklists "$work/compressed" "$work/good"
: >"$work/compressed/lists/$PK.xz"
expect "a compressed index is refused" 1 "$work/compressed" "$work/apt"

mkdir -p "$work/bare/lists"
printf 'x\n' >"$work/bare/lists/$PK"
expect "lists with no InRelease are refused" 1 "$work/bare" "$work/apt"

mkdir -p "$work/empty/lists"
expect "an empty lists directory is refused" 1 "$work/empty" "$work/apt"

# Per source: two sources, each with its own key. A repository signed with the
# other source's key is dropped, the other repository kept.
mkapt "$work/apt2" "mirror.example:$work/good/ring.gpg" "second.example:$work/other/ring.gpg"
mklists "$work/two" "$work/good"
addrepo "$work/two" "$work/good" second.example
expect "a repository signed with another source's key is dropped, the rest kept" 0 "$work/two" "$work/apt2"
[ ! -e "$work/two/lists/second.example_ubuntu_dists_noble_InRelease" ] \
  && [ ! -e "$work/two/lists/second.example_ubuntu_dists_noble_main_binary-amd64_Packages" ] \
  || fail "the repository signed with the wrong source's key was kept"
[ -e "$work/two/lists/$IR" ] || fail "the verified repository's InRelease was removed"

mklists "$work/twook" "$work/good"
addrepo "$work/twook" "$work/other" second.example
expect "each repository signed with its own source's key is accepted" 0 "$work/twook" "$work/apt2"
[ -e "$work/twook/lists/second.example_ubuntu_dists_noble_InRelease" ] || fail "a correctly signed second repository was dropped"

# A package only a dropped repository lists is refused.
mklists "$work/onlybad" "$work/good"
printf 'beta bytes\n' >"$work/onlybad/beta_1.0_amd64.deb"
bsize=$(wc -c <"$work/onlybad/beta_1.0_amd64.deb" | tr -d ' ')
bdigest=$(shasum -a 256 "$work/onlybad/beta_1.0_amd64.deb" | cut -d' ' -f1)
printf 'Package: beta\nVersion: 1.0\nArchitecture: amd64\nSize: %s\nSHA256: %s\nFilename: x\n' "$bsize" "$bdigest" \
  >"$work/onlybad/lists/second.example_ubuntu_dists_noble_main_binary-amd64_Packages"
psize=$(wc -c <"$work/onlybad/lists/second.example_ubuntu_dists_noble_main_binary-amd64_Packages" | tr -d ' ')
pdigest=$(shasum -a 256 "$work/onlybad/lists/second.example_ubuntu_dists_noble_main_binary-amd64_Packages" | cut -d' ' -f1)
printf 'Suite: noble\nSHA256:\n %s %s main/binary-amd64/Packages\n' "$pdigest" "$psize" >"$work/release4"
GNUPGHOME="$work/good" gpg --batch --quiet --clearsign --output "$work/onlybad/lists/second.example_ubuntu_dists_noble_InRelease" "$work/release4"
expect "a package only a dropped repository lists is refused" 1 "$work/onlybad" "$work/apt2"

# Lists that match no configured source are dropped.
mklists "$work/nosource" "$work/good"
addrepo "$work/nosource" "$work/good" unconfigured.example
expect "lists matching no configured source are dropped, the rest kept" 0 "$work/nosource" "$work/apt"
[ ! -e "$work/nosource/lists/unconfigured.example_ubuntu_dists_noble_InRelease" ] || fail "lists matching no source were kept"

# A source with no Signed-By uses apt's trusted keyrings, and no one else's.
mkapt "$work/apt3" "mirror.example:-" "second.example:$work/other/ring.gpg"
cp "$work/good/ring.gpg" "$work/apt3/trusted.gpg.d/archive.gpg"
mklists "$work/trusted" "$work/good"
expect "a source with no Signed-By accepts a trusted keyring's key" 0 "$work/trusted" "$work/apt3"
mklists "$work/trustedbad" "$work/other"
expect "a source with no Signed-By refuses another source's Signed-By key" 1 "$work/trustedbad" "$work/apt3"

# One-line sources: options, scheme and trailing slash.
mkdir -p "$work/apt4"
printf 'deb [arch=amd64 signed-by=%s] https://mirror.example/ubuntu/ noble main\n' "$work/good/ring.gpg" >"$work/apt4/sources.list"
mklists "$work/oneline" "$work/good"
expect "a one-line source with signed-by is matched and accepted" 0 "$work/oneline" "$work/apt4"

# mirror+file: the list names the mirrors that lists may come from.
mkdir -p "$work/apt5/sources.list.d"
printf 'http://other.example/ubuntu/\tpriority:1\nhttp://mirror.example/ubuntu/\tpriority:2\n' >"$work/mirrors.txt"
printf 'Types: deb\nURIs: mirror+file:%s\nSuites: noble\nSigned-By: %s\n' "$work/mirrors.txt" "$work/good/ring.gpg" >"$work/apt5/sources.list.d/m.sources"
mklists "$work/mirror" "$work/good"
expect "a mirror+file source matches the lists of a mirror it names" 0 "$work/mirror" "$work/apt5"

# The runner image names the lists after the mirror list file itself.
mkdir -p "$work/apt7/sources.list.d" "$work/mlist"
printf 'http://mirror.example/ubuntu/\tpriority:1\n' >"$work/mlist/ubuntu"
printf 'Types: deb\nURIs: mirror+file:%s\nSuites: noble\nSigned-By: %s\n' "$work/mlist/ubuntu" "$work/good/ring.gpg" >"$work/apt7/sources.list.d/m.sources"
filehost=$(python3 -c 'import importlib.util,sys
s=importlib.util.spec_from_file_location("v",sys.argv[1]);m=importlib.util.module_from_spec(s);s.loader.exec_module(m)
print(m.quote_for_list_name(sys.argv[2][:-len("/ubuntu")]))' "$verify" "$work/mlist/ubuntu")
mklists "$work/byfile" "$work/good" "$filehost"
expect "lists named after the mirror list file are matched and accepted" 0 "$work/byfile" "$work/apt7"

# A Signed-By that is not a binary keyring file gives no key: the lists are dropped.
mkdir -p "$work/apt6/sources.list.d"
printf 'Types: deb\nURIs: http://mirror.example/ubuntu/\nSuites: noble\nSigned-By: 0123456789ABCDEF0123456789ABCDEF01234567\n' >"$work/apt6/sources.list.d/f.sources"
mklists "$work/fingerprint" "$work/good"
expect "a Signed-By fingerprint gives no keyring, so the lists are dropped" 1 "$work/fingerprint" "$work/apt6"

# Source forms this check cannot honour exactly fail closed: the lists that a
# widened reading would accept are dropped, so nothing verifies.
mkdir -p "$work/apt8/sources.list.d"
printf 'Types: deb\nURIs: http://mirror.example/ubuntu/\nSuites: noble\nSigned-By: %s\n 0123456789ABCDEF0123456789ABCDEF01234567\n' "$work/good/ring.gpg" >"$work/apt8/sources.list.d/c.sources"
mklists "$work/continued" "$work/good"
expect "a Signed-By with a continuation line is not read as its first line" 1 "$work/continued" "$work/apt8"

mkdir -p "$work/apt9/sources.list.d"
printf 'Types: deb\nURIs: http://mirror.example/ubuntu/\nSuites: noble\nSigned-By: %s,0123456789ABCDEF0123456789ABCDEF01234567\n' "$work/good/ring.gpg" >"$work/apt9/sources.list.d/c.sources"
mklists "$work/ringfpr" "$work/good"
expect "a Signed-By naming a keyring and a fingerprint does not trust the whole keyring" 1 "$work/ringfpr" "$work/apt9"

mkdir -p "$work/apt10"
printf 'deb [signed-by=%s signed-by+=0123456789ABCDEF0123456789ABCDEF01234567] http://mirror.example/ubuntu/ noble main\n' "$work/good/ring.gpg" >"$work/apt10/sources.list"
mklists "$work/oneopt" "$work/good"
expect "a one-line signed-by option variant is not read as plain signed-by" 1 "$work/oneopt" "$work/apt10"

mkdir -p "$work/apt11/sources.list.d"
{
  printf 'Types: deb\nURIs: http://mirror.example/ubuntu/\nSuites: noble\nSigned-By: %s\n\n' "$work/good/ring.gpg"
  printf 'Types: deb\nURIs: http://mirror.example/ubuntu/\nSuites: noble\nSigned-By: %s\n' "$work/other/ring.gpg"
} >"$work/apt11/sources.list.d/d.sources"
mklists "$work/twodefs" "$work/good"
expect "two definitions of one source that disagree on keys trust neither" 1 "$work/twodefs" "$work/apt11"

# The same package file listed with different digests by two verified
# repositories is ambiguous: apt's own choice is not reproduced here.
mkapt "$work/apt12" "mirror.example:$work/good/ring.gpg" "second.example:$work/good/ring.gpg"
mklists "$work/ambig" "$work/good"
addrepo "$work/ambig" "$work/good" second.example
SPK="$work/ambig/lists/second.example_ubuntu_dists_noble_main_binary-amd64_Packages"
printf 'Package: alpha\nVersion: 1:1.0\nArchitecture: amd64\nSize: 99\nSHA256: %s\nFilename: pool/main/a/alpha/alpha_1.0_amd64.deb\n' \
  "$(printf 'x' | shasum -a 256 | cut -d' ' -f1)" >"$SPK"
spsize=$(wc -c <"$SPK" | tr -d ' ')
spdigest=$(shasum -a 256 "$SPK" | cut -d' ' -f1)
printf 'Suite: noble\nSHA256:\n %s %s main/binary-amd64/Packages\n' "$spdigest" "$spsize" >"$work/release5"
GNUPGHOME="$work/good" gpg --batch --quiet --yes --clearsign --output "$work/ambig/lists/second.example_ubuntu_dists_noble_InRelease" "$work/release5"
expect "a package listed with different digests by two repositories is refused" 1 "$work/ambig" "$work/apt12"
grep -q 'different digests' "$work/err" || fail "the ambiguity was refused for another reason: $(cat "$work/err")"

code=0
python3 "$verify" 2>/dev/null || code=$?
[ "$code" -eq 2 ] || fail "usage: exit $code, want 2"

if [ "$failures" -ne 0 ]; then
  echo "$failures check(s) failed" >&2
  exit 1
fi
echo "verify-saved-apt-lists: all checks passed"
