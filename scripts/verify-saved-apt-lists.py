#!/usr/bin/env python3
"""Check restored apt package lists against their signed repository metadata.

CI restores a saved apt state directory from a cache before a privileged
install. Before apt trusts the lists in it, this checks offline that each
InRelease file carries a valid signature from a key the system already trusts,
and that each saved Packages file has the size and SHA-256 that signed
InRelease lists for it. apt then checks every cached .deb against the hashes in
those lists. Anything it cannot prove makes the check fail, and the caller
downloads fresh, authenticated lists instead.

Usage: verify-saved-apt-lists.py LISTS_DIR [--keyring FILE ...]
Exit status: 0 verified, 1 not verified, 2 usage.
"""
import glob
import hashlib
import os
import subprocess
import sys
import tempfile

DEFAULT_KEYRINGS = [
    "/usr/share/keyrings/ubuntu-archive-keyring.gpg",
    "/etc/apt/trusted.gpg",
] + sorted(glob.glob("/etc/apt/trusted.gpg.d/*.gpg"))


def fail(message):
    print(f"verify-saved-apt-lists: not verified: {message}", file=sys.stderr)
    return 1


BEGIN_SIGNED = "-----BEGIN PGP SIGNED MESSAGE-----\n"
BEGIN_SIGNATURE = "\n-----BEGIN PGP SIGNATURE-----\n"
END_SIGNATURE = "-----END PGP SIGNATURE-----"


def signed_text(path, keyrings):
    """Return the text of a clear-signed file if a trusted key signed it.

    The file is copied first, so the bytes that are checked are the bytes that
    are read. The whole file must be one signed block: text before it or after
    it would not be covered by the signature, so such a file is refused.
    """
    with tempfile.TemporaryDirectory() as tmp:
        copy = os.path.join(tmp, "InRelease")
        with open(path, "rb") as source, open(copy, "wb") as target:
            target.write(source.read())
        cmd = ["gpgv", "--quiet", "--status-fd", "1"]
        for keyring in keyrings:
            cmd += ["--keyring", keyring]
        cmd.append(copy)
        result = subprocess.run(cmd, capture_output=True, text=True)
        statuses = [line.split()[1] for line in result.stdout.splitlines() if line.startswith("[GNUPG:] ")]
        if result.returncode != 0 or "VALIDSIG" not in statuses or "BADSIG" in statuses:
            return None
        with open(copy, encoding="utf-8", errors="strict") as handle:
            data = handle.read()
    if not data.startswith(BEGIN_SIGNED) or data.count("-----BEGIN PGP SIGNED MESSAGE-----") != 1:
        return None
    if data.count(BEGIN_SIGNATURE) != 1 or not data.rstrip("\n").endswith(END_SIGNATURE):
        return None
    head, _, rest = data.partition("\n\n")
    body, _, _ = rest.partition(BEGIN_SIGNATURE)
    return "\n".join(line[2:] if line.startswith("- ") else line for line in body.split("\n"))


def sha256_table(text):
    """Map path -> (size, sha256) from the SHA256 section of a Release file."""
    table = {}
    in_section = False
    for line in text.splitlines():
        if line.startswith("SHA256:"):
            in_section = True
        elif in_section and line.startswith(" "):
            fields = line.split()
            if len(fields) == 3:
                table[fields[2]] = (int(fields[1]), fields[0])
        else:
            in_section = False
    return table


def decode_list_name(name):
    """apt writes '/' as '_' and '_' as '%5f' in list file names."""
    return name.replace("_", "/").replace("%5f", "_")


def main(argv):
    args = argv[1:]
    keyrings = []
    while "--keyring" in args:
        i = args.index("--keyring")
        if i + 1 >= len(args):
            return 2
        keyrings.append(args[i + 1])
        del args[i : i + 2]
    if len(args) != 1:
        print(__doc__, file=sys.stderr)
        return 2
    lists = args[0]
    if not keyrings:
        keyrings = [k for k in DEFAULT_KEYRINGS if os.path.isfile(k)]
    if not keyrings:
        return fail("no trusted keyring found")
    if not os.path.isdir(lists):
        return fail(f"{lists} is not a directory")

    names = sorted(n for n in os.listdir(lists) if os.path.isfile(os.path.join(lists, n)))
    tables = {}
    for name in names:
        if name.endswith("_InRelease"):
            text = signed_text(os.path.join(lists, name), keyrings)
            if text is None:
                return fail(f"{name} has no valid signature from a trusted key")
            tables[name[: -len("InRelease")]] = sha256_table(text)
    if not tables:
        return fail("no signed InRelease file")

    checked = 0
    for name in names:
        if "_Packages" not in name or name.endswith("_InRelease"):
            continue
        if not name.endswith("_Packages"):
            return fail(f"{name} is a compressed or unexpected index")
        prefix = max((p for p in tables if name.startswith(p)), key=len, default=None)
        if prefix is None:
            return fail(f"{name} has no signed InRelease")
        relpath = decode_list_name(name[len(prefix) :])
        if relpath not in tables[prefix]:
            return fail(f"{name} is not listed in its signed InRelease")
        size, digest = tables[prefix][relpath]
        with open(os.path.join(lists, name), "rb") as handle:
            data = handle.read()
        if len(data) != size or hashlib.sha256(data).hexdigest() != digest:
            return fail(f"{name} does not match its signed InRelease")
        checked += 1
    if checked == 0:
        return fail("no Packages file to check")
    print(f"verify-saved-apt-lists: {len(tables)} signed InRelease and {checked} Packages files verified")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
