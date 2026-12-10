#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Exercise the busy-server lint on small Rust fixtures."""
import importlib.util
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("busy_io", ROOT / "scripts/check-busy-io.py")
lint = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lint)


def flagged(source):
    return lint.findings("fixture.rs", source)


def main():
    # One kind alone is flagged, either way round.
    assert len(flagged("match e.kind() { io::ErrorKind::WouldBlock => retry(), _ => fail() }\n")) == 1
    assert len(flagged("if e.kind() == io::ErrorKind::TimedOut { retry() }\n")) == 1
    # Both kinds with Interrupted pass, on one line or a few lines apart.
    assert flagged(
        "matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted)\n"
    ) == []
    assert flagged(
        "matches!(\n    e.kind(),\n    io::ErrorKind::TimedOut\n        | io::ErrorKind::WouldBlock\n"
        "        | io::ErrorKind::Interrupted\n)\n"
    ) == []
    # Interrupted as its own arm a few lines above also passes.
    assert flagged(
        "match r {\n    Ok(n) => n,\n    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,\n"
        "    Err(e)\n        if matches!(\n            e.kind(),\n"
        "            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock\n        ) => wait(),\n}\n"
    ) == []
    # Both busy kinds without Interrupted are flagged: a signal would end the wait.
    found = flagged("matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)\n")
    assert len(found) == 2 and all("without Interrupted" in f for f in found), found
    # A busy error matched by its number is flagged; building one is not.
    assert len(flagged("if e.raw_os_error() == Some(libc::EAGAIN) { retry() }\n")) == 1
    assert len(flagged("if e.raw_os_error() == Some(35) { retry() }\n")) == 1
    assert flagged("return Err(io::Error::from_raw_os_error(libc::EAGAIN));\n") == []
    assert flagged("let gone = e.raw_os_error() == Some(libc::ESRCH);\n") == []
    assert flagged("// busy-io: a pipe, not the server\nif e.raw_os_error() == Some(libc::EINTR) {}\n") == []
    # Building an error of one kind is not a match on it.
    assert flagged('Err(io::Error::new(io::ErrorKind::TimedOut, "late"))\n') == []
    assert flagged('return Err(std::io::Error::new(\n    std::io::ErrorKind::TimedOut,\n    "late",\n));\n') == []
    assert flagged("let e = io::Error::from(io::ErrorKind::WouldBlock);\n") == []
    # A stated reason allows one kind, on the line or the line above.
    assert flagged("// busy-io: a lock, not the server\nErr(e) if e.kind() == io::ErrorKind::WouldBlock => {}\n") == []
    assert flagged("Err(e) if e.kind() == io::ErrorKind::WouldBlock => {} // busy-io: a lock\n") == []
    # Test modules are skipped, and code after one is still checked.
    source = (
        "#[cfg(test)]\nmod tests {\n    fn t() { assert_eq!(k, io::ErrorKind::TimedOut); }\n}\n"
        "fn later(e: io::Error) -> bool { e.kind() == io::ErrorKind::WouldBlock }\n"
    )
    found = flagged(source)
    assert len(found) == 1 and "fixture.rs:5:" in found[0], found
    # The update path itself is clean.
    assert lint.main(ROOT) == 0
    print("busy io lint tests ok")


if __name__ == "__main__":
    main()
