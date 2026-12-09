#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Guard how the update path treats a busy pmux server.

A server that is busy, such as one taking many panes back after a live
update, does not accept or answer in time. Depending on the system and the
call that shows as `WouldBlock` (EAGAIN: a full listen queue, or an expired
socket timeout) or as `TimedOut`, and a call cut short by a signal shows as
`Interrupted`. Code that matches one of the first two must match the other,
and handle `Interrupted` with them, so a busy server is never taken for a
failed one on one system only. A busy error is matched by its kind, never by
its number (`EAGAIN` is 35 on macOS and 11 on Linux).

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
    # The app's side of Update and Restart: it reads the sessions through
    # `pmux` before it asks, and again before it restarts the server.
    "crates/prismattyc-host/src/update_flow.rs",
    "crates/prismattyc-host/src/safe_restart.rs",
    "crates/prismattyc-host/src/update_check.rs",
]

KINDS = ("WouldBlock", "TimedOut")
KIND = re.compile(r"ErrorKind::(WouldBlock|TimedOut)\b")
# Building an error of that kind is not a match on it.
BUILT = re.compile(r"(Error::(from|new)\(\s*(std::)?(io::)?ErrorKind::\w+|Err\(\s*(std::)?(io::)?ErrorKind::\w+\))")
WINDOW = 3
# `Interrupted` is often its own arm a few lines above the busy one.
INTERRUPTED_WINDOW = 6
# A busy error matched by its number rather than its kind.
RAW = re.compile(r"libc::(EAGAIN|EWOULDBLOCK|EINTR|ETIMEDOUT)\b|raw_os_error\(\)\s*==\s*Some\(\s*\d")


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
            if reasoned(lines, number):
                continue
            kind = found.group(1)
            other = KINDS[1] if kind == KINDS[0] else KINDS[0]
            if "ErrorKind::" + other not in near(lines, number, WINDOW):
                out.append(
                    f"{path}:{number + 1}: matches {kind} without {other}; a busy server shows as either. "
                    f"Match both, or say why not with a `busy-io:` comment"
                )
            elif "ErrorKind::Interrupted" not in near(lines, number, INTERRUPTED_WINDOW):
                out.append(
                    f"{path}:{number + 1}: matches {kind} without Interrupted; a signal during a wait on a "
                    f"busy server must not end it. Handle Interrupted too, or say why not with a `busy-io:` comment"
                )
        if RAW.search(line) and "from_raw_os_error" not in line and not reasoned(lines, number):
            out.append(
                f"{path}:{number + 1}: matches a busy error by its number; the numbers differ between "
                f"systems. Match the ErrorKind, or say why not with a `busy-io:` comment"
            )
    return out


def near(lines, number, window):
    start, end = max(0, number - window), min(len(lines), number + window + 1)
    return "\n".join(lines[start:end])


def reasoned(lines, number):
    return "busy-io:" in lines[number] or (number > 0 and "busy-io:" in lines[number - 1])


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
