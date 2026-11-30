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


def produce(path):
    with socket.socket(socket.AF_UNIX) as peer:
        peer.connect(path)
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


def trial(bins, mode, samples):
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
                   PRISMATTYC_E2E_WINDOW_CELLS="80x24", PRISMATTYC_CONFIG=str(cfg), PRISMATTYC_NO_AGENT_SKILLS="1")
        server = stack.enter_context(socket.socket(socket.AF_UNIX))
        channel = str(root / "producer.sock")
        server.bind(channel)
        server.listen(1)
        server.settimeout(45)
        daemon_log = stack.enter_context((root/"daemon.log").open("w"))
        daemon = subprocess.Popen([bins/"pmuxd", "--socket", env["PMUX_SOCKET"], "--",
                                   sys.executable, Path(__file__).resolve(), "--produce", channel],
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
        def frame(after_update, warming=False):
            nonlocal adapter
            deadline = time.monotonic() + 45
            while time.monotonic() < deadline:
                try:
                    line = logs.get(timeout=max(.001, deadline - time.monotonic()))
                except queue.Empty:
                    break
                if line is None:
                    break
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
                if not after_update:
                    return f
                if f["full_repaint_reason"] != "-":
                    if warming:
                        return f
                    continue
                if mode == "gpu" and int(f["gpu_rows"]) != 1:
                    continue
                if mode == "cpu" and int(f["cpu_rows"]) != 1:
                    continue
                return f
            raise RuntimeError(f"missing {mode} presented frame: {history[-8:]}")
        first = frame(False)
        full_chrome_bytes = int(first["write_bytes"]) if mode == "gpu" else None
        times = []
        uploads = []
        warm_frames = 0
        warm_deadline = time.monotonic() + 45
        i = 0
        while len(times) < samples:
            warming = warm_frames < 3
            if warming and time.monotonic() >= warm_deadline:
                raise RuntimeError(f"{mode} never reached steady partial repaint: {history[-8:]}")
            peer.sendall(b"A" if i % 2 == 0 else b"B")
            i += 1
            if peer.recv(1) != b"!":
                raise RuntimeError("terminal producer exited")
            f = frame(True, warming)
            if warming:
                warm_frames = warm_frames + 1 if f["full_repaint_reason"] == "-" else 0
            else:
                times.append(sum(int(f[k].removesuffix("us")) for k in ("raster", "present")))
                uploads.append(int(f["write_bytes"]))
        if mode == "gpu" and not adapter:
            raise RuntimeError("renderer did not identify its GPU adapter")
        if mode == "gpu" and max(uploads) >= full_chrome_bytes:
            raise RuntimeError(f"one-row update uploaded a full chrome surface ({max(uploads)} bytes)")
        return dict(renderer=mode, backend=f["present_backend"], adapter=adapter,
                    samples=len(times), median_us=statistics.median(times),
                    max_write_bytes=max(uploads), full_chrome_bytes=full_chrome_bytes)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bins", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--samples", type=int, default=20)
    args = parser.parse_args()
    for i in range(args.rounds):
        for mode in ("cpu", "gpu") if i % 2 == 0 else ("gpu", "cpu"):
            print(json.dumps(trial(args.bins.resolve(), mode, args.samples)), flush=True)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--produce"]:
        produce(sys.argv[2])
    else:
        main()
