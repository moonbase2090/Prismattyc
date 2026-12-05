#!/usr/bin/env bash
# The checker fails when a forbidden marker is present, and its output is only file:line.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
checker=("${CHECK_RELEASE_TEXT_BASH:-bash}" "$root/scripts/check-release-text.sh")
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

home="$work/home"
mkdir -p "$home"
export HOME="$home"
unset RELEASE_DENYLIST
unset RELEASE_DENYLIST_FILE

clean_tree() {
  local dir="$1"
  mkdir -p "$dir/docs"
  printf '## [0.0.1]\n\nA public note.\n' >"$dir/CHANGELOG.md"
  printf '# Notes\n\nNothing private here.\n' >"$dir/README.md"
  printf 'Page/Home/End stays prose.\nbackground@2x.png is an asset name.\n' >"$dir/docs/sample.md"
}

assert_clean() {
  local dir="$1"
  local out err code=0
  out="$(mktemp)"
  err="$(mktemp)"
  "${checker[@]}" --root "$dir" >"$out" 2>"$err" || code=$?
  if [[ "$code" -ne 0 || -s "$out" || -s "$err" ]]; then
    echo "expected a clean tree to pass" >&2
    cat "$out" "$err" >&2
    exit 1
  fi
  rm -f "$out" "$err"
}

assert_hit() {
  local dir="$1"
  local forbidden="$2"
  local out err code=0
  out="$(mktemp)"
  err="$(mktemp)"
  "${checker[@]}" --root "$dir" >"$out" 2>"$err" || code=$?
  if [[ "$code" -eq 0 ]]; then
    echo "expected a hit" >&2
    exit 1
  fi
  if [[ ! -s "$out" ]]; then
    echo "expected file:line output" >&2
    exit 1
  fi
  if grep -F -q -- "$forbidden" "$out" "$err"; then
    echo "report included matched text" >&2
    exit 1
  fi
  if grep -E -v -q '^[^:]+:[0-9]+$' "$out"; then
    echo "report was not file:line" >&2
    cat "$out" >&2
    exit 1
  fi
  rm -f "$out" "$err"
}

clean_tree "$work/clean"
printf 'Contact 322824348+mb2090@users.noreply.github.com for the release.\n' >>"$work/clean/README.md"
assert_clean "$work/clean"

clean_tree "$work/desktop-prose"
printf 'These are host frames, not desktop-compositor captures.\n' >>"$work/desktop-prose/docs/sample.md"
assert_clean "$work/desktop-prose"

clean_tree "$work/desktop"
printf 'Machine DESKTOP-AB12CD was used.\n' >>"$work/desktop/CHANGELOG.md"
assert_hit "$work/desktop" "DESKTOP-AB12CD"

clean_tree "$work/users"
printf 'See /Users/someone/notes.\n' >>"$work/users/README.md"
assert_hit "$work/users" "/Users/someone"

clean_tree "$work/home-path"
printf 'Built under /home/runner/work.\n' >>"$work/home-path/docs/sample.md"
assert_hit "$work/home-path" "/home/runner"

clean_tree "$work/win"
printf 'C:\\Users\\someone\\AppData\n' >>"$work/win/CHANGELOG.md"
assert_hit "$work/win" 'C:\\Users\\someone'

clean_tree "$work/mail"
printf 'Write someone@example.com for help.\n' >>"$work/mail/README.md"
assert_hit "$work/mail" "someone@example.com"

clean_tree "$work/token"
printf 'token ghp_aaaaaaaaaaaaaaaaaaaa leaked\n' >>"$work/token/CHANGELOG.md"
assert_hit "$work/token" "ghp_aaaaaaaaaaaaaaaaaaaa"

clean_tree "$work/ip"
printf 'peer 192.168.1.20\n' >>"$work/ip/docs/sample.md"
assert_hit "$work/ip" "192.168.1.20"

clean_tree "$work/public-ip"
printf 'resolver 8.8.8.8\n' >>"$work/public-ip/docs/sample.md"
assert_clean "$work/public-ip"

