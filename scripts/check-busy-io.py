#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Guard how the update path treats a busy pmux server.

A server that is busy, such as one taking many panes back after a live
update, does not accept or answer in time. Depending on the system and the
call that shows as `WouldBlock` (EAGAIN: a full listen queue, or an expired
socket timeout) or as `TimedOut`. Code that matches one of the two must
match the other, so a busy server is never taken for a failed one on one
system only.

A match that is about something else (a lock attempt, a non-blocking read)
says so with a `busy-io:` comment and a reason on the same line or the line
above.
"""

import re
import sys
from pathlib import Path

# The files a live update and its rollback go through, and the client
# every command uses.
UPDATE_PATH = [
    "crates/prismattyc-mux/src/bin/pmux.rs",
    "crates/prismattyc-mux/src/bin/pmux/lifecycle.rs",
    "crates/prismattyc-mux/src/standby.rs",
    "crates/prismattyc-mux/src/handoff.rs",
    "crates/prismattyc-mux/src/update_record.rs",
    "crates/prismattyc-mux/src/local_socket.rs",
]

KINDS = ("WouldBlock", "TimedOut")
KIND = re.compile(r"ErrorKind::(WouldBlock|TimedOut)\b")
# Building an error of that kind is not a match on it.
BUILT = re.compile(r"(Error::(from|new)\(\s*(std::)?(io::)?ErrorKind::\w+|Err\(\s*(std::)?(io::)?ErrorKind::\w+\))")
WINDOW = 3


def code_lines(text):
    """The file's lines, with each `#[cfg(test)]` module blanked out."""
    lines = text.splitlines()
    number = 0
    while number < len(lines):
        if (
            re.match(r"\s*#\[cfg\((all\()?test\b", lines[number])
            and number + 1 < len(lines)
            and re.match(r"\s*mod \w+ \{", lines[number + 1])
        ):
            depth = 0
            for inner in range(number + 1, len(lines)):
                depth += lines[inner].count("{") - lines[inner].count("}")
                lines[inner] = ""
                if depth == 0:
                    break
            number = inner
        number += 1
    return lines


def findings(path, text):
    lines = code_lines(text)
    out = []
    for number, line in enumerate(lines):
        if line.lstrip().startswith("//"):
            continue
        for found in KIND.finditer(line):
            before = line[: found.start()]
            if re.fullmatch(r"\s*(std::)?(io::)?", before) and number > 0:
                before = lines[number - 1].rstrip() + before.strip()
            if BUILT.search(before[-60:] + found.group(0) + line[found.end() : found.end() + 1]):
                continue
            kind = found.group(1)
            other = KINDS[1] if kind == KINDS[0] else KINDS[0]
            start, end = max(0, number - WINDOW), min(len(lines), number + WINDOW + 1)
            near = "\n".join(lines[start:end])
            if "ErrorKind::" + other in near:
                continue
            if "busy-io:" in line or (number > 0 and "busy-io:" in lines[number - 1]):
                continue
            out.append(
                f"{path}:{number + 1}: matches {kind} without {other}; a busy server shows as either. "
                f"Match both, or say why not with a `busy-io:` comment"
            )
    return out


def main(root):
    problems = []
    for name in UPDATE_PATH:
        path = Path(root) / name
        problems.extend(findings(name, path.read_text()))
    for problem in problems:
        print(problem)
    if problems:
        return 1
    print(f"busy io ok: {len(UPDATE_PATH)} update-path files")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1] if len(sys.argv) > 1 else "."))
