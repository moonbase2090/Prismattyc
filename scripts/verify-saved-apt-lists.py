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

Each repository's lists are checked against its own configured source: the
InRelease must be signed by a key in that source's Signed-By keyring (or, for a
source that names none, in apt's trusted keyrings), and lists that match no
configured source are dropped. --apt-dir changes /etc/apt.

Usage: verify-saved-apt-lists.py DEB_DIR [--apt-dir DIR]
Exit status: 0 verified, 1 not verified, 2 usage.
"""
import glob
import hashlib
import os
import re
import subprocess
import sys
import tempfile

URI_SCHEME = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*:(//)?")


APT_QUOTED = set('\\|{}[]<>"^~_=!@#$%^&*')


def quote_for_list_name(text):
    """apt's file-name quoting for lists: '/' becomes '_', other odd bytes %xx."""
    out = []
    for ch in text:
        if ch == "/":
            out.append("_")
        elif ch in APT_QUOTED or not (0x20 < ord(ch) < 0x7F):
            out.append("%%%02x" % ord(ch))
        else:
            out.append(ch)
    return "".join(out)


def list_prefix(uri, suite):
    """The file-name prefix apt gives the lists of one source URI and suite."""
    body = URI_SCHEME.sub("", uri).rstrip("/")
    return f"{quote_for_list_name(body)}_dists_{quote_for_list_name(suite)}_"


def mirror_uris(uri, apt_dir):
    """Expand mirror+file:LIST to the mirrors the list names; others stay as is."""
    if not uri.startswith("mirror+file:"):
        return [uri]
    path = uri[len("mirror+file:") :]
    uris = []
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            for line in handle:
                fields = line.split()
                if fields and not fields[0].startswith("#"):
                    uris.append(fields[0])
    except OSError:
        pass
    return uris


def trusted_keyrings(apt_dir):
    found = [os.path.join(apt_dir, "trusted.gpg")]
    for pattern in ("trusted.gpg.d/*.gpg", "trusted.gpg.d/*.pgp"):
        found += sorted(glob.glob(os.path.join(apt_dir, pattern)))
    return [k for k in found if os.path.isfile(k)]


def source_keyrings(signed_by, apt_dir):
    """Keyrings that may sign one source: its Signed-By files, or apt's trusted
    keyrings when it names none. Anything this check cannot honour exactly (a
    fingerprint, an inline key, a continuation line, a missing or armored file,
    a list mixing those with files) gives no keyring, so the source's lists are
    dropped rather than trusted more widely than apt would."""
    if signed_by is None:
        return trusted_keyrings(apt_dir)
    if not signed_by.strip() or "\n" in signed_by:
        return []
    paths = [v.strip() for v in signed_by.split(",")]
    for v in paths:
        if not (v and os.path.isabs(v) and v.endswith((".gpg", ".pgp")) and os.path.isfile(v)):
            return []
    return paths


def deb822_entries(text):
    for stanza in re.split(r"\n\s*\n", text):
        fields = {}
        current = None
        for line in stanza.splitlines():
            if line[:1] == "#":
                continue
            if line[:1] in (" ", "\t"):
                if current is not None:
                    fields[current] += "\n" + line.strip()
            elif ":" in line:
                key, _, value = line.partition(":")
                current = key.strip().lower()
                if current in fields:
                    # A repeated field: apt's reading is not ours to guess.
                    fields[current] += "\n" + value.strip()
                else:
                    fields[current] = value.strip()
        if "deb" not in fields.get("types", "").split() or fields.get("enabled", "yes").lower() == "no":
            continue
        for uri in fields.get("uris", "").split():
            for suite in fields.get("suites", "").split():
                yield uri, suite, fields.get("signed-by")


ONE_LINE = re.compile(r"^\s*deb\s+(?:\[([^\]]*)\]\s+)?(\S+)\s+(\S+)")


def one_line_entries(text):
    for line in text.splitlines():
        match = ONE_LINE.match(line)
        if match:
            options = {}
            for o in (match.group(1) or "").split():
                key, _, value = o.partition("=")
                options.setdefault(key, []).append(value)
            odd = [k for k in options if k.startswith("signed-by") and k != "signed-by"]
            signed_by = options.get("signed-by")
            if odd or (signed_by is not None and len(signed_by) != 1):
                signed_by = ["\n"]
            yield match.group(2), match.group(3), (signed_by[0] if signed_by else None)


def apt_sources(apt_dir):
    """Map list-file prefix -> keyrings of the configured sources that use it."""
    sources = {}
    conflicts = set()
    files = [(os.path.join(apt_dir, "sources.list"), one_line_entries)]
    files += [(f, one_line_entries) for f in sorted(glob.glob(os.path.join(apt_dir, "sources.list.d/*.list")))]
    files += [(f, deb822_entries) for f in sorted(glob.glob(os.path.join(apt_dir, "sources.list.d/*.sources")))]
    for path, parse in files:
        try:
            with open(path, encoding="utf-8", errors="replace") as handle:
                text = handle.read()
        except OSError:
            continue
        for uri, suite, signed_by in parse(text):
            if suite.endswith("/"):
                continue
            keyrings = source_keyrings(signed_by, apt_dir)
            # apt names the lists after the mirror list file itself (seen on the
            # runner image) or after a mirror it names; accept both.
            for real in [uri] + mirror_uris(uri, apt_dir):
                prefix = list_prefix(real, suite)
                if prefix in sources and sorted(sources[prefix]) != sorted(keyrings):
                    # Two definitions that disagree about who may sign: trust none.
                    sources[prefix] = []
                    conflicts.add(prefix)
                elif prefix not in conflicts:
                    sources[prefix] = list(keyrings)
    return sources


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


def fail(message):
    print(f"verify-saved-apt-lists: not verified: {message}", file=sys.stderr)
    return 1


def main(argv):
    args = argv[1:]
    apt_dir = "/etc/apt"
    if "--apt-dir" in args:
        i = args.index("--apt-dir")
        if i + 1 >= len(args):
            return 2
        apt_dir = args[i + 1]
        del args[i : i + 2]
    if len(args) != 1:
        print(__doc__, file=sys.stderr)
        return 2
    deb_dir = args[0]
    lists = os.path.join(deb_dir, "lists")
    configured = apt_sources(apt_dir)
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
            keyrings = configured.get(prefix)
            if keyrings is None:
                bad[prefix] = f"{name} matches no configured apt source"
                continue
            text = signed_text(os.path.join(lists, name), keyrings) if keyrings else None
            if text is None:
                bad[prefix] = f"{name} has no valid signature from a key of its own source"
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
        entries = expected.get(name, set())
        if len(entries) > 1:
            return fail(f"{name} is listed with different digests by different repositories")
        if (len(data), hashlib.sha256(data).hexdigest()) not in entries:
            return fail(f"{name} does not match any signed Packages entry")
    count = sum(len(f) for f in good.values())
    print(
        f"verify-saved-apt-lists: {len(good)} repositories, {count} Packages files "
        f"and {len(debs)} packages verified"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