clean_tree "$work/deny"
printf 'marker ZZZTOKEN in the notes\n' >>"$work/deny/CHANGELOG.md"
export RELEASE_DENYLIST="ZZZTOKEN"
assert_hit "$work/deny" "ZZZTOKEN"
unset RELEASE_DENYLIST

clean_tree "$work/missing-deny"
assert_clean "$work/missing-deny"

clean_tree "$work/bad-deny"
export RELEASE_DENYLIST="("
out="$(mktemp)"
err="$(mktemp)"
code=0
"${checker[@]}" --root "$work/bad-deny" >"$out" 2>"$err" || code=$?
if [[ "$code" -eq 0 ]]; then
  echo "invalid denylist pattern must fail" >&2
  exit 1
fi
if grep -F -q -- "(" "$err"; then
  echo "invalid pattern was echoed" >&2
  exit 1
fi
if ! grep -F -q "invalid pattern" "$err"; then
  echo "missing invalid-pattern notice" >&2
  exit 1
fi
unset RELEASE_DENYLIST
rm -f "$out" "$err"

# A reviewed line passes the denylist by the hash of its exact text.
sha256_of() {
  python3 -c 'import hashlib, sys; print(hashlib.sha256(sys.argv[1].encode()).hexdigest())' "$1"
}
reviewed_line='marker ZZZTOKEN in the notes'
export RELEASE_TEXT_REVIEWED="$work/reviewed.txt"
printf '# reviewed\n%s  CHANGELOG.md\n%s  README.md\n' \
  "$(sha256_of "$reviewed_line")" "$(sha256_of 'ZZZTOKEN beside /Users/someone')" >"$RELEASE_TEXT_REVIEWED"
export RELEASE_DENYLIST="ZZZTOKEN"

clean_tree "$work/reviewed"
printf '%s\n' "$reviewed_line" >>"$work/reviewed/CHANGELOG.md"
assert_clean "$work/reviewed"

clean_tree "$work/reviewed-edited"
printf '%s, edited\n' "$reviewed_line" >>"$work/reviewed-edited/CHANGELOG.md"
assert_hit "$work/reviewed-edited" "ZZZTOKEN"

clean_tree "$work/reviewed-generic"
printf 'ZZZTOKEN beside /Users/someone\n' >>"$work/reviewed-generic/README.md"
assert_hit "$work/reviewed-generic" "/Users/someone"

clean_tree "$work/reviewed-artifact"
printf '%s\n' "$reviewed_line" >"$work/reviewed-artifact.txt"
code=0
"${checker[@]}" --root "$work/reviewed-artifact" --artifact "$work/reviewed-artifact.txt" >"$work/reviewed-artifact.out" 2>&1 || code=$?
if [[ "$code" -eq 0 ]] || ! grep -F -q "reviewed-artifact.txt:" "$work/reviewed-artifact.out"; then
  echo "a reviewed line must not exempt an artifact" >&2
  cat "$work/reviewed-artifact.out" >&2
  exit 1
fi

clean_tree "$work/review-hashes"
printf 'another ZZZTOKEN line\n' >>"$work/review-hashes/docs/sample.md"
code=0
"${checker[@]}" --root "$work/review-hashes" --review-hashes >"$work/review-hashes.out" 2>&1 || code=$?
expected="$(sha256_of 'another ZZZTOKEN line')  $work/review-hashes/docs/sample.md:3"
if [[ "$code" -ne 0 || "$(cat "$work/review-hashes.out")" != "$expected" ]]; then
  echo "--review-hashes must print the hash and file:line of an unreviewed hit" >&2
  cat "$work/review-hashes.out" >&2
  exit 1
fi
if grep -F -q "ZZZTOKEN" "$work/review-hashes.out"; then
  echo "--review-hashes printed the matched text" >&2
  exit 1
fi

# The hash is taken without a CRLF line's carriage return.
clean_tree "$work/reviewed-crlf"
printf '%s\r\n' "$reviewed_line" >>"$work/reviewed-crlf/CHANGELOG.md"
assert_clean "$work/reviewed-crlf"

