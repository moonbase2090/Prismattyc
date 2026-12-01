#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Prove that pmuxd saves its sessions when the system ends it, on Linux, macOS and Windows.

A private daemon (start at login off, started directly, so it writes no
checkpoint) gets a named session. It is then ended the way the OS ends it:
SIGTERM on Linux and macOS (what systemd and launchd send at logout and
shutdown), and WM_ENDSESSION to its hidden window on Windows (what the
session end sends). The daemon must exit cleanly, say it saved, and a
restore must bring the session back.
"""

import argparse
import importlib.util
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time


def wait_for(check, description, timeout=60):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            value = check()
            if value:
                return value
        except (OSError, ValueError, KeyError):
            pass
        time.sleep(0.1)
    raise AssertionError("timed out: " + description)


def private_directory(path):
    if os.name != "nt":
        path.chmod(0o700)
        return
    spec = importlib.util.spec_from_file_location(
        "plugin_proof", Path(__file__).with_name("test-plugin-runtime.py"))
    module = importlib.util.module_from_spec(spec)
    sys.path.insert(0, str(Path(__file__).parent))
    spec.loader.exec_module(module)
    module.private_windows_directory(path)


def end_session_on_windows(pid):
    """Send WM_ENDSESSION to the daemon's hidden session-end window."""
    import ctypes
    from ctypes import wintypes
    user32 = ctypes.WinDLL("user32", use_last_error=True)
    found = []
    enum_proc = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

    def visit(window, _):
        owner = wintypes.DWORD()
        user32.GetWindowThreadProcessId(window, ctypes.byref(owner))
        title = ctypes.create_unicode_buffer(64)
        user32.GetWindowTextW(window, title, 64)
        if owner.value == pid and title.value == "PrismattycSessionEnd":
            found.append(window)
        return True

    wait_for(lambda: user32.EnumWindows(enum_proc(visit), 0) is not None and found,
             "the daemon's session-end window")
    WM_ENDSESSION = 0x0016
    # Sent, not posted: like Windows, wait while the daemon saves.
    user32.SendMessageW(found[0], WM_ENDSESSION, 1, 0)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bins", type=Path, required=True)
    args = parser.parse_args()
    suffix = ".exe" if os.name == "nt" else ""
    bins = args.bins.resolve()
    root = Path(tempfile.mkdtemp(prefix="pmux-end-")).resolve()
    daemon = None
    try:
        private_directory(root)
        socket_path = root / "d.sock"
        (root / "config.toml").write_text("start_at_login = false\n")
        env = {key: value for key, value in os.environ.items()
               if not key.startswith(("HIVE_", "PMUX_", "PRISMATTYC_"))}
        env.update(XDG_DATA_HOME=str(root / "data"), XDG_CONFIG_HOME=str(root / "config"),
                   XDG_RUNTIME_DIR=str(root), PRISMATTYC_CONFIG=str(root / "config.toml"),
                   PRISMATTYC_NO_LOGIN_SERVICE="1", PRISMATTYC_DEFAULT_SPACE="0",
                   PRISMATTYC_DEFAULT_PLUGINS="0", PRISMATTYC_UNSUPERVISED="1")

        def cli(*arguments):
            result = subprocess.run([str(bins / f"pmux{suffix}"), "--socket", str(socket_path), *arguments],
                                    env=env, capture_output=True, text=True, encoding="utf-8", timeout=90)
            assert result.returncode == 0, (arguments, result.stdout, result.stderr)
            return result.stdout

        log = (root / "pmuxd.log").open("w")
        daemon = subprocess.Popen([str(bins / f"pmuxd{suffix}"), "--socket", str(socket_path)],
                                  env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT)
        log.close()
        wait_for(lambda: "session default" in cli("ls"), "the daemon answers")
        program = ["cmd.exe", "/d", "/c", "pause > nul"] if os.name == "nt" else ["/bin/sh", "-c", "exec sleep 600"]
        cli("new", "--no-attach", "kept", "--", *program)
        workspaces = root / "data" / "prismattyc" / "workspaces"
        assert not list(workspaces.glob("*/workspace.json")), "nothing is saved before the notice"

        if os.name == "nt":
            how = "WM_ENDSESSION"
            end_session_on_windows(daemon.pid)
        else:
            how = "SIGTERM"
            os.kill(daemon.pid, signal.SIGTERM)
        status = daemon.wait(timeout=30)
        said = (root / "pmuxd.log").read_text(errors="replace")
        assert status == 0, (status, said[-2000:])
        assert "saved 2 sessions before stopping" in said, said[-2000:]
        saved = json.loads(next(workspaces.glob("*/workspace.json")).read_text())
        names = [session["name"] for session in saved["sessions"]]
        assert "kept" in names, names
        cli("up", "--restore-workspace")
        assert "session kept" in cli("ls"), "the saved session came back"
        cli("stop")
        print(json.dumps({"os": sys.platform, "ended_by": how, "exit": status, "saved": names,
                          "restored": True, "result": "PASS"}))
    finally:
        if daemon and daemon.poll() is None:
            daemon.kill()
        subprocess.run([str(bins / f"pmux{suffix}"), "--socket", str(root / "d.sock"), "stop"],
                       env=dict(os.environ), capture_output=True, timeout=60)
        shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    main()
