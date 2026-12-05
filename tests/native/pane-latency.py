#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Measure one changed terminal row through the real host's present call."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import queue
import re
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time


def produce(path, key_events=False):
    with socket.socket(socket.AF_UNIX) as peer:
        peer.connect(path)
        if key_events:
            import tty
            tty.setraw(0)
            while char := os.read(0, 1):
                os.write(1, char)
                peer.sendall(char)
            return
        os.write(1, b"\x1b[?25l\x1b[2J" + b"\r\n".join([b"abcdefgh" * 8] * 16))
        while char := peer.recv(1):
            os.write(1, b"\x1b[8;12H" + char)
            peer.sendall(b"!")


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


def count_key_presents(host, peer, logs, mode, adapter, samples):
    """Mirror the guest key drive: count every present for 250 ms after each echo."""
    window = subprocess.check_output(
        ["xdotool", "search", "--onlyvisible", "--pid", str(host.pid)], text=True
    ).splitlines()[-1]
    subprocess.run(["xdotool", "windowfocus", "--sync", window], check=True)

    def collect(seconds):
        records = []
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            try:
                line = logs.get(timeout=max(.001, deadline - time.monotonic()))
            except queue.Empty:
                break
            if line is None:
                raise RuntimeError("host exited during the key drive")
            if "present_backend=" in line:
                records.append(dict(re.findall(r"(\w+)=([^ ]+)", line)))
        return records

    def key(char):
        subprocess.run(["xdotool", "key", "--window", window, char], check=True)
        if peer.recv(1) != char.encode():
            raise RuntimeError(f"terminal did not receive {char!r}")
        return collect(.25)

    key("a")
    idle = collect(2)
    records = []
    for i in range(samples):
        records.extend(key("abcdefgh"[i % 8]))
    rows = "gpu_rows" if mode == "gpu" else "cpu_rows"
    if not records or any((f["present_backend"] == "gpu") != (mode == "gpu") for f in records):
        raise RuntimeError(f"missing requested presenter during {mode} key drive")
    return dict(renderer=mode, adapter=adapter, keys=samples, presents=len(records),
                presents_per_key=len(records) / samples, idle_presents_per_second=len(idle) / 2,
                zero_row_frames=sum(int(f[rows]) == 0 for f in records),
                one_row_frames=sum(int(f[rows]) == 1 for f in records),
                full_frames=sum(f["full_repaint_reason"] != "-" for f in records),
                write_bytes=sum(int(f["write_bytes"]) for f in records))