# An entry binds to the line text, not the file it was reviewed in: the release
# workflow also scans the generated notes, which repeat changelog lines.
printf '%s\n' "$reviewed_line" >"$work/release-notes.md"
clean_tree "$work/reviewed-extra"
code=0
"${checker[@]}" --root "$work/reviewed-extra" --extra "$work/release-notes.md" >"$work/reviewed-extra.out" 2>&1 || code=$?
if [[ "$code" -ne 0 || -s "$work/reviewed-extra.out" ]]; then
  echo "a reviewed changelog line must pass in the generated release notes" >&2
  cat "$work/reviewed-extra.out" >&2
  exit 1
fi

# Only the full digest matches: one differing character does not.
digest="$(sha256_of "$reviewed_line")"
last="${digest: -1}"
if [[ "$last" == 0 ]]; then other=1; else other=0; fi
printf '%s%s  CHANGELOG.md\n' "${digest%?}" "$other" >"$RELEASE_TEXT_REVIEWED"
clean_tree "$work/reviewed-near-miss"
printf '%s\n' "$reviewed_line" >>"$work/reviewed-near-miss/CHANGELOG.md"
assert_hit "$work/reviewed-near-miss" "ZZZTOKEN"

# A shortened digest is refused rather than matched as a prefix.
printf '%s  CHANGELOG.md\n' "${digest:0:16}" >"$RELEASE_TEXT_REVIEWED"
clean_tree "$work/reviewed-short"
printf '%s\n' "$reviewed_line" >>"$work/reviewed-short/CHANGELOG.md"
code=0
"${checker[@]}" --root "$work/reviewed-short" >/dev/null 2>"$work/reviewed-short.err" || code=$?
if [[ "$code" -ne 2 ]] || ! grep -F -q "invalid reviewed-line entry" "$work/reviewed-short.err"; then
  echo "a shortened digest must be refused" >&2
  exit 1
fi

printf 'not-a-digest  CHANGELOG.md\n' >"$RELEASE_TEXT_REVIEWED"
clean_tree "$work/bad-reviewed"
code=0
"${checker[@]}" --root "$work/bad-reviewed" >/dev/null 2>"$work/bad-reviewed.err" || code=$?
if [[ "$code" -ne 2 ]] || ! grep -F -q "invalid reviewed-line entry" "$work/bad-reviewed.err"; then
  echo "an invalid reviewed-line entry must stop the check" >&2
  exit 1
fi
unset RELEASE_DENYLIST RELEASE_TEXT_REVIEWED

artifact="$work/artifact.bin"
printf 'prefix\0DESKTOP-ZZZZ9999\0suffix\n' >"$artifact"
clean_tree "$work/bin"
out="$(mktemp)"
code=0
"${checker[@]}" --root "$work/bin" --artifact "$artifact" >"$out" 2>"$work/bin.err" || code=$?
if [[ "$code" -eq 0 ]]; then
  echo "artifact marker must fail" >&2
  exit 1
fi
if grep -F -q "DESKTOP-ZZZZ9999" "$out" "$work/bin.err"; then
  echo "artifact report included matched text" >&2
  exit 1
fi
if ! grep -q "^${artifact}:[0-9][0-9]*$" "$out"; then
  echo "artifact report was not file:line" >&2
  cat "$out" >&2
  exit 1
fi

assert_artifact_hit() {
  local label="$1"
  local path="$2"
  local forbidden="$3"
  clean_tree "$work/$label"
  local out err code=0
  out="$(mktemp)"
  err="$(mktemp)"
  "${checker[@]}" --root "$work/$label" --artifact "$path" >"$out" 2>"$err" || code=$?
  if [[ "$code" -eq 0 ]]; then
    echo "$label: planted marker must fail" >&2
    exit 1
  fi
  if grep -F -q -- "$forbidden" "$out" "$err"; then
    echo "$label: report included matched text" >&2
    exit 1
  fi
  if ! grep -q "^${path}:[0-9][0-9]*$" "$out"; then
    echo "$label: report was not file:line" >&2
    cat "$out" "$err" >&2
    exit 1
  fi
  rm -f "$out" "$err"
}

