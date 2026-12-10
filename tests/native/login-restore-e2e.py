#!/usr/bin/env python3
"""Exercise daemon login/reboot recovery with private HOME, data, and sockets.

Only --case service installs a private login item. --host checks the real host's automatic
restore. Run that mode under Xvfb for neutral demo captures.
"""

import argparse
import getpass
import fcntl
import json
import os
from pathlib import Path
import select
import shutil
import signal
import socket
import struct
import subprocess
import tempfile
import termios
import time


def wait_for(check, description, timeout=20):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            value = check()
            if value:
                return value
        except (OSError, ValueError, KeyError, StopIteration):
            pass
        time.sleep(0.05)
    raise AssertionError("timed out: " + description)


class Fixture:
    def __init__(self, binaries, root):
        self.binaries = binaries
        self.root = root
        self.runtime = root / "run"
        self.runtime.mkdir()
        self.socket = self.runtime / "pmux.sock"
        self.children = []
        self.env = {"PATH": str(binaries) + ":/usr/bin:/bin", "SHELL": "/bin/sh",
                    "HOME": str(root / "home"), "XDG_DATA_HOME": str(root / "data"),
                    "XDG_CONFIG_HOME": str(root / "config"), "XDG_RUNTIME_DIR": str(self.runtime),
                    "PMUX_SOCKET": str(self.socket), "PRISMATTYC_NO_LOGIN_SERVICE": "1",
                    "PRISMATTYC_NO_AGENT_SKILLS": "1", "PRISMATTYC_DEFAULT_SPACE": "0", "PRISMATTYC_E2E_WINDOW_CELLS": "100x32"}
        for key in ("DISPLAY", "WAYLAND_DISPLAY", "XDG_SESSION_TYPE", "LLVM_PROFILE_FILE"):
            if key in os.environ:
                self.env[key] = os.environ[key]
        for name in ("home", "data", "config/prismattyc"):
            (root / name).mkdir(parents=True, exist_ok=True)
        (root / "config/prismattyc/config.toml").write_text(
            'start_at_login = true\nspace_startup = "ask"\nsplash_animation = false\n'
            'automatic_update_checks = false\nfont_px = 14.0\n')

    def spawn(self, binary, *args):
        log = (self.root / f"{binary}-{len(self.children)}.log").open("w")
        child = subprocess.Popen([str(self.binaries / binary), *map(str, args)],
                                 env=self.env, cwd=self.root, stdin=subprocess.DEVNULL,
                                 stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        log.close()
        self.children.append(child)
        return child

    def cli(self, *args, timeout=20):
        result = subprocess.run([str(self.binaries / "pmux"), "--socket", str(self.socket), *map(str, args)],
                                env=self.env, cwd=self.root, text=True, capture_output=True, timeout=timeout)
        assert result.returncode == 0, result.stderr
        return result.stdout

    def request(self, kind, **fields):
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(2)
            client.connect(str(self.socket))
            client.sendall((json.dumps(dict(type=kind, version=1, request_id=1, **fields)) + "\n").encode())
            response = json.loads(client.makefile().readline())
            assert response["status"] == "ok", response
            return response["response"]

    def snapshot(self):
        return self.request("snapshot")["snapshot"]["sessions"]

    def daemon(self, marker=None):
        command = ["--socket", str(self.socket)]
        if marker:
            self.env["START_MARKER"] = str(marker)
            command += ["--", "/bin/sh", "-c", 'printf x >> "$START_MARKER"; exec sleep 120']
        child = self.spawn("pmuxd", *command)
        wait_for(self.snapshot, "daemon socket")
        return child

    @staticmethod
    def kill(child):
        if child.poll() is None:
            os.killpg(child.pid, signal.SIGKILL)
        child.wait(timeout=5)

    def close(self):
        # A supervisor owns a detached daemon. Stop only this private socket.
        try:
            self.cli("stop")
        except (AssertionError, OSError, subprocess.TimeoutExpired):
            pass
        for child in reversed(self.children):
            self.kill(child)


def single_instance(f):
    marker = f.root / "spawns"
    f.daemon(marker)
    wait_for(lambda: marker.read_text() == "x", "first child launch")
    duplicate = f.spawn("pmuxd", "--socket", f.socket, "--", "/bin/sh", "-c",
                        'printf x >> "$START_MARKER"; exec sleep 120')
    assert duplicate.wait(timeout=10) != 0, "duplicate daemon unexpectedly won"
    assert marker.read_text() == "x", "losing daemon started a second PTY child"
    assert [s["name"] for s in f.snapshot()] == ["default"]
    return {"case": "single-instance", "child_launches": 1, "result": "PASS"}


def concurrent_up(f):
    # Simulate a daemon holding its lock before it can publish its socket.
    # Every CLI must wait; none may report its lock-losing child as a failure.
    with f.socket.with_suffix(".lock").open("w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        callers = [f.spawn("pmux", "--socket", f.socket, "up", "--", "/bin/sh", "-c", "exec sleep 120")
                   for _ in range(6)]
        time.sleep(0.5)
        assert all(p.poll() is None for p in callers), "up failed while another starter held the lock"
    assert all(p.wait(timeout=15) == 0 for p in callers), "concurrent up failed"
    pid = int(f.socket.with_suffix(".pid").read_text())
    os.kill(pid, 0)
    assert len(f.snapshot()) == 1, "concurrent starts duplicated the workspace"
    f.cli("up")
    assert int(f.socket.with_suffix(".pid").read_text()) == pid, "up overwrote the daemon PID"
    return {"case": "concurrent", "callers": len(callers), "single_daemon": True, "result": "PASS"}


def foreground(f):
    daemon = f.daemon()
    f.cli("new", "--no-attach", "--agent", "worker", "interactive", "--", "/bin/sh", "-i")
    pane = next(s for s in f.snapshot() if s["name"] == "interactive")["windows"][0]["panes"][0]["id"]
    f.cli("send", pane, "sleep 117", "--enter")
    def command_saved():
        files = list((f.root / "data/prismattyc/workspaces").glob("*/workspace.json"))
        if not files:
            return None
        saved = json.loads(files[0].read_text())
        session = next(s for s in saved["sessions"] if s["name"] == "interactive")
        command = session["windows"][0]["panes"][0].get("resume_command", "")
        return files[0] if "sleep" in command and "117" in command else None
    checkpoint = wait_for(command_saved, "foreground command checkpoint")
    f.kill(daemon)
    daemon = f.daemon()
    def running_sleep():
        current = next(s for s in f.snapshot() if s["name"] == "interactive")["windows"][0]["panes"][0]
        root = current["child_pid"]
        processes = subprocess.check_output(["ps", "-axo", "pid=,ppid=,command="], text=True)
        children = [line.strip().split(None, 2) for line in processes.splitlines()]
        descendants = {root}
        for _ in range(8):
            descendants.update(int(pid) for pid, parent, _ in children if int(parent) in descendants)
        return any(int(pid) in descendants and "sleep 117" in command for pid, _, command in children)
    wait_for(running_sleep, "foreground command actually resumed")
    # Let the restarted daemon checkpoint too: replay must not become part of
    # the shell's permanent launch argv on the next reboot.
    time.sleep(1.5)
    saved = json.loads(checkpoint.read_text())
    pane = next(s for s in saved["sessions"] if s["name"] == "interactive")["windows"][0]["panes"][0]
    assert pane["spawn"]["argv"] == ["-i"] and "117" in pane["resume_command"], pane
    f.kill(daemon)
    with (f.root / "config/prismattyc/config.toml").open("a") as config:
        config.write('\n[mux]\nspace_open_runs_commands = "none"\n')
    f.daemon()
    time.sleep(1.5)
    assert not running_sleep(), "disabled foreground command replayed"
    return {"case": "foreground", "command": "resumed", "policy_change": "honored", "result": "PASS"}


def descendant_commands(f, session_name):
    current = next(s for s in f.snapshot() if s["name"] == session_name)["windows"][0]["panes"][0]
    root = current["child_pid"]
    processes = subprocess.check_output(["ps", "-axo", "pid=,ppid=,command="], text=True)
    children = [line.strip().split(None, 2) for line in processes.splitlines()]
    descendants = {root}
    for _ in range(8):
        descendants.update(int(pid) for pid, parent, _ in children if int(parent) in descendants)
    return [command for pid, _, command in children if int(pid) in descendants]


def build_sleeper(path):
    source = path.with_suffix(".c")
    source.write_text(
        "#include <stdlib.h>\n"
        "#include <unistd.h>\n"
        "int main(int argc, char **argv) {\n"
        "    sleep(argc > 1 ? (unsigned int)atoi(argv[1]) : 60);\n"
        "    return 0;\n"
        "}\n"
    )
    try:
        subprocess.run(["cc", "-o", str(path), str(source)], check=True)
    finally:
        source.unlink(missing_ok=True)


def stable_replay_command(f):
    tools = f.root / "agent-bin"
    tools.mkdir()
    old_binary = tools / "fixture-agent-1.2.3"
    new_binary = tools / "fixture-agent-2.0.0"
    stable_binary = tools / "fixture-agent"
    build_sleeper(old_binary)
    build_sleeper(new_binary)
    stable_binary.symlink_to(old_binary.name)
    f.env["PATH"] = str(tools) + ":" + f.env["PATH"]
    expected_command = "fixture-agent 117"

    daemon = f.daemon()
    f.cli("new", "--no-attach", "--agent", "worker", "stable-replay", "--", "/bin/sh", "-i")
    pane = next(s for s in f.snapshot() if s["name"] == "stable-replay")["windows"][0]["panes"][0]["id"]
    f.cli("send", pane, f"{old_binary} 117", "--enter")
    try:
        wait_for(lambda: any("fixture-agent-1.2.3 117" in command
                             for command in descendant_commands(f, "stable-replay")),
                 "versioned foreground command running")
    except AssertionError as error:
        pane_text = f.cli("save-buffer", pane, "-")
        raise AssertionError(f"{error}; descendants={descendant_commands(f, 'stable-replay')!r}; "
                             f"pane={pane_text!r}") from error

    def foreground_command_checkpoint():
        files = list((f.root / "data/prismattyc/workspaces").glob("*/workspace.json"))
        if not files:
            return None
        saved = json.loads(files[0].read_text())
        session = next(s for s in saved["sessions"] if s["name"] == "stable-replay")
        command = session["windows"][0]["panes"][0].get("resume_command", "")
        return (files[0], command) if command == expected_command else None

    try:
        checkpoint, captured_command = wait_for(foreground_command_checkpoint,
                                                "foreground command checkpoint")
    except AssertionError as error:
        pane_text = f.cli("save-buffer", pane, "-")
        raise AssertionError(f"{error}; descendants={descendant_commands(f, 'stable-replay')!r}; "
                             f"pane={pane_text!r}") from error
    assert captured_command == expected_command, captured_command
    saved = json.loads(checkpoint.read_text())
    session = next(s for s in saved["sessions"] if s["name"] == "stable-replay")
    assert session["windows"][0]["panes"][0]["resume_command"] == expected_command

    f.kill(daemon)
    stable_binary.unlink()
    stable_binary.symlink_to(new_binary.name)
    old_binary.unlink()
    f.daemon()

    def updated_binary_running():
        return any("fixture-agent 117" in command
                   for command in descendant_commands(f, "stable-replay"))

    wait_for(updated_binary_running, "stable command replayed through updated symlink")
    return {"case": "stable-replay", "saved_command": expected_command,
            "updated_binary": "resumed", "result": "PASS"}


def topology(sessions):
    return [(s["id"], s["name"], s.get("agent_id"), s.get("space_id"),
             [(w["id"], w["title"], w["layout"], [p["id"] for p in w["panes"]]) for w in s["windows"]])
            for s in sessions]


def reboot(f, with_host, capture=None):
    daemon = f.daemon()
    f.cli("new", "--no-attach", "--agent", "worker", "alpha", "--", "/bin/sh", "-c", "printf 'Alpha workspace ready\\n'; exec sleep 120")
    f.cli("new", "--no-attach", "beta", "--", "/bin/sh", "-c", "printf 'Beta workspace ready\\n'; exec sleep 120")
    alpha = next(s for s in f.snapshot() if s["name"] == "alpha")
    window = alpha["windows"][0]
    f.request("split", window_id=window["id"], target_pane_id=window["panes"][0]["id"],
              axis="vertical", ratio=0.6, spawn=dict(program="/bin/sh", argv=["-c", "exec sleep 120"], cwd=str(f.root), env={}))
    f.cli("new", "--headless", "--no-attach", "retired")
    retired = next(s["id"] for s in f.snapshot() if s["name"] == "retired")
    f.cli("stop", "retired")
    f.cli("space", "save", "restored", "alpha", "beta")
    f.cli("mail", "--as", "sender", "send", "worker", "--summary", "survives reboot", "--body", "durable letter")
    before = f.snapshot()
    ids = {s["name"]: str(s["id"]) for s in before}
    owner = next(s["space_id"] for s in before if s["name"] == "alpha")
    view = dict(tabs=[dict(title="Work", sessions=[ids["alpha"], ids["beta"]], layout=dict(
        kind="split", axis="horizontal", ratio=0.4, first=dict(kind="leaf", session=ids["alpha"]),
        second=dict(kind="leaf", session=ids["beta"])))], active_tab=0, focused_session=ids["beta"],
        space="restored", space_id=owner, mode="switch", session_names={v: k for k, v in ids.items()})
    cache = f.runtime / "pmux.attach-tabs.json"
    cache.write_text(json.dumps(view))
    host = f.spawn("prismattyc-host") if with_host else None
    def checkpoint_ready():
        files = list((f.root / "data/prismattyc/workspaces").glob("*/workspace.json"))
        # The first checkpoint lands before the host view exists ("view": null).
        return len(files) == 1 and (json.loads(files[0].read_text()).get("view") or {}).get("space") == "restored"
    wait_for(checkpoint_ready, "durable workspace and host view")
    if host:
        wait_for(lambda: restored_host(f), "initial host auto-restore")
        f.kill(host)
    f.kill(daemon)
    shutil.rmtree(f.runtime)
    f.runtime.mkdir()
    # Login starts the daemon before the host opens.
    daemon = f.daemon()
    after = f.snapshot()
    assert topology(after) == topology(before), "reboot changed IDs, panes, splits, agents, or Space owners"
    assert json.loads(cache.read_text())["tabs"] == view["tabs"], "host tabs did not survive runtime-directory loss"
    mail = json.loads(f.cli("mail", "--as", "worker", "claim", "--json"))
    assert any(letter["body"] == "durable letter" for letter in mail["letters"]), mail
    assert all(p["controller_id"] is None for s in after for w in s["windows"] for p in w["panes"])
    f.cli("new", "--headless", "--no-attach", "after-reboot")
    created = next(s["id"] for s in f.snapshot() if s["name"] == "after-reboot")
    assert created > retired, "restore reused the ID of a removed session"
    if with_host:
        recording = None
        if capture:
            assert getpass.getuser() == "tester" and socket.gethostname() == "repro", "capture requires the neutral Docker user and hostname"
            capture.parent.mkdir(parents=True, exist_ok=True)
            recording = subprocess.Popen(["ffmpeg", "-y", "-loglevel", "error", "-f", "x11grab",
                                          "-video_size", "1600x1000", "-i", os.environ["DISPLAY"],
                                          "-t", "7", "-r", "10", "-vf", "scale=960:-2", str(capture)])
        f.spawn("prismattyc-host")
        status = wait_for(lambda: restored_host(f), "rebooted host auto-restore")
        assert status["space"] == "restored"
        if recording:
            assert recording.wait(timeout=15) == 0, "demo capture failed"
    return {"case": "reboot", "sessions": len(after), "space": "restored", "mail": "recovered",
            "host": "restored" if with_host else "not requested", "retired_id_reused": False, "result": "PASS"}


def restored_host(f, space="restored"):
    try:
        status = json.loads(f.cli("render-status", "--json"))["windows"][0]
    except AssertionError:
        return None
    guards = status.get("last_raster", {}).get("guards", [])
    return status if status.get("space") == space and "restore-prompt" not in guards else None


def supervisor(f):
    process = f.spawn("pmux", "--socket", f.socket, "login", "run")
    wait_for(f.snapshot, "supervised daemon")
    pidfile = f.socket.with_suffix(".pid")
    original = wait_for(lambda: int(pidfile.read_text()), "daemon PID")
    f.cli("new", "--no-attach", "kept", "--", "/bin/sh", "-c", "exec sleep 120")
    f.cli("new", "--headless", "--no-attach", "--agent", "inbox", "inbox-only")
    wait_for(lambda: any('"name": "inbox-only"' in p.read_text() and '"name": "kept"' in p.read_text()
                        for p in (f.root / "data/prismattyc/workspaces").glob("*/workspace.json")), "checkpointed session")
    os.kill(original, signal.SIGKILL)
    replacement = wait_for(lambda: int(pidfile.read_text()) if int(pidfile.read_text()) != original else None, "crash restart")
    wait_for(lambda: any(s["name"] == "kept" for s in f.snapshot()), "crash-restored session")
    inbox = next(s for s in f.snapshot() if s["name"] == "inbox-only")
    assert inbox["agent_id"] == "inbox" and inbox["windows"] == [], "headless mailbox lost"
    f.cli("stop")
    assert process.wait(timeout=10) == 0, "intentional stop left supervisor restarting"
    return {"case": "supervisor", "daemon_replaced": replacement != original, "intentional_stop": "honored", "result": "PASS"}


def processes_for(socket_path):
    """PIDs whose command line names this private socket (never another one)."""
    result = subprocess.run(["ps", "-axo", "pid=,command="], text=True, capture_output=True, check=True)
    return [int(line.split(None, 1)[0]) for line in result.stdout.splitlines()
            if str(socket_path) in line and "ps -axo" not in line]


def up_crash_restart(f):
    """A daemon started by plain `pmux up` comes back after SIGKILL with its sessions."""
    started = f.cli("up")
    assert "started pmuxd" in started, started
    pidfile = f.socket.with_suffix(".pid")
    original = wait_for(lambda: int(pidfile.read_text()), "daemon PID")
    f.cli("new", "--no-attach", "kept", "--", "/bin/sh", "-c", "exec sleep 120")
    wait_for(lambda: any('"name": "kept"' in p.read_text()
                        for p in (f.root / "data/prismattyc/workspaces").glob("*/workspace.json")), "checkpointed session")
    os.kill(original, signal.SIGKILL)
    replacement = wait_for(lambda: int(pidfile.read_text()) if int(pidfile.read_text()) != original else None,
                           "crash restart without user action")
    wait_for(lambda: any(s["name"] == "kept" for s in f.snapshot()), "crash-restored session")
    record = wait_for(lambda: (lambda r: r if r.get("restored") is not None else None)(
        json.loads(f.socket.with_suffix(".crash.json").read_text())), "crash record answered by the new daemon")
    assert record["cause"] == "killed by SIGKILL", record
    assert record["restored"] >= 1 and record["crashes"] == 1 and not record["gave_up"], record
    again = f.cli("up")
    assert "already running" in again, again
    f.cli("stop")
    wait_for(lambda: not processes_for(f.socket), "stop ends the daemon and its supervisor")
    return {"case": "up-crash-restart", "daemon_replaced": replacement != original,
            "cause": record["cause"], "restored": record["restored"], "result": "PASS"}


def crash_loop(f):
    """Quick crashes back off, stop after five, and `pmux up` and `pmux restart` say why."""
    fail = f.root / "fail"
    f.env["FAIL_MARK"] = str(fail)
    f.env["PMUX_SERVER"] = str(stand_in(f, "pmuxd-flaky", (
        'if [ -e "$FAIL_MARK" ]; then\n'
        '  echo "Error: accept control connection: Too many open files (os error 24)" >&2\n'
        '  exit 1\n'
        'fi\n'
        'exec "$REAL" "$@"\n')))
    assert "started pmuxd" in f.cli("up")
    pidfile = f.socket.with_suffix(".pid")
    original = wait_for(lambda: int(pidfile.read_text()), "daemon PID")
    fail.write_text("")
    started = time.monotonic()
    os.kill(original, signal.SIGKILL)
    record_path = f.socket.with_suffix(".crash.json")
    record = wait_for(lambda: (lambda r: r if r["gave_up"] else None)(json.loads(record_path.read_text())),
                      "the supervisor gives up", timeout=60)
    elapsed = time.monotonic() - started
    assert record["crashes"] == 5 and record["cause"] == "too many open files", record
    assert any("Too many open files" in line for line in record["log_tail"]), record
    # Backoff 1+2+4+8 seconds between the five crashes, and no restart after.
    assert elapsed >= 15, elapsed
    wait_for(lambda: not processes_for(f.socket), "no supervisor left after giving up")
    up = subprocess.run([str(f.binaries / "pmux"), "--socket", str(f.socket), "up"], env=f.env, cwd=f.root,
                        text=True, capture_output=True, timeout=60)
    assert up.returncode != 0, up.stdout
    assert "crashed 5 times in a row" in up.stderr and "too many open files" in up.stderr, up.stderr
    assert "last log lines:" in up.stderr and "Too many open files (os error 24)" in up.stderr, up.stderr
    assert "server exited during start — too many open files" in up.stderr, up.stderr
    restart = subprocess.run([str(f.binaries / "pmux"), "--socket", str(f.socket), "restart", "--daemon", "--json"],
                             env=f.env, cwd=f.root, text=True, capture_output=True, timeout=60)
    assert restart.returncode != 0, restart.stdout
    assert "daemon up failed: " in restart.stderr and "too many open files" in restart.stderr, restart.stderr
    assert "Too many open files (os error 24)" in restart.stderr, restart.stderr
    fail.unlink()
    assert "started pmuxd" in f.cli("up")
    return {"case": "crash-loop", "crashes": record["crashes"], "cause": record["cause"],
            "seconds_to_give_up": round(elapsed, 1), "result": "PASS"}


def sigterm_save(f):
    """SIGTERM while a pane writes output: the layout and the scrollback tail are there after the restart."""
    # No checkpoints (start at login off, a daemon started directly): only the
    # save on SIGTERM can bring anything back.
    config = f.root / "config/prismattyc/config.toml"
    config.write_text(config.read_text().replace("start_at_login = true", "start_at_login = false"))
    f.env["PMUX_PANE_LOG"] = str(f.root / "pane-log.json")
    daemon = f.daemon()
    f.cli("new", "--no-attach", "busy", "--", "/bin/sh", "-c",
          "i=0; while :; do i=$((i+1)); echo busy-line-$i; sleep 0.02; done")
    f.cli("new", "--no-attach", "split", "--", "/bin/sh", "-c", "exec sleep 120")
    window = next(s for s in f.snapshot() if s["name"] == "split")["windows"][0]
    f.request("split", window_id=window["id"], target_pane_id=window["panes"][0]["id"], axis="vertical",
              ratio=0.6, spawn=dict(program="/bin/sh", argv=["-c", "exec sleep 120"], cwd=str(f.root), env={}))
    busy = next(s for s in f.snapshot() if s["name"] == "busy")["windows"][0]["panes"][0]["id"]
    def latest():
        lines = [line for line in f.cli("save-buffer", busy, "-").splitlines() if line.startswith("busy-line-")]
        return int(lines[-1].rsplit("-", 1)[1]) if lines else 0
    marker = wait_for(lambda: latest() if latest() >= 50 else None, "output flowing")
    workspaces = f.root / "data/prismattyc/workspaces"
    assert not list(workspaces.glob("*/workspace.json")), "nothing was saved before the signal"
    os.kill(daemon.pid, signal.SIGTERM)
    status = daemon.wait(timeout=20)
    assert status == 0, f"SIGTERM must end the daemon in order, exit {status}"
    f.cli("up", "--restore-workspace")
    after = {s["name"]: s for s in f.snapshot()}
    assert set(after) >= {"busy", "split"}, sorted(after)
    assert len(after["split"]["windows"][0]["panes"]) == 2, "the split layout came back"
    restored = after["busy"]["windows"][0]["panes"][0]["id"]
    history = f.cli("save-buffer", restored, "-", "--history")
    assert f"busy-line-{marker}" in history, history[-1500:]
    f.cli("stop")
    return {"case": "sigterm-save", "exit": status, "layout": "restored",
            "scrollback_marker": f"busy-line-{marker}", "result": "PASS"}


def snapshots_cli(f):
    """`pmux workspace snapshots` lists the rolling copies and restores an earlier layout."""
    daemon = f.daemon()
    snapshots = lambda: json.loads(f.cli("workspace", "snapshots", "--json"))
    # The first checkpoint is copied at once; later ones at most every 15 minutes.
    first = wait_for(lambda: (lambda found: found[0] if found else None)(snapshots()), "first snapshot")
    f.cli("new", "--no-attach", "later", "--", "/bin/sh", "-c", "exec sleep 120")
    f.cli("stop", "--save")
    daemon.wait(timeout=20)
    listed = f.cli("workspace", "snapshots")
    assert str(first["id"]) in listed, listed
    restored = f.cli("workspace", "snapshots", "restore", str(first["id"]))
    kept = int(restored.split("is snapshot ")[1].split()[0])
    f.cli("up", "--restore-workspace")
    names = {s["name"] for s in f.snapshot()}
    assert "later" not in names, f"the earlier layout came back: {names}"
    stopped = subprocess.run([str(f.binaries / "pmux"), "--socket", str(f.socket), "workspace", "snapshots",
                              "restore", str(kept)], env=f.env, cwd=f.root, text=True, capture_output=True)
    assert stopped.returncode != 0 and "stop it first" in stopped.stderr, stopped.stderr
    f.cli("stop", "--save")
    saved_file = next((f.root / "data/prismattyc/workspaces").glob("*/workspace.json"))
    before = saved_file.read_bytes()

    def refused(snapshot_id, says):
        result = subprocess.run([str(f.binaries / "pmux"), "--socket", str(f.socket), "workspace", "snapshots",
                                 "restore", str(snapshot_id)], env=f.env, cwd=f.root, text=True, capture_output=True)
        assert result.returncode != 0 and says in result.stderr, result.stderr
        assert saved_file.read_bytes() == before, "a refused restore changed the saved workspace"

    # A snapshot the server could not load (no version, ids or layout).
    broken = saved_file.with_name("snapshots") / "workspace-42.json"
    broken.write_text('{"sessions":[]}')
    refused(42, "not a workspace the server can load")
    # Something may be starting the server: a supervisor, or a daemon that
    # holds the instance lock before its socket answers.
    for lock, says in ((f.socket.with_suffix(".login.lock"), "a supervisor is running"),
                       (f.socket.with_suffix(".lock"), "starting or running")):
        with open(lock, "a+") as held:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
            refused(kept, says)
    f.cli("workspace", "snapshots", "restore", str(kept))
    f.cli("up", "--restore-workspace")
    assert "later" in {s["name"] for s in f.snapshot()}, "the replaced workspace was kept and restores"
    f.cli("stop")
    return {"case": "snapshots-cli", "listed": len(snapshots()), "restored_earlier": True,
            "kept_replaced": True, "refused_while_running": True, "refused_unloadable": True,
            "refused_while_starting": True, "result": "PASS"}
def login_off(f):
    """Turn off start at login and restore workspace for this fixture."""
    config = f.root / "config/prismattyc/config.toml"
    config.write_text(config.read_text().replace("start_at_login = true", "start_at_login = false"))


def saved_names(f):
    names = set()
    for path in (f.root / "data/prismattyc/workspaces").glob("*/workspace.json"):
        names.update(session["name"] for session in json.loads(path.read_text())["sessions"])
    return names


def crash_restore_login_off(f):
    """With login restore off, a supervised daemon still checkpoints, so a crash brings its sessions back."""
    login_off(f)
    assert "started pmuxd" in f.cli("up")
    pidfile = f.socket.with_suffix(".pid")
    original = wait_for(lambda: int(pidfile.read_text()), "daemon PID")
    f.cli("new", "--no-attach", "kept", "--", "/bin/sh", "-c", "exec sleep 120")
    wait_for(lambda: "kept" in saved_names(f), "a checkpoint with login restore off")
    os.kill(original, signal.SIGKILL)
    wait_for(lambda: int(pidfile.read_text()) != original, "crash restart")
    wait_for(lambda: any(s["name"] == "kept" for s in f.snapshot()), "the session came back")
    record = wait_for(lambda: (lambda r: r if r.get("restored") is not None else None)(
        json.loads(f.socket.with_suffix(".crash.json").read_text())), "crash record answered")
    assert record["restored"] >= 1, record
    # The checkpoint does not turn login restore on.
    status = f.cli("login", "status")
    assert "login restore: disabled" in status, status
    f.cli("stop")
    return {"case": "crash-restore-login-off", "restored": record["restored"],
            "login_restore": "disabled", "result": "PASS"}


def stale_save_set_aside(f, read_only=False, archived=False, fail_first_fresh=False):
    """A crash of a daemon that never kept the workspace current does not restore an old Save and stop.

    With read_only the workspace directory cannot be changed, so the old file
    cannot be moved aside: the next daemon must still start without it. With
    archived the old session is also in a saved Space, which a daemon with no
    workspace would otherwise import: a fresh start must skip that too. With
    fail_first_fresh the first fresh server exits before its first checkpoint,
    and the retry must still start fresh.
    """
    login_off(f)
    first = f.daemon()
    f.cli("new", "--no-attach", "old", "--", "/bin/sh", "-c", "exec sleep 120")
    if archived:
        f.cli("space", "save", "archived", "old")
    f.cli("stop", "--save")
    first.wait(timeout=20)
    assert "old" in saved_names(f), "Save and stop wrote the old session"
    # Started directly, with login restore off: this daemon neither restores
    # nor checkpoints, so the saved workspace is now out of date.
    second = f.daemon()
    f.cli("new", "--no-attach", "current", "--", "/bin/sh", "-c", "exec sleep 120")
    failed_once = f.root / "fresh-failed"
    if fail_first_fresh:
        f.env["FRESH_FAILED"] = str(failed_once)
        f.env["PMUX_SERVER"] = str(stand_in(f, "pmuxd-fail-first-fresh", (
            'if [ "$PRISMATTYC_SUPERVISED" = fresh ] && [ ! -f "$FRESH_FAILED" ]; then\n'
            '  : > "$FRESH_FAILED"\n'
            '  exit 19\n'
            'fi\n'
            'exec "$REAL" "$@"\n')))
    assert "already running" in f.cli("up"), "pmux up adopts the running daemon"
    wait_for(lambda: any("login supervise" in line for line in subprocess.run(
        ["ps", "-axo", "command="], text=True, capture_output=True).stdout.splitlines()
        if str(f.socket) in line), "the adopting supervisor")
    workspace_dir = next((f.root / "data/prismattyc/workspaces").glob("*/workspace.json")).parent
    if read_only:
        workspace_dir.chmod(0o500)
    try:
        os.kill(second.pid, signal.SIGKILL)
        pidfile = f.socket.with_suffix(".pid")
        wait_for(lambda: int(pidfile.read_text()) != second.pid and f.snapshot()
                 and (failed_once.exists() or not fail_first_fresh), "crash restart", timeout=40)
        names = {s["name"] for s in f.snapshot()}
    finally:
        workspace_dir.chmod(0o700)
    assert "old" not in names, f"an out-of-date saved workspace came back: {names}"
    kept = list(workspace_dir.glob("workspace-set-aside-*.json"))
    if read_only:
        # Moving the file failed; the new daemon still started fresh.
        assert kept == [], kept
    else:
        assert len(kept) == 1 and "old" in kept[0].read_text(), kept
    f.cli("stop")
    case = ("stale-save-read-only" if read_only else "stale-save-fresh-retry" if fail_first_fresh
            else "stale-save-archived-space" if archived else "stale-save-set-aside")
    return {"case": case,
            "sessions_after": sorted(names), "set_aside": len(kept) == 1, "result": "PASS"}


def adopted_daemon_gone_at_first_look(f):
    """A daemon `pmux up` adopts can go away before the supervisor's first look.

    `pmux up` sees the daemon running and starts a supervisor to adopt it; the
    daemon dies before that supervisor looks. That daemon never kept the
    saved workspace current, so the supervisor must still start fresh and set
    the old Save aside, not restore it. The case makes the order certain: the
    daemon is gone before the adopting supervisor starts.
    """
    login_off(f)
    first = f.daemon()
    f.cli("new", "--no-attach", "old", "--", "/bin/sh", "-c", "exec sleep 120")
    f.cli("stop", "--save")
    first.wait(timeout=20)
    assert "old" in saved_names(f), "Save and stop wrote the old session"
    second = f.daemon()
    f.cli("new", "--no-attach", "current", "--", "/bin/sh", "-c", "exec sleep 120")
    workspace_dir = next((f.root / "data/prismattyc/workspaces").glob("*/workspace.json")).parent
    os.kill(second.pid, signal.SIGKILL)
    second.wait(timeout=5)
    f.spawn("pmux", "--socket", f.socket, "login", "supervise", "--adopt")
    pidfile = f.socket.with_suffix(".pid")
    wait_for(lambda: int(pidfile.read_text()) != second.pid and f.snapshot(), "the next daemon", timeout=40)
    names = {s["name"] for s in f.snapshot()}
    assert "old" not in names, f"an out-of-date saved workspace came back: {names}"
    kept = list(workspace_dir.glob("workspace-set-aside-*.json"))
    assert len(kept) == 1 and "old" in kept[0].read_text(), kept
    f.cli("stop")
    return {"case": "adopt-gone-first-look", "sessions_after": sorted(names), "set_aside": True,
            "result": "PASS"}

def new_install(f):
    config = f.root / "config/prismattyc/config.toml"
    config.write_text('# first CLI-only launch\n')
    f.cli("up", "--", "/bin/sh", "-c", "exec sleep 120")
    assert "login restore: disabled" in f.cli("login", "status")
    f.cli("space", "save", "first-space", "default")
    assert "login restore: disabled" in f.cli("login", "status"), "saving a first Space opted in a new install"
    time.sleep(1.5)
    assert not list((f.root / "data/prismattyc/workspaces").glob("*/workspace.json"))
    f.cli("stop")
    f.daemon()
    assert "login restore: disabled" in f.cli("login", "status"), "reboot changed the first-start choice"
    return {"case": "new-install", "first_space": "still opted out", "restart": "still opted out", "result": "PASS"}


def migration(f, with_host=False):
    config = f.root / "config/prismattyc/config.toml"
    config.write_text('start_at_login = false\n')
    daemon = f.daemon()
    f.cli("new", "--no-attach", "--agent", "worker", "legacy", "--", "/bin/sh", "-c", "exec sleep 120")
    f.cli("space", "save", "legacy-space", "legacy")
    space_file = next((f.root / "data/prismattyc/spaces").rglob("legacy-space.json"))
    legacy_space = json.loads(space_file.read_text())
    legacy_space.pop("id", None)
    legacy_space["version"] = 1
    space_file.write_text(json.dumps(legacy_space))
    f.kill(daemon)
    assert not list((f.root / "data/prismattyc/workspaces").glob("*/workspace.json")), "opt-out wrote a workspace"
    shutil.rmtree(f.runtime)
    f.runtime.mkdir()
    # No explicit choice on upgrade: a saved workspace opts in.
    config.write_text('# existing config without a login preference\n')
    f.daemon()
    sessions = f.snapshot()
    assert [s["name"] for s in sessions] == ["legacy"]
    assert sessions[0]["agent_id"] == "worker"
    owner = json.loads(space_file.read_text()).get("id")
    assert owner and sessions[0]["space_id"] == owner, "legacy Space ownership was not migrated"
    view = json.loads((f.runtime / "pmux.attach-tabs.json").read_text())
    assert view["space"] == "legacy-space" and view["space_id"] == owner
    if with_host:
        f.spawn("prismattyc-host")
        wait_for(lambda: restored_host(f, "legacy-space"), "host restored migrated ownership")
    return {"case": "migration", "saved_space": "restored", "opt_out": "honored", "result": "PASS"}


def corrupt_checkpoint(f):
    marker = f.root / "spawns"
    daemon = f.daemon(marker)
    checkpoint = wait_for(lambda: next(iter((f.root / "data/prismattyc/workspaces").glob("*/workspace.json")), None), "initial checkpoint")
    f.kill(daemon)
    saved = json.loads(checkpoint.read_text())
    saved["sessions"][0]["windows"][0]["panes"][0]["id"] = 999
    broken = json.dumps(saved)
    checkpoint.write_text(broken)
    retry = f.spawn("pmuxd", "--socket", f.socket)
    assert retry.wait(timeout=10) != 0, "corrupt topology was accepted"
    assert marker.read_text() == "x", "corrupt restore started children"
    assert checkpoint.read_text() == broken, "corrupt checkpoint was silently overwritten"
    return {"case": "corrupt", "child_launches": 1, "checkpoint_preserved": True, "result": "PASS"}


def service(f):
    """Install only this fixture's private LaunchAgent, then remove it."""
    assert os.uname().sysname == "Darwin", "LaunchAgent test requires macOS"
    f.env.pop("PRISMATTYC_NO_LOGIN_SERVICE")
    try:
        f.cli("login", "enable")
        wait_for(f.snapshot, "LaunchAgent starts daemon")
        pidfile = f.socket.with_suffix(".pid")
        first = int(pidfile.read_text())
        f.cli("login", "sync")
        assert int(pidfile.read_text()) == first, "registration sync started another daemon"
        os.kill(first, signal.SIGKILL)
        replacement = wait_for(lambda: int(pidfile.read_text()) if int(pidfile.read_text()) != first else None,
                               "LaunchAgent recovers daemon crash")
        wait_for(f.snapshot, "restarted LaunchAgent daemon accepts clients")
        f.cli("login", "disable")
        assert f.snapshot(), "disabling login killed existing sessions"
        assert not list((f.root / "home/Library/LaunchAgents").glob("*.plist"))
        return {"case": "service", "native_registration": "verified", "crash_restart": replacement != first,
                "disable_preserves_sessions": True, "result": "PASS"}
    finally:
        f.cli("login", "disable")


def live_update(f):
    """A live update keeps the pane's program: same pid, same screen, input still works."""
    daemon = f.daemon()
    f.cli("new", "--no-attach", "live", "--", "/bin/sh", "-i")
    pane = next(s for s in f.snapshot() if s["name"] == "live")["windows"][0]["panes"][0]
    pane_id, pid = pane["id"], pane["child_pid"]
    def screen():
        return f.cli("save-buffer", pane_id, "-")
    f.cli("send", pane_id, "echo before-$$", "--enter")
    wait_for(lambda: f"before-{pid}" in screen(), "output before the update")
    server_pid = int(f.socket.with_suffix(".pid").read_text())

    # The request a restart sends: hand everything to this same pmuxd binary.
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(10)
        client.connect(str(f.socket))
        lines = client.makefile()
        def send(kind, request_id, **fields):
            client.sendall((json.dumps(dict(type=kind, version=1, request_id=request_id, **fields)) + "\n").encode())
            return json.loads(lines.readline())
        registered = send("register_client", 1)
        assert registered["status"] == "ok", registered
        client_id = registered["response"]["client_id"]
        accepted = send("handoff_upgrade", 2, client_id=client_id, binary=str(f.binaries / "pmuxd"))
        assert accepted["status"] == "ok" and "shutdown_accepted" in json.dumps(accepted), accepted
    def new_server():
        # The old server answers "shutting down" until it execs the new one.
        try:
            return f.request("server_info")["pid"] == server_pid
        except AssertionError:
            return False
    wait_for(new_server, "the new server on the same socket")
    current = next(s for s in f.snapshot() if s["name"] == "live")["windows"][0]["panes"][0]
    assert current["id"] == pane_id and current["child_pid"] == pid, current
    os.kill(pid, 0)
    assert f"before-{pid}" in screen(), "the screen did not carry over"
    f.cli("send", pane_id, "echo after-$$", "--enter")
    wait_for(lambda: f"after-{pid}" in screen(), "input after the update")
    assert daemon.poll() is None, "the server process exited instead of exec'ing"

    # The same through the update flow's restart, with consent to keep sessions.
    consent = f.root / "consent.json"
    f.cli("session-config", "save", consent)
    receipt = json.loads(f.cli("restart", "--daemon", "--stop-sessions", "--consented-config", consent,
                               "--worker", "--json").strip().splitlines()[-1])
    statuses = [c["status"] for c in receipt["components"] if c["component"] == "daemon"]
    assert statuses == ["updated_live"], receipt
    current = next(s for s in f.snapshot() if s["name"] == "live")["windows"][0]["panes"][0]
    assert current["child_pid"] == pid, current
    f.cli("send", pane_id, "echo again-$$", "--enter")
    wait_for(lambda: f"again-{pid}" in screen(), "input after the restart")
    return {"case": "live-update", "program": "kept", "screen": "kept", "restart": "updated_live",
            "result": "PASS"}



def live_update_load(f, limit=30):
    """Run the real update coordinator against sixty full pane histories.

    The hand-over must finish within `limit` seconds."""
    import hashlib
    import resource

    # 45,000 lines of 97 bytes exceed the default 4 MiB pane log.
    lines, bytes_per_line = 45_000, 97
    producer = f.root / "fill-pane.sh"
    producer.write_text(
        "awk 'BEGIN {for (i=0;i<96;i++) line=line \"x\"; "
        "for (i=0;i<45000;i++) print line}'\n"
        "printf 'load-ready-%s\\n' \"$$\"\nexec /bin/sh -i\n"
    )
    # Pane-log checkpoints on, as an installed server keeps them: the new
    # server must not lay the last checkpoint over the panes it takes over.
    f.env["PMUX_PANE_LOG"] = str(f.root / "pane-log.json")
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    try:
        resource.setrlimit(resource.RLIMIT_NOFILE, (256, hard))
        daemon = f.spawn("pmuxd", "--socket", f.socket, "--", "/bin/sh", producer)
    finally:
        resource.setrlimit(resource.RLIMIT_NOFILE, (soft, hard))
    wait_for(f.snapshot, "private daemon")

    def session(name):
        return next(s for s in f.snapshot() if s["name"] == name)

    def start_pane(name):
        if name != "default":
            f.cli("new", "--no-attach", name, "--", "/bin/sh", producer)
        pane = session(name)["windows"][0]["panes"][0]
        key = (session(name)["id"], pane["id"], pane["child_pid"])
        wait_for(lambda: f"load-ready-{key[2]}" in f.cli("save-buffer", key[1], "-"),
                 f"{name} drained its output", timeout=60)
        return key

    names = ["default", *(f"load-{number:02}" for number in range(1, 60))]
    before = {name: start_pane(name) for name in names}

    def history_digest(pane):
        history = f.cli("save-buffer", pane, "-", "--history")
        assert history.count("x" * 80) >= 1000, "expected a full history"
        return hashlib.sha256(history.encode()).hexdigest()

    histories = {pane: history_digest(pane) for _, pane, _ in before.values()}
    before_budget = f.socket.with_suffix(".fd-budget").read_text().strip()
    used, limit = map(int, before_budget.split())
    assert used < limit and limit > 256, before_budget

    # Separate executable paths make it possible to verify that the server
    # actually exec'd even when both binaries report the same version.
    replacement = f.root / "replacement-pmuxd"
    shutil.copy2(f.binaries / "pmuxd", replacement)
    f.env["PMUX_SERVER"] = str(replacement)
    consent = f.root / "load-consent.json"
    f.cli("session-config", "save", consent)
    start = time.monotonic()
    receipt = json.loads(f.cli("restart", "--daemon", "--stop-sessions", "--consented-config",
                               consent, "--worker", "--json", timeout=60).strip().splitlines()[-1])
    elapsed = time.monotonic() - start
    (f.root / "load-restart.log").write_text(json.dumps(receipt, indent=2))
    assert elapsed < limit, f"loaded hand-over took {elapsed:.1f}s (limit {limit}s)"
    assert [c["status"] for c in receipt["components"] if c["component"] == "daemon"] == ["updated_live"], receipt
    assert daemon.poll() is None, "the server exited instead of handing over"
    if os.uname().sysname == "Linux":
        # `ps -o comm=` gives only a shortened name on Linux.
        executable = os.readlink(f"/proc/{daemon.pid}/exe")
    else:
        executable = subprocess.check_output(["ps", "-p", str(daemon.pid), "-o", "comm="], text=True).strip()
    assert Path(executable).resolve() == replacement, executable
    after = {s["name"]: (s["id"], pane["id"], pane["child_pid"]) for s in f.snapshot()
             for pane in s["windows"][0]["panes"]}
    assert after == before, "session IDs, pane IDs or child PIDs changed"

    for _, pane, pid in after.values():
        assert history_digest(pane) == histories[pane], f"history changed in pane {pane}"
        f.cli("send", pane, "echo ready-after-$$", "--enter")
        wait_for(lambda: f"ready-after-{pid}" in f.cli("save-buffer", pane, "-"),
                 f"pane {pane} answers after the hand-over")
    f.cli("stop", timeout=60)
    assert daemon.wait(timeout=60) == 0, "the private daemon did not shut down cleanly"
    return {"case": "live-update-load", "sessions": len(before), "bytes_per_pane": lines * bytes_per_line,
            "session_ids_pane_ids_and_pids": "kept", "history_and_input": "kept",
            "initial_soft_limit": 256, "open_file_budget": before_budget,
            "handoff_seconds": round(elapsed, 2), "result": "PASS"}


def live_update_previous(f):
    """The update flow's restart, as a newer pmux runs it against a server one
    protocol generation behind: every request in that generation's shapes.
    Before the first bump the previous generation is this one, so a debug
    switch makes the CLI treat today's server as the older one."""
    daemon = f.daemon()
    f.cli("new", "--no-attach", "kept", "--", "/bin/sh", "-i")
    pane = next(s for s in f.snapshot() if s["name"] == "kept")["windows"][0]["panes"][0]
    pane_id, pid = pane["id"], pane["child_pid"]
    def screen():
        return f.cli("save-buffer", pane_id, "-")
    f.cli("send", pane_id, "echo before-$$", "--enter")
    wait_for(lambda: f"before-{pid}" in screen(), "output before the update")
    f.env["PMUX_TEST_PREVIOUS_GENERATION"] = "1"
    try:
        # Consent written and checked in the older server's shapes: ids,
        # names and spaces only.
        consent = f.root / "consent.json"
        f.cli("session-config", "save", consent)
        saved = json.loads(consent.read_text())
        assert sorted(name for name, _ in saved["owners"]) == sorted(s["name"] for s in f.snapshot()), saved
        assert saved["space"]["sessions"] == [], "the older server's layouts cannot be read"
        f.cli("session-config", "check", consent)
        # It is consent, not a backup: restore refuses it before changing anything.
        assert saved.get("consent_only") is True, saved
        before = sorted(s["name"] for s in f.snapshot())
        restore = subprocess.run([str(f.binaries / "pmux"), "--socket", str(f.socket), "session-config",
                                  "restore", str(consent)], env=f.env, cwd=f.root, text=True,
                                 capture_output=True, timeout=30)
        assert restore.returncode != 0 and "holds no session layouts" in restore.stderr, restore
        assert sorted(s["name"] for s in f.snapshot()) == before

        # The version check reads the older server in its shapes.
        daemon_report = json.loads(f.cli("versions"))["daemon"]
        assert daemon_report.get("generation") == 1 and daemon_report.get("pid"), daemon_report

        # A session started after the consent: nothing is stopped.
        f.cli("new", "--no-attach", "later", "--", "/bin/sh", "-i")
        refused = subprocess.run([str(f.binaries / "pmux"), "--socket", str(f.socket), "restart", "--daemon",
                                  "--stop-sessions", "--consented-config", str(consent), "--worker", "--json"],
                                 env=f.env, cwd=f.root, text=True, capture_output=True, timeout=30)
        assert refused.returncode != 0 and "changed since the configuration was saved" in refused.stderr, refused
        names = sorted(s["name"] for s in f.snapshot())
        assert "kept" in names and "later" in names, names
        os.kill(pid, 0)

        # Consent that covers every running session: the sessions go live to
        # the new server.
        consent = f.root / "consent-all.json"
        f.cli("session-config", "save", consent)
        receipt = json.loads(f.cli("restart", "--daemon", "--stop-sessions", "--consented-config", consent,
                                   "--worker", "--json").strip().splitlines()[-1])
    finally:
        f.env.pop("PMUX_TEST_PREVIOUS_GENERATION", None)
    daemon_steps = [c for c in receipt["components"] if c["component"] == "daemon"]
    assert [c["status"] for c in daemon_steps] == ["updated_live"], receipt
    assert daemon_steps[0].get("from_generation") == 1, "the update did not speak the previous generation"
    restored = [c for c in receipt["components"] if c["component"] == "restored_sessions"]
    current = next(s for s in f.snapshot() if s["name"] == "kept")["windows"][0]["panes"][0]
    assert current["id"] == pane_id and current["child_pid"] == pid, current
    os.kill(pid, 0)
    assert f"before-{pid}" in screen(), "the screen did not carry over"
    f.cli("send", pane_id, "echo after-$$", "--enter")
    wait_for(lambda: f"after-{pid}" in screen(), "input after the update")
    assert daemon.poll() is None, "the server process exited instead of exec'ing"

    # Restart without saving, in the older server's shapes: the consented
    # sessions end one by one, then the server stops only because nothing runs.
    f.env["PMUX_TEST_PREVIOUS_GENERATION"] = "1"
    try:
        consent = f.root / "consent-delete.json"
        f.cli("session-config", "save", consent)
        receipt = json.loads(f.cli("restart", "--daemon", "--stop-sessions", "--consented-config", consent,
                                   "--delete-consented-config", "--worker", "--json").strip().splitlines()[-1])
    finally:
        f.env.pop("PMUX_TEST_PREVIOUS_GENERATION", None)
    assert [c["status"] for c in receipt["components"] if c["component"] == "daemon"] == ["restarted"], receipt
    try:
        os.kill(pid, 0)
        raise AssertionError("the consented session's program outlived the restart without saving")
    except ProcessLookupError:
        pass
    assert not consent.exists(), "the consent file is removed with the sessions"
    return {"case": "live-update-previous", "versions": "previous", "changed": "refused, nothing stopped",
            "restart": "updated_live", "program": "kept", "screen": "kept", "restored": restored,
            "consent_restore": "refused", "delete": "consented sessions ended",
            "result": "PASS"}


def request_handoff(f, binary):
    """Send a live-update request for `binary` and return the server's answer."""
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(10)
        client.connect(str(f.socket))
        lines = client.makefile()
        def send(kind, request_id, **fields):
            client.sendall((json.dumps(dict(type=kind, version=1, request_id=request_id, **fields)) + "\n").encode())
            return json.loads(lines.readline())
        client_id = send("register_client", 1)["response"]["client_id"]
        return send("handoff_upgrade", 2, client_id=client_id, binary=str(binary))


def overlapping_up_crash(f):
    """Two `pmux up` calls that overlap wait for one daemon start; when it fails, both say why."""
    f.env["PMUX_SERVER"] = str(stand_in(f, "pmuxd-broken", (
        'echo "Error: accept control connection: Too many open files (os error 24)" >&2\n'
        'exit 1\n')))
    attempts = f.socket.with_suffix(".start-attempt")
    # While this lock is held, each caller's supervisor exits at once, so no
    # daemon starts until both callers have named their start.
    with f.socket.with_suffix(".login.lock").open("w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        callers = [subprocess.Popen([str(f.binaries / "pmux"), "--socket", str(f.socket), "up"], env=f.env,
                                    cwd=f.root, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                    start_new_session=True)
                   for _ in range(2)]
        f.children.extend(callers)
        wait_for(lambda: {line.split("-")[0] for line in attempts.read_text().split()}
                 >= {str(caller.pid) for caller in callers}, "both callers name their start")
    for caller in callers:
        _, stderr = caller.communicate(timeout=60)
        assert caller.returncode != 0, stderr
        assert "server exited during start — too many open files" in stderr, stderr
    wait_for(lambda: not processes_for(f.socket), "no supervisor left after both callers failed")
    # The last caller to report the crash retires it: the next start that
    # works does not tell it again.
    assert not f.socket.with_suffix(".crash.json").exists(), "the reported crash is still recorded"
    f.env["PMUX_SERVER"] = str(f.binaries / "pmuxd")
    up = subprocess.run([str(f.binaries / "pmux"), "--socket", str(f.socket), "up"], env=f.env, cwd=f.root,
                        text=True, capture_output=True, timeout=60)
    assert up.returncode == 0, up.stderr
    assert "started pmuxd" in up.stdout, up.stdout
    assert "too many open files" not in up.stdout + up.stderr, up.stderr
    return {"case": "up-overlap-crash", "callers": len(callers), "both_told": True,
            "next_start_quiet": True, "result": "PASS"}