def trial(bins, mode, samples, key_events=False):
    with tempfile.TemporaryDirectory(prefix="pane-", dir="/tmp") as tmp, ExitStack() as stack:
        root = Path(tmp)
        cfg = root / "config.toml"
        cfg.write_text(f'renderer = "{mode}"\nrender_timer = "log"\ntoasts = "off"\n'
                       'render_timer_log_every_frame = true\nsplash = false\n'
                       'start_at_login = false\nautomatic_update_checks = false\n'
                       'install_agent_skills = false\n')
        env = {k: os.environ[k] for k in ("DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR",
                                         "XAUTHORITY", "LIBGL_ALWAYS_SOFTWARE") if k in os.environ}
        env.update(HOME=tmp, PATH=f"{bins}:/usr/bin:/bin:/usr/sbin:/sbin", SHELL="/bin/sh",
                   XDG_CONFIG_HOME=str(root/"config"), XDG_DATA_HOME=str(root/"data"),
                   XDG_STATE_HOME=str(root/"state"), PMUX_SOCKET=str(root/"mux.sock"),
                   PRISMATTYC_UNSUPERVISED="1", PRISMATTYC_NO_LOGIN_SERVICE="1",
                   PRISMATTYC_E2E_WINDOW_CELLS="80x24", PRISMATTYC_CONFIG=str(cfg), PRISMATTYC_NO_AGENT_SKILLS="1")
        server = stack.enter_context(socket.socket(socket.AF_UNIX))
        channel = str(root / "producer.sock")
        server.bind(channel)
        server.listen(1)
        server.settimeout(45)
        daemon_log = stack.enter_context((root/"daemon.log").open("w"))
        driver_args = ["--produce-keys" if key_events else "--produce", channel]
        daemon = subprocess.Popen([bins/"pmuxd", "--socket", env["PMUX_SOCKET"], "--",
                                   sys.executable, Path(__file__).resolve(), *driver_args],
                                  env=env, stdout=daemon_log, stderr=daemon_log)
        stack.callback(stop, daemon)
        peer = stack.enter_context(server.accept()[0])
        peer.settimeout(15)
        host = subprocess.Popen([bins/"prismattyc-host", "--no-splash", "--attach-session", "1"],
                                env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                text=True, errors="replace")
        stack.callback(stop, host)
        logs = queue.Queue()
        def read():
            for line in host.stdout:
                logs.put(line.rstrip())
            logs.put(None)
        threading.Thread(target=read, daemon=True).start()
        adapter = None
        history = []
        row_counter = "gpu_rows" if mode == "gpu" else "cpu_rows"
        def frame(after_update):
            nonlocal adapter
            # A resize can consume an update before the attached grid settles.
            # Keep driving distinct changes, and report updates with no paint.
            deadline = time.monotonic() + (2 if after_update else 45)
            while time.monotonic() < deadline:
                try:
                    line = logs.get(timeout=max(.001, deadline - time.monotonic()))
                except queue.Empty:
                    break
                if line is None:
                    raise RuntimeError(f"{mode} host exited: {history[-8:]}")
                if mode == "gpu" and "GPU init failed" in line:
                    raise RuntimeError(f"gpu-fallback {line}")
                if "render-status" not in line:
                    history.append(line)
                if os.getenv("PANE_BENCH_TRACE") and "present_backend=" in line:
                    print(line, file=sys.stderr, flush=True)
                if "GPU panes " in line:
                    adapter = line.split("GPU panes ", 1)[1].split(" in ", 1)[0]
                if "present_backend=" not in line:
                    continue
                f = dict(re.findall(r"(\w+)=([^ ]+)", line))
                backend = f["present_backend"]
                if (mode == "gpu") != (backend == "gpu"):
                    raise RuntimeError(f"requested {mode}, observed {backend}: {history[-8:]}")
                if not after_update or f["full_repaint_reason"] != "-" or int(f[row_counter]) > 0:
                    return f
            if after_update:
                return None
            raise RuntimeError(f"missing {mode} presented frame: {history[-8:]}")
        try:
            first = frame(False)
        except RuntimeError as error:
            if mode == "gpu" and str(error).startswith("gpu-fallback"):
                return {"renderer": "gpu", "fallback": "cpu", "reason": str(error)}
            raise
        if key_events:
            return count_key_presents(host, peer, logs, mode, adapter, samples)
        full_chrome_bytes = int(first["write_bytes"]) if mode == "gpu" else None
        times = []
        uploads = []
        reused = 0
        warm_frames = 0
        other_paints = 0
        no_paint = 0
        i = 0
        while len(times) < samples:
            if i >= 2 * samples + 12:
                raise RuntimeError(f"{mode} did not sustain one-row paints: {history[-8:]}")
            peer.sendall(bytes([ord("a") + i % 8]))
            i += 1
            if peer.recv(1) != b"!":
                raise RuntimeError("terminal producer exited")
            f = frame(True)
            if f is None:
                no_paint += 1
                warm_frames = 0
                continue
            if f["full_repaint_reason"] != "-" or int(f[row_counter]) != 1:
                other_paints += 1
                warm_frames = 0
                continue
            if warm_frames < 3:
                warm_frames += 1
            else:
                times.append(sum(int(f[k].removesuffix("us")) for k in ("raster", "present")))
                size = int(f["write_bytes"])
                uploads.append(size)
                if f["gpu_chrome_reused"] == "true":
                    if size:
                        raise RuntimeError("unchanged chrome was uploaded")
                    reused += 1
        if mode == "gpu" and not adapter:
            raise RuntimeError("renderer did not identify its GPU adapter")
        if mode == "gpu" and reused == 0:
            raise RuntimeError("no terminal-only paint reused the chrome")
        if mode == "gpu" and max(uploads) >= full_chrome_bytes:
            raise RuntimeError(f"one-row update uploaded a full chrome surface ({max(uploads)} bytes)")
        return dict(renderer=mode, backend=f["present_backend"], adapter=adapter,
                    samples=len(times), median_us=statistics.median(times),
                    max_write_bytes=max(uploads), full_chrome_bytes=full_chrome_bytes,
                    other_paints=other_paints, no_paint=no_paint, reused_chrome=reused)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bins", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--samples", type=int, default=20)
    parser.add_argument("--x11-key-census", action="store_true",
                        help="count presents for actual key presses on a private X11 display")
    args = parser.parse_args()
    for i in range(args.rounds):
        for mode in ("cpu", "gpu") if i % 2 == 0 else ("gpu", "cpu"):
            print(json.dumps(trial(args.bins.resolve(), mode, args.samples, args.x11_key_census)), flush=True)


if __name__ == "__main__":
    if sys.argv[1:2] in (["--produce"], ["--produce-keys"]):
        produce(sys.argv[2], sys.argv[1] == "--produce-keys")
    else:
        main()