marker="/Users/privateuser/secret"
python3 - "$work" <<'PY'
import io
import pathlib
import tarfile
import zipfile

work = pathlib.Path(__import__("sys").argv[1])
marker = "/Users/privateuser/secret"
desktop = "DESKTOP-SECRET123"

# Plain ZIP member
zip_path = work / "planted.zip"
with zipfile.ZipFile(zip_path, "w") as archive:
    archive.writestr("notes.txt", f"path {marker}\n")

# tar.gz member
tar_path = work / "planted.tar.gz"
with tarfile.open(tar_path, "w:gz") as archive:
    data = f"path {marker}\n".encode()
    info = tarfile.TarInfo(name="notes.txt")
    info.size = len(data)
    archive.addfile(info, io.BytesIO(data))

# Nested ZIP inside tar.gz
nested_path = work / "nested.tar.gz"
inner = io.BytesIO()
with zipfile.ZipFile(inner, "w") as archive:
    archive.writestr("inner.txt", f"path {marker}\n")
inner_bytes = inner.getvalue()
with tarfile.open(nested_path, "w:gz") as archive:
    info = tarfile.TarInfo(name="inner.zip")
    info.size = len(inner_bytes)
    archive.addfile(info, io.BytesIO(inner_bytes))

# ZIP comment
comment_path = work / "comment.zip"
with zipfile.ZipFile(comment_path, "w") as archive:
    archive.writestr("ok.txt", "clean\n")
    archive.comment = marker.encode()

# ZIP symlink target
symlink_zip = work / "symlink.zip"
with zipfile.ZipFile(symlink_zip, "w") as archive:
    info = zipfile.ZipInfo("link")
    info.create_system = 3
    info.external_attr = (0o120777 << 16)
    archive.writestr(info, marker)

# tar.gz symlink target
symlink_tar = work / "symlink.tar.gz"
with tarfile.open(symlink_tar, "w:gz") as archive:
    info = tarfile.TarInfo(name="link")
    info.type = tarfile.SYMTYPE
    info.linkname = marker
    archive.addfile(info)

# UTF-16LE wide string in a binary blob
utf16_path = work / "utf16le.bin"
payload = b"pad\0" + desktop.encode("utf-16le") + b"\0\0tail"
utf16_path.write_bytes(payload)
PY

assert_artifact_hit "zip" "$work/planted.zip" "$marker"
assert_artifact_hit "targz" "$work/planted.tar.gz" "$marker"
assert_artifact_hit "nested" "$work/nested.tar.gz" "$marker"
assert_artifact_hit "zip-comment" "$work/comment.zip" "$marker"
assert_artifact_hit "zip-symlink" "$work/symlink.zip" "$marker"
assert_artifact_hit "tar-symlink" "$work/symlink.tar.gz" "$marker"
assert_artifact_hit "utf16le" "$work/utf16le.bin" "DESKTOP-SECRET123"

# Encrypted ZIP members are uninspectable; fail closed rather than exit 0.
printf 'path %s\n' "$marker" >"$work/secret-notes.txt"
if ! zip -q -P 'test-pass' -j "$work/encrypted.zip" "$work/secret-notes.txt"; then
  echo "zip encryption helper unavailable" >&2
  exit 1
fi
clean_tree "$work/encrypted"
out="$(mktemp)"
err="$(mktemp)"
code=0
"${checker[@]}" --root "$work/encrypted" --artifact "$work/encrypted.zip" >"$out" 2>"$err" || code=$?
if [[ "$code" -eq 0 ]]; then
  echo "encrypted zip must fail closed" >&2
  cat "$out" "$err" >&2
  exit 1