def stand_in(f, name, body):
    """A stand-in pmuxd: a shell script with `body`, next to the real one."""
    path = f.root / name
    path.write_text("#!/bin/sh\nREAL=" + str(f.binaries / "pmuxd") + "\n" + body)
    path.chmod(0o755)
    return path


def live_session(f, name="live"):
    f.cli("new", "--no-attach", name, "--", "/bin/sh", "-i")
    pane = next(s for s in f.snapshot() if s["name"] == name)["windows"][0]["panes"][0]
    return pane["id"], pane["child_pid"]


def live_update_attach(f):
    daemon = f.daemon()
    pane_id, child_pid = live_session(f)
    before = f"before-{child_pid}".encode()
    after = f"after-{child_pid}".encode()
    f.cli("send", pane_id, "echo before-$$", "--enter")
    master, slave = os.openpty()
    with os.fdopen(master, "rb", buffering=0) as terminal, os.fdopen(slave, "rb") as tty:
        fcntl.ioctl(tty, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
        attach = subprocess.Popen([f.binaries / "pmux", "--socket", f.socket, "attach", "live"],
                                  cwd=f.root, env=f.env, stdin=tty, stdout=tty, stderr=tty,
                                  start_new_session=True)
        f.children.append(attach)

        def expect(marker):
            output = bytearray()
            deadline = time.monotonic() + 15
            while marker not in output:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([terminal], [], [], remaining)[0]:
                    raise AssertionError((marker, attach.poll(), output[-600:]))
                data = os.read(master, 65536)
                assert data, ("attach closed", attach.poll(), output[-600:])
                output.extend(data)

        expect(before)
        consent = f.root / "consent.json"
        f.cli("session-config", "save", consent)
        receipt = json.loads(f.cli("restart", "--daemon", "--stop-sessions", "--consented-config",
                                   consent, "--worker", "--json").strip().splitlines()[-1])
        assert any(c["component"] == "daemon" and c["status"] == "updated_live"
                   for c in receipt["components"]), receipt
        # This marker can only reach the terminal after the updated daemon is serving frames.
        f.cli("send", pane_id, "echo resumed-$$", "--enter")
        expect(f"resumed-{child_pid}".encode())
        os.write(master, b"echo after-$$\r")
        expect(after)
        assert f.request("server_info")["pid"] == daemon.pid
        os.write(master, b"\x1cd")
        assert attach.wait(timeout=10) == 0
        assert after.decode() in f.cli("save-buffer", pane_id, "-")
    return {"case": "live-update-attach", "pane": pane_id, "shell_pid": child_pid,
            "observed": after.decode(), "result": "PASS"}


def restored_after_crash(f, daemon, old_pid, name="live"):
    """The old server is gone; a normal restore brings the session back with a new program."""
    assert daemon.wait(timeout=20) != 0, "the server should exit when the live update cannot finish"
    f.cli("up", "--restore-workspace")
    session = wait_for(lambda: next(s for s in f.snapshot() if s["name"] == name), "restored session")
    new_pid = session["windows"][0]["panes"][0]["child_pid"]
    assert new_pid != old_pid, "a restore after a failed update must start the program again"
    return session


def live_update_fallbacks(f):
    # Pane logs on, as for a socket in the instance directory.
    f.env["PMUX_PANE_LOG"] = str(f.root / "pane-log.json")
    # 1. Probe refused: nothing changes.
    daemon = f.daemon()
    pane_id, pid = live_session(f)
    refuser = stand_in(f, "pmuxd-old", 'exit 1\n')
    answer = request_handoff(f, refuser)
    assert answer["status"] == "error" and "refused" in answer["error"]["message"], answer
    assert daemon.poll() is None
    current = next(s for s in f.snapshot() if s["name"] == "live")["windows"][0]["panes"][0]
    assert current["child_pid"] == pid
    f.cli("send", pane_id, "echo still-$$", "--enter")
    wait_for(lambda: f"still-{pid}" in f.cli("save-buffer", pane_id, "-"), "the pane still reads after a refusal")

    # 2. Exec fails: the binary answers the probe, then is gone. The pane's
    # scrollback must survive in the pane-log checkpoint for the restore.
    f.cli("send", pane_id, "echo kept-in-scrollback-$$", "--enter")
    wait_for(lambda: f"kept-in-scrollback-{pid}" in f.cli("save-buffer", pane_id, "-"), "the marker line")
    vanishing = stand_in(f, "pmuxd-vanishing",
                         'case " $* " in *" --handoff-probe "*) probe=1;; esac\nif [ -n "$probe" ]; then "$REAL" "$@"; rm -f "$0"; exit 0; fi\nexit 1\n')
    answer = request_handoff(f, vanishing)
    assert answer["status"] == "ok", answer
    session = restored_after_crash(f, daemon, pid)
    restored_pane = session["windows"][0]["panes"][0]["id"]
    history = f.cli("save-buffer", restored_pane, "-", "--history")
    assert f"kept-in-scrollback-{pid}" in history, history[-2000:]

    # 3. Import fails: the new server cannot read the record.
    f.cli("stop")
    daemon = f.daemon()
    pane_id, pid = live_session(f, "live-two")
    unreadable = stand_in(f, "pmuxd-unreadable",
                          'case " $* " in *" --handoff-probe "*) probe=1;; esac\nif [ -n "$probe" ]; then exec "$REAL" "$@"; fi\n'
                          'fd=; prev=; for a in "$@"; do [ "$prev" = "--handoff-fd" ] && fd=$a; prev=$a; done\n'
                          'eval "exec $fd<&-"\nexec "$REAL" "$@"\n')
    answer = request_handoff(f, unreadable)
    assert answer["status"] == "ok", answer
    restored_after_crash(f, daemon, pid, "live-two")
    return {"case": "live-update-fallbacks", "probe_refused": "unchanged", "exec_failed": "restored",
            "import_failed": "restored", "result": "PASS"}


def last_json(output):
    return json.loads(output.strip().splitlines()[-1])


def component(receipt, name):
    return [c for c in receipt["components"] if c["component"] == name]


def pane_of(f, name):
    return next(s for s in f.snapshot() if s["name"] == name)["windows"][0]["panes"][0]


def restart_hands_off(f):
    """A plain `pmux restart` with running sessions hands them to the new server."""
    f.daemon()
    first, first_pid = live_session(f)
    second, second_pid = live_session(f, "live-b")
    f.cli("send", first, "echo before-$$", "--enter")
    wait_for(lambda: f"before-{first_pid}" in f.cli("save-buffer", first, "-"), "output before the restart")
    receipt = last_json(f.cli("restart", "--json"))
    assert [c["status"] for c in component(receipt, "daemon")] == ["updated_live"], receipt
    sessions = component(receipt, "sessions")
    assert len(sessions) == 1, receipt
    assert sessions[0]["status"] == "kept", sessions
    assert sorted(sessions[0]["kept"]) == ["default", "live", "live-b"], sessions
    assert sessions[0]["restored"] == [] and sessions[0]["failed"] == [], sessions
    for name, pane_id, pid in (("live", first, first_pid), ("live-b", second, second_pid)):
        pane = pane_of(f, name)
        assert pane["id"] == pane_id and pane["child_pid"] == pid, pane
        os.kill(pid, 0)
    assert f"before-{first_pid}" in f.cli("save-buffer", first, "-"), "the scrollback did not carry over"
    f.cli("send", first, "echo after-$$", "--enter")
    wait_for(lambda: f"after-{first_pid}" in f.cli("save-buffer", first, "-"), "input after the restart")
    return {"case": "restart-hands-off", "daemon": "updated_live", "pids": "kept", "scrollback": "kept",
            "result": "PASS"}


def restart_falls_back(f):
    """When the new server refuses, the restart saves, stops and restores the sessions itself."""
    f.env["PMUX_PANE_LOG"] = str(f.root / "pane-log.json")
    refuser = stand_in(f, "pmuxd-refuses",
                       'case " $* " in *" --handoff-probe "*) exit 1;; esac\nexec "$REAL" "$@"\n')
    f.env["PMUX_SERVER"] = str(refuser)
    f.daemon()
    pane_id, pid = live_session(f)
    f.cli("send", pane_id, "echo kept-in-scrollback-$$", "--enter")
    wait_for(lambda: f"kept-in-scrollback-{pid}" in f.cli("save-buffer", pane_id, "-"), "the marker line")
    receipt = last_json(f.cli("restart", "--json"))
    statuses = [c["status"] for c in component(receipt, "daemon")]
    assert statuses == ["live_update_skipped", "restarted"], receipt
    assert "refused" in component(receipt, "daemon")[0]["detail"], receipt
    sessions = component(receipt, "sessions")
    assert len(sessions) == 1 and sessions[0]["status"] == "restored", receipt
    assert sessions[0]["kept"] == [] and sorted(sessions[0]["restored"]) == ["default", "live"] and sessions[0]["failed"] == [], sessions
    restored = pane_of(f, "live")
    assert restored["child_pid"] != pid, "a restore starts the program again"
    history = f.cli("save-buffer", restored["id"], "-", "--history")
    assert f"kept-in-scrollback-{pid}" in history, history[-2000:]
    return {"case": "restart-falls-back", "refused": "restored", "scrollback": "kept", "result": "PASS"}


def restart_previous(f):
    """A plain restart of a server one protocol generation behind: it is only
    handed over. When that server will not hand over, its sessions keep
    running and the restart is deferred, since its workspace cannot be read."""
    f.env["PMUX_PANE_LOG"] = str(f.root / "pane-log.json")
    daemon = f.daemon()
    pane_id, pid = live_session(f)
    f.env["PMUX_TEST_PREVIOUS_GENERATION"] = "1"
    try:
        receipt = last_json(f.cli("restart", "--json"))
    finally:
        f.env.pop("PMUX_TEST_PREVIOUS_GENERATION", None)
    daemon_steps = component(receipt, "daemon")
    assert [c["status"] for c in daemon_steps] == ["updated_live"], receipt
    assert daemon_steps[0].get("from_generation") == 1, receipt
    assert pane_of(f, "live")["child_pid"] == pid, "the program must keep running"
    assert daemon.poll() is None, "the server exited instead of exec'ing"
    f.cli("stop")
    daemon.wait(timeout=20)

    refuser = stand_in(f, "pmuxd-refuses",
                       'case " $* " in *" --handoff-probe "*) exit 1;; esac\nexec "$REAL" "$@"\n')
    f.env["PMUX_SERVER"] = str(refuser)
    daemon = f.daemon()
    # The server brings the stopped session back; its program is new.
    wait_for(lambda: any(s["name"] == "live" for s in f.snapshot()), "the restored session")
    pid = pane_of(f, "live")["child_pid"]
    f.env["PMUX_TEST_PREVIOUS_GENERATION"] = "1"
    try:
        receipt = last_json(f.cli("restart", "--json"))
    finally:
        f.env.pop("PMUX_TEST_PREVIOUS_GENERATION", None)
    daemon_steps = component(receipt, "daemon")
    assert [c["status"] for c in daemon_steps] == ["deferred"], receipt
    assert "older protocol" in daemon_steps[0]["detail"], receipt
    assert pane_of(f, "live")["child_pid"] == pid, "a refused older server keeps its sessions"
    os.kill(pid, 0)
    assert daemon.poll() is None, "nothing may stop the older server"
    return {"case": "restart-previous", "handed_over": "kept", "refused": "deferred", "result": "PASS"}


def restart_hand_off_timeout(f):
    """A hand-over that never answers fails closed within its deadline: the
    silent server has the pid a replacement would have, so it may still be
    taking over the panes, and it is left running with them."""
    f.env["PMUX_PANE_LOG"] = str(f.root / "pane-log.json")
    # The exec'd server hangs in place: the same process, named pmuxd with the
    # same arguments, holding the panes and the instance lock, never answering.
    # macOS's framework Python relaunches itself as Python.app and drops the
    # argv[0] it was given, and pmux stop only signals a process named pmuxd,
    # so exec that interpreter directly to keep the name.
    hang = ('import os, sys; '
            'app = os.path.join(sys.base_prefix, "Resources/Python.app/Contents/MacOS/Python"); '
            'os.execv(app if os.path.exists(app) else sys.executable, '
            '["pmuxd", "-c", "import time; time.sleep(600)"] + sys.argv[1:])')
    hangs = stand_in(f, "pmuxd-hangs",
                     f'case " $* " in *" --handoff-fd "*) exec python3 -c \'{hang}\' "$@";; esac\n'
                     'exec "$REAL" "$@"\n')
    f.env["PMUX_SERVER"] = str(hangs)
    f.env["PMUX_HANDOFF_WAIT_MS"] = "2000"
    # As a server from before the update standby: with one, the standby stops
    # a hung new server at the trial's deadline and rolls back instead.
    f.env["PMUX_TEST_UPDATE_FAULT"] = "no-standby"
    server = f.daemon()
    pane_id, pid = live_session(f)
    server_pid = int(wait_for(lambda: f.socket.with_suffix(".pid").read_text(), "pid file"))
    started = time.monotonic()
    receipt = last_json(f.cli("restart", "--json"))
    elapsed = time.monotonic() - started
    assert elapsed < 18, f"the restart took {elapsed:.1f}s"
    daemon = component(receipt, "daemon")
    assert [c["status"] for c in daemon] == ["live_update_failed", "failed"], receipt
    assert "did not answer in 2s" in daemon[0]["detail"], receipt
    assert "left running" in daemon[1]["detail"], receipt
    assert not component(receipt, "sessions"), "nothing was restored over the running server"
    # The silent server and the pane's program both still run.
    os.kill(server_pid, 0)
    os.kill(pid, 0)
    # This one never answers: the recovery the message names brings the
    # sessions back.
    assert "pmux stop" in daemon[1]["detail"] and "pmux up --restore-workspace" in daemon[1]["detail"], receipt
    f.cli("stop")
    wait_for(lambda: server.poll() is not None, "the silent server to stop")
    f.cli("up", "--restore-workspace")
    restored = wait_for(lambda: pane_of(f, "live"), "the restored session")
    assert restored["child_pid"] != pid, restored
    return {"case": "restart-hand-off-timeout", "failed_closed_within_s": round(elapsed, 1),
            "sessions": "left running", "recovery": "restored", "result": "PASS"}


def saved_workspace(f, *names):
    """A copy of the server's own checkpoint once it records `names`, as a
    restart would have saved it before trying the hand-over."""
    def checkpoint():
        for path in (f.root / "data/prismattyc/workspaces").glob("*/workspace.json"):
            saved = json.loads(path.read_text())
            if set(names) <= {session["name"] for session in saved["sessions"]}:
                return path.read_text()
        return None
    pending = f.root / "pending-workspace.json"
    pending.write_text(wait_for(checkpoint, f"a checkpoint naming {names}"))
    return pending


def restore_worker(f, pending, *extra):
    """Run the restart's detached restore step directly and read its receipt."""
    receipt = f.root / "restore-receipt.json"
    receipt.unlink(missing_ok=True)
    f.cli("restart", "--daemon", "--worker", "--restore-from", str(pending), "--receipt", str(receipt), *extra)
    return json.loads(receipt.read_text())


def restart_late_hand_off(f):
    """A hand-over that finishes after the restart stopped waiting is left running."""
    f.daemon()
    pane_id, pid = live_session(f)
    server_pid = int(wait_for(lambda: f.socket.with_suffix(".pid").read_text(), "pid file"))
    pending = saved_workspace(f, "live")
    saved = pending.read_text()
    answer = request_handoff(f, f.binaries / "pmuxd")
    assert answer["status"] == "ok", answer
    def new_server():
        try:
            return f.request("server_info")["pid"] == server_pid
        except (AssertionError, OSError):
            return False
    wait_for(new_server, "the new server")
    # On Unix the new server runs in the old process, so the lock holder has
    # the pid that accepted the hand-over; on Windows it is another process.
    for stuck in (server_pid, os.getpid()):
        pending.write_text(saved)
        report = restore_worker(f, pending, "--stuck-pid", str(stuck))
        daemon = component(report, "daemon")
        assert [c["status"] for c in daemon] == ["updated_live"], (stuck, report)
        assert "finished after the wait" in daemon[0]["detail"], report
        sessions = component(report, "sessions")
        assert len(sessions) == 1 and "live" in sessions[0]["kept"], report
        pane = pane_of(f, "live")
        assert pane["id"] == pane_id and pane["child_pid"] == pid, (stuck, pane)
        os.kill(pid, 0)
        assert f.request("server_info")["pid"] == server_pid, "the new server must keep running"
        assert not pending.exists(), "the saved copy is no longer needed"
    return {"case": "restart-late-hand-off", "same_pid": "kept", "other_pid": "kept", "pids": "kept",
            "result": "PASS"}


def restart_silent_hand_off(f):
    """The worker meets a server that holds the lock under the accepting pid
    and does not answer yet, as a new server still taking over the panes
    would. It is left running, and keeps its panes once it answers."""
    f.daemon()
    pane_id, pid = live_session(f)
    server_pid = int(wait_for(lambda: f.socket.with_suffix(".pid").read_text(), "pid file"))
    pending = saved_workspace(f, "live")
    # Silent from before the worker starts until after it has decided.
    os.kill(server_pid, signal.SIGSTOP)
    try:
        report = restore_worker(f, pending, "--stuck-pid", str(server_pid))
        os.kill(server_pid, 0)
    finally:
        os.kill(server_pid, signal.SIGCONT)
    daemon = component(report, "daemon")
    assert [c["status"] for c in daemon] == ["failed"], report
    assert "left running" in daemon[0]["detail"], report
    assert not component(report, "sessions"), report
    assert pending.exists(), "the saved copy stays for a manual restore"
    def answers():
        try:
            return f.request("server_info")["pid"] == server_pid
        except (AssertionError, OSError):
            return False
    wait_for(answers, "the server to answer again")
    pane = pane_of(f, "live")
    assert pane["id"] == pane_id and pane["child_pid"] == pid, pane
    os.kill(pid, 0)
    return {"case": "restart-silent-hand-off", "server": "left running", "pane": "kept",
            "result": "PASS"}


def restart_keeps_a_later_session(f):
    """The fallback stops the server only while it runs exactly the saved sessions."""
    f.daemon()
    pane_id, pid = live_session(f)
    pending = saved_workspace(f, "live")
    # Another client makes a session after the restart saved the sessions.
    late_id, late_pid = live_session(f, "late")
    report = restore_worker(f, pending)
    daemon = component(report, "daemon")
    assert [c["status"] for c in daemon] == ["deferred"], report
    assert "changed after they were saved" in daemon[0]["detail"], report
    for name, kept in (("live", pid), ("late", late_pid)):
        assert pane_of(f, name)["child_pid"] == kept, name
        os.kill(kept, 0)
    # Saved again with both, the same fallback stops and restores them all.
    pending = saved_workspace(f, "live", "late")
    report = restore_worker(f, pending)
    assert [c["status"] for c in component(report, "daemon")] == ["restarted"], report
    sessions = component(report, "sessions")
    assert len(sessions) == 1 and {"live", "late"} <= set(sessions[0]["restored"]), report
    assert pane_of(f, "late")["child_pid"] != late_pid, "a restore starts the program again"
    return {"case": "restart-keeps-a-later-session", "changed": "deferred", "unchanged": "restored",
            "result": "PASS"}


def live_update_launch_forms(f):
    """The first pane's program keeps its pid whether it was given after -- or positionally."""
    kept = []
    for form in (["/bin/sh", "-i"], ["--", "/bin/sh", "-i"]):
        daemon = f.spawn("pmuxd", "--socket", f.socket, *form)
        session = wait_for(lambda: f.snapshot()[0], "the first session")
        pane = session["windows"][0]["panes"][0]
        server_pid = int(wait_for(lambda: f.socket.with_suffix(".pid").read_text(), "pid file"))
        answer = request_handoff(f, f.binaries / "pmuxd")
        assert answer["status"] == "ok", answer
        def new_server():
            try:
                return f.request("server_info")["pid"] == server_pid
            except AssertionError:
                return False
        wait_for(new_server, "the new server")
        current = f.snapshot()[0]["windows"][0]["panes"][0]
        assert current["child_pid"] == pane["child_pid"], (form, pane, current)
        assert daemon.poll() is None, ("the server exited instead of exec'ing", form)
        kept.append(" ".join(form))
        f.cli("stop")
        daemon.wait(timeout=20)
    return {"case": "live-update-launch-forms", "kept": kept, "result": "PASS"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bins", type=Path, required=True)
    parser.add_argument("--case", choices=["single-instance", "concurrent", "foreground", "stable-replay", "reboot", "supervisor", "up-crash-restart", "crash-loop", "up-overlap-crash", "sigterm-save", "snapshots-cli", "crash-restore-login-off", "stale-save-set-aside", "stale-save-read-only", "stale-save-archived-space", "stale-save-fresh-retry", "adopt-gone-first-look", "new-install", "migration", "corrupt", "service", "live-update", "live-update-attach", "live-update-fallbacks", "live-update-launch-forms", "live-update-previous", "restart-hands-off", "restart-falls-back", "restart-hand-off-timeout", "restart-previous", "restart-late-hand-off", "restart-silent-hand-off", "restart-keeps-a-later-session", "live-update-load", "all"], default="all")
    parser.add_argument("--host", action="store_true")
    parser.add_argument("--handoff-limit", type=float, default=30,
                        help="seconds the loaded hand-over may take (live-update-load)")
    parser.add_argument("--out", type=Path)
    parser.add_argument("--capture", type=Path)
    args = parser.parse_args()
    bins = args.bins.resolve()
    for name in ([args.case] if args.case != "all" else ["single-instance", "concurrent", "foreground", "stable-replay", "reboot", "supervisor", "up-crash-restart", "crash-loop", "up-overlap-crash", "sigterm-save", "snapshots-cli", "crash-restore-login-off", "stale-save-set-aside", "stale-save-read-only", "stale-save-archived-space", "stale-save-fresh-retry", "adopt-gone-first-look", "new-install", "migration", "corrupt", "live-update", "live-update-attach", "live-update-fallbacks", "live-update-launch-forms", "live-update-previous", "restart-hands-off", "restart-falls-back", "restart-hand-off-timeout", "restart-previous", "restart-late-hand-off", "restart-silent-hand-off", "restart-keeps-a-later-session"]):
        with tempfile.TemporaryDirectory(prefix="plogin-", dir="/tmp") as directory:
            fixture = Fixture(bins, Path(directory).resolve())
            try:
                result = {"single-instance": lambda: single_instance(fixture),
                          "concurrent": lambda: concurrent_up(fixture), "foreground": lambda: foreground(fixture),
                          "stable-replay": lambda: stable_replay_command(fixture),
                          "reboot": lambda: reboot(fixture, args.host, args.capture),
                          "supervisor": lambda: supervisor(fixture), "new-install": lambda: new_install(fixture),
                          "up-crash-restart": lambda: up_crash_restart(fixture),
                          "crash-loop": lambda: crash_loop(fixture),
                          "up-overlap-crash": lambda: overlapping_up_crash(fixture),
                          "sigterm-save": lambda: sigterm_save(fixture),
                          "snapshots-cli": lambda: snapshots_cli(fixture),
                          "crash-restore-login-off": lambda: crash_restore_login_off(fixture),
                          "stale-save-set-aside": lambda: stale_save_set_aside(fixture),
                          "stale-save-read-only": lambda: stale_save_set_aside(fixture, read_only=True),
                          "stale-save-archived-space": lambda: stale_save_set_aside(fixture, archived=True),
                          "stale-save-fresh-retry": lambda: stale_save_set_aside(fixture, archived=True, fail_first_fresh=True),
                          "adopt-gone-first-look": lambda: adopted_daemon_gone_at_first_look(fixture),
                          "migration": lambda: migration(fixture, args.host),
                          "corrupt": lambda: corrupt_checkpoint(fixture), "service": lambda: service(fixture),
                          "live-update": lambda: live_update(fixture),
                          "live-update-load": lambda: live_update_load(fixture, args.handoff_limit),
                          "live-update-attach": lambda: live_update_attach(fixture),
                          "live-update-fallbacks": lambda: live_update_fallbacks(fixture),
                          "live-update-launch-forms": lambda: live_update_launch_forms(fixture),
                          "live-update-previous": lambda: live_update_previous(fixture),
                          "restart-hands-off": lambda: restart_hands_off(fixture),
                          "restart-falls-back": lambda: restart_falls_back(fixture),
                          "restart-hand-off-timeout": lambda: restart_hand_off_timeout(fixture),
                          "restart-previous": lambda: restart_previous(fixture),
                          "restart-late-hand-off": lambda: restart_late_hand_off(fixture),
                          "restart-silent-hand-off": lambda: restart_silent_hand_off(fixture),
                          "restart-keeps-a-later-session": lambda: restart_keeps_a_later_session(fixture)}[name]()
                print(json.dumps(result), flush=True)
            finally:
                if args.out:
                    destination = args.out / name
                    destination.mkdir(parents=True, exist_ok=True)
                    for log in fixture.root.glob("*.log"):
                        shutil.copy2(log, destination / log.name)
                fixture.close()


if __name__ == "__main__":
    main()
