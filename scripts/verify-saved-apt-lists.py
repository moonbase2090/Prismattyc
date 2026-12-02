#!/usr/bin/env python3
"""Check a restored apt package directory against signed repository metadata.

CI restores DEB_DIR (saved .deb files, with the package lists in DEB_DIR/lists)
from a cache before a privileged install. This checks offline that each
InRelease file carries a valid signature from a key the system already trusts,
that each saved Packages file has the size and SHA-256 that signed InRelease
lists for it, and that every saved .deb has the size and SHA-256 that one of
those Packages files lists for that package. apt does not check packages that
are already in its archive directory, so this is the only check they get.
Anything it cannot prove makes the check fail, and the caller then discards the
saved packages and downloads fresh ones that apt authenticates.

Trusted keys are the ones apt uses: /etc/apt/trusted.gpg, trusted.gpg.d and the
Signed-By keyring of each configured source (--apt-dir changes /etc/apt;
--keyring replaces the whole set).

Usage: verify-saved-apt-lists.py DEB_DIR [--apt-dir DIR] [--keyring FILE ...]
Exit status: 0 verified, 1 not verified, 2 usage.
"""
import glob
import hashlib
import os
import re
import subprocess
import sys
import tempfile

SIGNED_BY = re.compile(r"[Ss]igned-[Bb]y\s*[:=]\s*([^\s\]]+)")


def apt_keyrings(apt_dir):
    """The binary keyrings apt itself would use: the trusted keyrings and every
    Signed-By file named by a configured source."""
    found = [os.path.join(apt_dir, "trusted.gpg")]
    for pattern in ("trusted.gpg.d/*.gpg", "trusted.gpg.d/*.pgp"):
        found += sorted(glob.glob(os.path.join(apt_dir, pattern)))
    sources = [os.path.join(apt_dir, "sources.list")]
    for pattern in ("sources.list.d/*.list", "sources.list.d/*.sources"):
        sources += sorted(glob.glob(os.path.join(apt_dir, pattern)))
    for source in sources:
        try:
            with open(source, encoding="utf-8", errors="replace") as handle:
                text = handle.read()
        except OSError:
            continue
        for path in SIGNED_BY.findall(text):
            if os.path.isabs(path) and path.endswith((".gpg", ".pgp")):
                found.append(path)
    return [k for k in dict.fromkeys(found) if os.path.isfile(k)]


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


def package_files(text):
    """Yield (cached file name, (size, sha256)) for each package in a Packages file."""
    for stanza in text.split("\n\n"):
        fields = {}
        for line in stanza.splitlines():
            if line[:1] not in (" ", "\t") and ": " in line:
                key, _, value = line.partition(": ")
                fields[key] = value.strip()
        needed = ("Package", "Version", "Architecture", "Size", "SHA256")
        if all(k in fields for k in needed) and fields["Size"].isdigit():
            version = fields["Version"].replace(":", "%3a")
            entry = (int(fields["Size"]), fields["SHA256"])
            arches = {fields["Architecture"]}
            # The file name may carry a variant label the Architecture field
            # lacks (amd64v3 on newer Ubuntu), so take it from Filename too.
            filename = fields.get("Filename", "").rsplit("/", 1)[-1]
            if filename.endswith(".deb") and "_" in filename:
                arches.add(filename[: -len(".deb")].rsplit("_", 1)[1])
            for arch in sorted(arches):
                yield f"{fields['Package']}_{version}_{arch}.deb", entry


def decode_list_name(name):
    """apt writes '/' as '_' and '_' as '%5f' in list file names."""
    return name.replace("_", "/").replace("%5f", "_")


def main(argv):
    args = argv[1:]
    keyrings = []
    apt_dir = "/etc/apt"
    if "--apt-dir" in args:
        i = args.index("--apt-dir")
        if i + 1 >= len(args):
            return 2
        apt_dir = args[i + 1]
        del args[i : i + 2]
    while "--keyring" in args:
        i = args.index("--keyring")
        if i + 1 >= len(args):
            return 2
        keyrings.append(args[i + 1])
        del args[i : i + 2]
    if len(args) != 1:
        print(__doc__, file=sys.stderr)
        return 2
    deb_dir = args[0]
    lists = os.path.join(deb_dir, "lists")
    if not keyrings:
        keyrings = apt_keyrings(apt_dir)
    if not keyrings:
        return fail("no trusted keyring found")
    if not os.path.isdir(lists):
        return fail(f"{lists} is not a directory")

    names = sorted(n for n in os.listdir(lists) if os.path.isfile(os.path.join(lists, n)))
    signed_tables = {}
    prefixes = set()
    bad = {}
    for name in names:
        if name.endswith("_InRelease"):
            prefix = name[: -len("InRelease")]
            prefixes.add(prefix)
            text = signed_text(os.path.join(lists, name), keyrings)
            if text is None:
                bad[prefix] = f"{name} has no valid signature from a trusted key"
            else:
                signed_tables[prefix] = sha256_table(text)

    checked = {}
    orphans = []
    expected = {}
    for name in names:
        if "_Packages" not in name or name.endswith("_InRelease"):
            continue
        prefix = max((p for p in prefixes if name.startswith(p)), key=len, default=None)
        if prefix is None:
            orphans.append(name)
            continue
        if prefix in bad:
            continue
        if not name.endswith("_Packages"):
            bad[prefix] = f"{name} is a compressed or unexpected index"
            continue
        relpath = decode_list_name(name[len(prefix) :])
        entry = signed_tables[prefix].get(relpath)
        with open(os.path.join(lists, name), "rb") as handle:
            data = handle.read()
        if entry is None:
            bad[prefix] = f"{name} is not listed in its signed InRelease"
        elif len(data) != entry[0] or hashlib.sha256(data).hexdigest() != entry[1]:
            bad[prefix] = f"{name} does not match its signed InRelease"
        else:
            checked.setdefault(prefix, []).append((name, data))

    # A repository whose lists cannot be proved is dropped, not trusted: its
    # files are removed so apt cannot read them, and none of its packages can
    # pass the package check below. Repositories that verify are kept.
    for name in orphans:
        os.remove(os.path.join(lists, name))
        print(f"verify-saved-apt-lists: dropped {name}: no InRelease for it")
    for prefix, reason in sorted(bad.items()):
        for name in names:
            if name.startswith(prefix) and os.path.exists(os.path.join(lists, name)):
                os.remove(os.path.join(lists, name))
        print(f"verify-saved-apt-lists: dropped the lists for {prefix.rstrip('_')}: {reason}")
    good = {p: files for p, files in checked.items() if p not in bad}
    if not good:
        return fail("no repository's lists could be verified")
    for files in good.values():
        for name, data in files:
            for filename, entry in package_files(data.decode("utf-8", errors="replace")):
                expected.setdefault(filename, set()).add(entry)

    debs = sorted(n for n in os.listdir(deb_dir) if n.endswith(".deb") and os.path.isfile(os.path.join(deb_dir, n)))
    for name in debs:
        with open(os.path.join(deb_dir, name), "rb") as handle:
            data = handle.read()
        if (len(data), hashlib.sha256(data).hexdigest()) not in expected.get(name, ()):
            return fail(f"{name} does not match any signed Packages entry")
    count = sum(len(f) for f in good.values())
    print(
        f"verify-saved-apt-lists: {len(good)} repositories, {count} Packages files "
        f"and {len(debs)} packages verified"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