fi
if ! grep -F -q "artifact could not be read: $work/encrypted.zip: zip member could not be read" "$err"; then
  echo "encrypted zip missing fail-closed notice" >&2
  cat "$err" >&2
  exit 1
fi
rm -f "$out" "$err"

# A ZIP member larger than the per-member budget must fail closed (no silent truncate).
python3 - "$work/oversize.zip" <<'PY'
import pathlib
import sys
import zipfile

path = pathlib.Path(sys.argv[1])
payload = (b"A" * (8 * 1024 * 1024 + 64)) + b"DESKTOP-OVERSIZE1"
with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_STORED) as archive:
    archive.writestr("big.bin", payload)
PY
clean_tree "$work/oversize"
out="$(mktemp)"
err="$(mktemp)"
code=0
RELEASE_TEXT_MAX_MEMBER=8388608 "${checker[@]}" --root "$work/oversize" --artifact "$work/oversize.zip" >"$out" 2>"$err" || code=$?
if [[ "$code" -eq 0 ]]; then
  echo "oversize zip member must fail closed" >&2
  cat "$out" "$err" >&2
  exit 1
fi
if ! grep -F -q "artifact could not be read: $work/oversize.zip: member larger than the 8388608-byte member limit" "$err"; then
  echo "oversize zip missing fail-closed notice" >&2
  cat "$err" >&2
  exit 1
fi
rm -f "$out" "$err"

# An archive whose members add up to more than the old 512 MiB total budget, with each
# member under the per-member limit, must still scan (the macOS app archive grew past it).
python3 - "$work/large.zip" <<'PY'
import pathlib
import sys
import zipfile

path = pathlib.Path(sys.argv[1])
chunk = b"\0" * (1024 * 1024)
with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
    for index in range(3):
        with archive.open(f"App.app/Contents/MacOS/bin{index}", "w", force_zip64=True) as member:
            for _ in range(180):
                member.write(chunk)
PY
clean_tree "$work/large"
out="$(mktemp)"
err="$(mktemp)"
code=0
"${checker[@]}" --root "$work/large" --artifact "$work/large.zip" >"$out" 2>"$err" || code=$?
if [[ "$code" -ne 0 || -s "$out" || -s "$err" ]]; then
  echo "a 540 MiB archive of small members must scan clean" >&2
  cat "$out" "$err" >&2
  exit 1
fi
rm -f "$out" "$err" "$work/large.zip"

# The checker either scans ARTIFACT clean or fails closed naming REASON, with any
# VAR=VALUE limits set: scan_with LIMITS... -- ARTIFACT [REASON].
scan_with() {
  local limits=()
  while [[ "$1" != "--" ]]; do
    limits+=("$1")
    shift
  done
  shift
  local artifact="$1"
  local reason="${2-}"
  local out err code=0
  clean_tree "$work/limits"
  out="$(mktemp)"
  err="$(mktemp)"
  env ${limits[@]+"${limits[@]}"} "${checker[@]}" --root "$work/limits" --artifact "$artifact" >"$out" 2>"$err" || code=$?
  if [[ -z "$reason" ]]; then
    if [[ "$code" -ne 0 || -s "$out" || -s "$err" ]]; then
      echo "${limits[*]}: expected $artifact to scan clean" >&2
      cat "$out" "$err" >&2
      exit 1
    fi
  elif [[ "$code" -eq 0 ]] || ! grep -F -q "artifact could not be read: $artifact: $reason" "$err"; then
    echo "${limits[*]}: expected $artifact to fail closed with: $reason" >&2
    cat "$out" "$err" >&2
    exit 1
  fi
  rm -f "$out" "$err"
}

# Members of SIZE zero bytes each, stored: zeros_zip PATH SIZE...
zeros_zip() {
  python3 - "$@" <<'PY'
import sys
import zipfile

with zipfile.ZipFile(sys.argv[1], "w", compression=zipfile.ZIP_STORED) as archive:
    for index, size in enumerate(sys.argv[2:]):
        archive.writestr(f"part{index}.bin", b"\0" * int(size))
PY
}

