#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Prove that `pmux up` keeps pmuxd running, on Linux, macOS and Windows.

A private daemon is started with plain `pmux up`, killed without warning, and
must come back by itself with its session and a crash record that names the
cause and the restored count. `pmux stop` must then end the daemon and its
supervisor. Everything runs under a private runtime, data and config directory
with no login service, so no other daemon is touched.
"""

import argparse
import importlib.util
import json
import os
from pathlib import Path
import re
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
    # pmux requires a private socket directory on Windows; reuse the ACL setup
    # the plug-in proof uses.
    spec = importlib.util.spec_from_file_location(
        "plugin_proof", Path(__file__).with_name("test-plugin-runtime.py"))
    module = importlib.util.module_from_spec(spec)
    sys.path.insert(0, str(Path(__file__).parent))
    spec.loader.exec_module(module)
    module.private_windows_directory(path)


def running(pid):
    if os.name == "nt":
        listed = subprocess.run(["tasklist", "/FI", f"PID eq {pid}", "/NH"], capture_output=True, text=True)
        return str(pid) in listed.stdout
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def kill(pid):
    # SIGKILL on Unix; on Windows os.kill with any other value is
    # TerminateProcess with that exit code.
    os.kill(pid, signal.SIGKILL if os.name != "nt" else 9)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bins", type=Path, required=True)
    args = parser.parse_args()
    suffix = ".exe" if os.name == "nt" else ""
    pmux = args.bins.resolve() / f"pmux{suffix}"
    root = Path(tempfile.mkdtemp(prefix="pmux-sup-")).resolve()
    try:
        private_directory(root)
        socket_path = root / "d.sock"
        env = {key: value for key, value in os.environ.items()
               if not key.startswith(("HIVE_", "PMUX_", "PRISMATTYC_"))}
        env.update(XDG_DATA_HOME=str(root / "data"), XDG_CONFIG_HOME=str(root / "config"),
                   XDG_RUNTIME_DIR=str(root), PRISMATTYC_CONFIG=str(root / "config.toml"),
                   PRISMATTYC_NO_LOGIN_SERVICE="1", PRISMATTYC_DEFAULT_SPACE="0",
                   PRISMATTYC_DEFAULT_PLUGINS="0")

        # Start at login stays off (the default): a supervised daemon keeps
        # its workspace checkpoint anyway, so a crash restores the session.
        (root / "config.toml").write_text("start_at_login = false\n")

        def cli(*arguments, ok=True):
            result = subprocess.run([str(pmux), "--socket", str(socket_path), *arguments], env=env,
                                    capture_output=True, text=True, encoding="utf-8", timeout=90)
            if ok:
                assert result.returncode == 0, (arguments, result.stdout, result.stderr)
            return result

        up = cli("up").stdout
        assert "started pmuxd" in up, up
        daemon = int(re.search(r"pid:\s+(\d+)", up).group(1))
        supervisor = int(re.search(r"supervisor: pmux login supervise \(pid (\d+)\)", up).group(1))
        assert "session default" in cli("ls").stdout
        pidfile = socket_path.with_suffix(".pid")
        record_path = socket_path.with_suffix(".crash.json")

        wait_for(lambda: any('"default"' in path.read_text()
                             for path in (root / "data" / "prismattyc" / "workspaces").glob("*/workspace.json")),
                 "the workspace checkpoint")
        kill(daemon)
        replacement = wait_for(
            lambda: (lambda pid: pid if pid != daemon else None)(int(pidfile.read_text().strip())),
            "the daemon comes back without user action")
        wait_for(lambda: "session default" in cli("ls", ok=False).stdout, "the restored session answers")
        record = wait_for(
            lambda: (lambda r: r if r.get("restored") is not None else None)(json.loads(record_path.read_text())),
            "the new daemon answers the crash record")
        assert record["crashes"] == 1 and not record["gave_up"], record
        assert record["restored"] >= 1, record
        expected = "killed by SIGKILL" if os.name != "nt" else "exit code 9"
        assert record["cause"] == expected, record
        assert "already running" in cli("up").stdout

        cli("stop")
        wait_for(lambda: not running(supervisor), "pmux stop ends the supervisor")
        assert not running(replacement), "pmux stop left the daemon running"
        print(json.dumps({"os": sys.platform, "daemon_replaced": replacement != daemon,
                          "cause": record["cause"], "restored": record["restored"],
                          "supervisor_exited_after_stop": True, "result": "PASS"}))
    finally:
        subprocess.run([str(pmux), "--socket", str(root / "d.sock"), "stop"], env=dict(os.environ),
                       capture_output=True, timeout=60)
        shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    main()
