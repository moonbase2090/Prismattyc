#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Drive key capture in Settings > Keybindings in a real Linux X11 window.

`find` is bound to ctrl+shift+f in the config. The drive opens Settings,
goes to Keybindings, opens `find`, and starts capture on its first entry.
It captures three frames:

- capture-prompt.png: the capture prompt, with its Esc hint;
- capture-refused.png: after a plain `a`, the reason it was refused;
- capture-unbindable.png: after Ctrl+Play/Pause, which has no chord name;
- capture-cancelled.png: after Escape, the entry shows ctrl+shift+f again.

It then closes the editor and checks the config file is unchanged.

  settings-key-capture-e2e.py --bins target/debug --out DIR --revision SHA
"""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

CAPTURING = "1: press a chord"
PROMPT = "Esc cancels. Enter and Escape bind with Ctrl, Alt or Super."
REFUSED = "a needs Ctrl, Alt or Super. Esc cancels."
UNBINDABLE = "This key can't be bound. Esc cancels."
ENTRY = "1: ctrl+shift+f"


def exercise(bins, out, scratch, revision):
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(("PMUX", "PRISMATTYC_", "XDG_"))}
    config = scratch / "config.toml"
    config.write_text(
        'chrome_style = "graphite"\nsettings_panel = true\nsplash = false\n'
        'start_at_login = false\nautomatic_update_checks = false\n'
        'install_agent_skills = false\nspace_startup = "fresh"\nreduced_motion = true\n'
        '[keys]\nspace_settings = "ctrl+shift+i"\nfind = ["ctrl+shift+f"]\n'
    )
    initial_config = config.read_bytes()
    for directory in ("home", "config", "data", "state", "run"):
        (scratch / directory).mkdir(mode=0o700)
    env.update(HOME=str(scratch / "home"), SHELL="/bin/sh", PS1="demo> ",
               XDG_CONFIG_HOME=str(scratch / "config"), XDG_DATA_HOME=str(scratch / "data"),
               XDG_STATE_HOME=str(scratch / "state"), XDG_RUNTIME_DIR=str(scratch / "run"),
               PMUX_SOCKET=str(scratch / "run" / "pmux.sock"),
               PRISMATTYC_CONFIG=str(config), PRISMATTYC_NO_AGENT_SKILLS="1",
               PRISMATTYC_E2E_WINDOW_CELLS="128x34",
               PATH=f"{bins}:/usr/bin:/bin", WINIT_UNIX_BACKEND="x11")

    def run(args, *, check=True):
        return subprocess.run(args, env=env, cwd=scratch, capture_output=True,
                              text=True, check=check, timeout=15)

    def cli(*args, check=True):
        return run([bins / "pmux", "--socket", env["PMUX_SOCKET"], *args], check=check)

    def wait(probe, description):
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            assert host.poll() is None, "the application exited"
            if value := probe():
                return value
            time.sleep(0.05)
        raise AssertionError(f"Timed out waiting for {description}: {json.dumps(panel())}")

    def window():
        reply = cli("render-status", "--json", check=False)
        if reply.returncode:
            return {}
        status = json.loads(reply.stdout)
        assert status["host_pid"] == host.pid, "unexpected host"
        assert status["host_git_hash"] == revision[:12], status["host_git_hash"]
        return status["windows"][0] if status["windows"] else {}

    def panel():
        return window().get("settings_details") or {}

    def labels():
        return [row["label"] for row in panel().get("rows", [])]

    def capturing(detail):
        """The capturing row shows `detail` in its detail column."""
        return any(row["label"] == CAPTURING and row["detail"] == detail
                   for row in panel().get("rows", []))

    def key(name):
        run(["xdotool", "key", "--clearmodifiers", name])

    def selected_label():
        details = panel()
        rows = details.get("rows", [])
        index = details.get("selected")
        return rows[index]["label"] if isinstance(index, int) and index < len(rows) else None

    def select(label):
        """Move the keyboard selection down to the row named `label`."""
        for _ in range(len(panel().get("rows", [])) + 1):
            current = selected_label()
            if current == label:
                return
            key("Down")
            wait(lambda: selected_label() != current, f"the selection to move past {current!r}")
        raise AssertionError(f"no row {label!r}: {labels()}")

    def capture(name):
        run(["import", "-window", wid, out / f"{name}.png"])

    host = None
    with (out / "host.log").open("wb") as log:
        try:
            cli("up")
            cli("new", "--no-attach", "work", "--", "/bin/sh")
            host = subprocess.Popen([bins / "prismattyc-host", "--attach-session", "work"],
                                    env=env, cwd=scratch, stdout=log, stderr=subprocess.STDOUT)
            wait(lambda: window().get("server") == "running", "running server and owned frame")
            wid = wait(lambda: run(["xdotool", "search", "--onlyvisible", "--pid", str(host.pid)],
                                   check=False).stdout.strip(), "application window").splitlines()[-1]
            run(["xdotool", "windowactivate", "--sync", wid])

            key("ctrl+shift+i")
            wait(lambda: panel().get("title") == "SETTINGS — Appearance", "Settings")
            for _ in range(2):
                key("Left")
            wait(lambda: panel().get("title") == "SETTINGS — Keybindings", "Keybindings")
            select("find")
            key("Return")
            wait(lambda: ENTRY in labels(), "the find editor")
            select(ENTRY)
            key("Return")
            wait(lambda: capturing(PROMPT), "the capture prompt")
            capture("capture-prompt")
            print("PASS Enter on the entry starts capture with an Esc hint")

            key("a")
            wait(lambda: capturing(REFUSED), "the refusal for a plain a")
            capture("capture-refused")
            print("PASS a plain letter is refused with the reason, and capture continues")

            # A media key has no chord name; it must be refused, not bound as
            # another chord.
            key("ctrl+XF86AudioPlay")
            wait(lambda: capturing(UNBINDABLE), "the refusal for Ctrl+Play/Pause")
            capture("capture-unbindable")
            print("PASS Ctrl+Play/Pause is refused, not bound as another chord")

            key("Escape")
            wait(lambda: ENTRY in labels() and CAPTURING not in labels(),
                 "capture cancelled with the old entry")
            capture("capture-cancelled")
            print("PASS Escape cancels capture and the entry is still ctrl+shift+f")

            key("Escape")
            wait(lambda: ENTRY not in labels(), "the editor closed")
            assert config.read_bytes() == initial_config, "the config changed"
            print("PASS the config file is unchanged")
        finally:
            if host is not None and host.poll() is None:
                host.terminate()
                host.wait(timeout=10)
            cli("stop", check=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--bins", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--revision", required=True)
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix="pcap-", dir="/tmp") as scratch:
        exercise(args.bins.resolve(), out, Path(scratch), args.revision)
    print(json.dumps({"status": "PASS"}))


if __name__ == "__main__":
    main()