# The total budget counts every member: filling it exactly passes, one byte
# more fails closed and says it was the total budget, not a broken archive.
zeros_zip "$work/budget.zip" 4194304 4194304
scan_with RELEASE_TEXT_MAX_BYTES=8388608 -- "$work/budget.zip"
scan_with RELEASE_TEXT_MAX_BYTES=8388607 -- "$work/budget.zip" \
  "total scan budget of 8388607 bytes exhausted (RELEASE_TEXT_MAX_BYTES)"

# The per-member cap holds under the larger total: a member at the cap passes,
# one byte over fails closed and names the member limit.
zeros_zip "$work/member-at-cap.zip" 4194304
zeros_zip "$work/member-over-cap.zip" 4194305
scan_with RELEASE_TEXT_MAX_MEMBER=4194304 -- "$work/member-at-cap.zip"
scan_with RELEASE_TEXT_MAX_MEMBER=4194304 -- "$work/member-over-cap.zip" \
  "member larger than the 4194304-byte member limit (RELEASE_TEXT_MAX_MEMBER)"
rm -f "$work/budget.zip" "$work/member-at-cap.zip" "$work/member-over-cap.zip"

# A .zip that is not a ZIP fails closed and says so.
printf 'not a zip archive\n' >"$work/broken.zip"
scan_with -- "$work/broken.zip" "zip could not be opened"

# Nesting beyond the depth limit must fail closed (no silent skip).
python3 - "$work/deep.zip" <<'PY'
import io
import pathlib
import sys
import zipfile

marker = b"path /Users/privateuser/secret\n"
buf = io.BytesIO()
with zipfile.ZipFile(buf, "w") as archive:
    archive.writestr("notes.txt", marker)
payload = buf.getvalue()
# Ten zip layers so an archive remains when depth reaches the cap.
for _ in range(9):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as archive:
        archive.writestr("inner.zip", payload)
    payload = buf.getvalue()
pathlib.Path(sys.argv[1]).write_bytes(payload)
PY
clean_tree "$work/deep"
out="$(mktemp)"
err="$(mktemp)"
code=0
"${checker[@]}" --root "$work/deep" --artifact "$work/deep.zip" >"$out" 2>"$err" || code=$?
if [[ "$code" -eq 0 ]]; then
  echo "deeply nested zip must fail closed" >&2
  cat "$out" "$err" >&2
  exit 1
fi
if ! grep -F -q "artifact could not be read: $work/deep.zip: archive nesting exceeds depth limit" "$err"; then
  echo "deep zip missing fail-closed notice" >&2
  cat "$out" "$err" >&2
  exit 1
fi
rm -f "$out" "$err"

# Compressed archives must not be accepted when the marker is only in members.
# (The planted ZIP above fails; a clean ZIP still passes.)
python3 - "$work/clean-artifact.zip" <<'PY'
import pathlib, zipfile, sys
path = pathlib.Path(sys.argv[1])
with zipfile.ZipFile(path, "w") as archive:
    archive.writestr("ok.txt", "public release notes\n")
PY
clean_tree "$work/clean-zip"
out="$(mktemp)"
err="$(mktemp)"
code=0
"${checker[@]}" --root "$work/clean-zip" --artifact "$work/clean-artifact.zip" >"$out" 2>"$err" || code=$?
if [[ "$code" -ne 0 || -s "$out" || -s "$err" ]]; then
  echo "clean zip artifact must pass" >&2
  cat "$out" "$err" >&2
  exit 1
fi
rm -f "$out" "$err"

repo_out="$(mktemp)"
repo_err="$(mktemp)"
repo_code=0
"${checker[@]}" --root "$root" >"$repo_out" 2>"$repo_err" || repo_code=$?
if [[ "$repo_code" -ne 0 || -s "$repo_out" || -s "$repo_err" ]]; then
  echo "current tree matched a generic pattern" >&2
  cat "$repo_out" "$repo_err" >&2
  exit 1
fi
rm -f "$repo_out" "$repo_err"

echo "check-release-text tests passed"
