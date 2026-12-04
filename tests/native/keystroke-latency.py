#!/usr/bin/env python3
"""Measure keystroke-to-echo latency through a real pmux attach.

A private pmuxd runs `cat` in one pane. `pmux attach` runs in a pseudo-terminal
this script owns. Each sample types one character into the attach and times how
long its echo takes to come back through the server and the attach: the path a
key takes in a terminal. Prints the median, p95 and max in milliseconds as JSON.

    python3 tests/native/keystroke-latency.py --bins target/release --keys 300

Compare two builds by running it once per `--bins`, alternating, on a quiet
machine. macOS and Linux only.
"""

import argparse
import fcntl
import json
import os
from pathlib import Path
import select
import signal
import statistics
import struct
import subprocess
import tempfile
import termios
import time


def wait_for(check, what, timeout=20):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            if check():
                return
        except (OSError, ValueError, subprocess.SubprocessError):
            pass
        time.sleep(0.05)
    raise AssertionError("timed out: " + what)


def read_until(fd, needle, timeout):
    """Read from `fd` until `needle` appears; return the elapsed seconds."""
    seen = bytearray()
    start = time.perf_counter()
    deadline = start + timeout
    while needle not in seen:
        remaining = deadline - time.perf_counter()
        if remaining <= 0 or not select.select([fd], [], [], remaining)[0]:
            raise AssertionError(f"no echo of {needle!r}: {bytes(seen[-200:])!r}")
        data = os.read(fd, 65536)
        if not data:
            raise AssertionError("the attach closed")
        seen.extend(data)
    return time.perf_counter() - start


def drain_quiet(fd, quiet=0.02, limit=2.0):
    """Read and discard output until none arrives for `quiet` seconds."""
    deadline = time.monotonic() + limit
    while time.monotonic() < deadline and select.select([fd], [], [], quiet)[0]:
        if not os.read(fd, 65536):
            return


def measure(bins, keys, warmup):
    with tempfile.TemporaryDirectory(prefix="pkeys-", dir="/tmp") as directory:
        root = Path(directory).resolve()
        runtime = root / "run"
        runtime.mkdir()
        for name in ("home", "data", "config/prismattyc"):
            (root / name).mkdir(parents=True)
        (root / "config/prismattyc/config.toml").write_text("automatic_update_checks = false\n")
        socket = runtime / "pmux.sock"
        env = {"PATH": f"{bins}:/usr/bin:/bin", "SHELL": "/bin/sh", "HOME": str(root / "home"),
               "XDG_DATA_HOME": str(root / "data"), "XDG_CONFIG_HOME": str(root / "config"),
               "XDG_RUNTIME_DIR": str(runtime), "PMUX_SOCKET": str(socket), "TERM": "xterm-256color",
               "PRISMATTYC_NO_LOGIN_SERVICE": "1", "PRISMATTYC_NO_AGENT_SKILLS": "1",
               "PRISMATTYC_DEFAULT_SPACE": "0"}
        children = []

        def cli(*args):
            result = subprocess.run([str(bins / "pmux"), "--socket", str(socket), *args], env=env,
                                    cwd=root, capture_output=True, text=True, timeout=20)
            if result.returncode != 0:
                raise subprocess.CalledProcessError(result.returncode, args, result.stdout, result.stderr)
            return result.stdout

        try:
            server = subprocess.Popen([str(bins / "pmuxd"), "--socket", str(socket)], env=env, cwd=root,
                                      stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                      stderr=subprocess.DEVNULL, start_new_session=True)
            children.append(server)
            wait_for(socket.exists, "the server socket")
            try:
                cli("new", "--no-attach", "keys", "--", "/bin/cat")
            except subprocess.CalledProcessError as error:
                raise AssertionError(f"pmux new failed: {error.stderr}") from None
            master, slave = os.openpty()
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
            attach = subprocess.Popen([str(bins / "pmux"), "--socket", str(socket), "attach", "keys"],
                                      env=env, cwd=root, stdin=slave, stdout=slave, stderr=slave,
                                      start_new_session=True)
            children.append(attach)
            os.close(slave)
            os.write(master, b"ready\r")
            read_until(master, b"ready", 15)
            samples = []
            alphabet = b"abcdefghijklmnopqrstuvwxyz"
            for index in range(warmup + keys):
                key = alphabet[index % len(alphabet):index % len(alphabet) + 1]
                # Let the previous echo and its line feed finish painting, so
                # the only new output is this key's echo.
                drain_quiet(master)
                start = time.perf_counter()
                os.write(master, key)
                read_until(master, key, 5)
                elapsed = time.perf_counter() - start
                if index >= warmup:
                    samples.append(elapsed * 1000)
                os.write(master, b"\r")
            os.write(master, b"\x1cd")
            attach.wait(timeout=10)
            os.close(master)
            return samples
        finally:
            for child in reversed(children):
                if child.poll() is None:
                    os.killpg(child.pid, signal.SIGKILL)
                    child.wait(timeout=5)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--bins", type=Path, required=True)
    parser.add_argument("--keys", type=int, default=300)
    parser.add_argument("--warmup", type=int, default=30)
    args = parser.parse_args()
    samples = sorted(measure(args.bins.resolve(), args.keys, args.warmup))
    print(json.dumps({"bins": str(args.bins), "keys": len(samples),
                      "median_ms": round(statistics.median(samples), 3),
                      "p95_ms": round(samples[int(len(samples) * 0.95) - 1], 3),
                      "max_ms": round(samples[-1], 3)}))


if __name__ == "__main__":
    main()
