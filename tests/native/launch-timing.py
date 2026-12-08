#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Measure how long the app takes to show its window and first frame.

Each run measures three cases on a private profile (its own home, config,
data and pmux socket), never the user's session:

- cold:   no pmux server is running when the app starts;
- warm:   a pmux server is already running when the app starts;
- second: with the warm app running (and the launch prompt that asks
          whether to restore saved sessions closed with Escape), the new-window key (Cmd+N on macOS,
          bound to Ctrl+Shift+M in the private profile so every platform's
          key input can press it) opens a second window in the same app.

The app prints launch milestones with PRISMATTYC_LAUNCH_TIMING=1. The drive
takes its own wall-clock time just before it spawns the app (or presses the
new-window key), so each figure covers everything the user waits for:

- to_main_ms:   spawn to the app's `main` (process start and loading);
- to_window_ms: spawn to the window existing and visible;
- to_frame_ms:  spawn to the window's first presented frame.

The profile turns the splash off, so the first frame is the terminal itself.

OUT gets result.json (every run and the medians), result.md (a table) and the
app and server logs.

  launch-timing.py --bins target/release --out DIR [--runs 5] [--key-relay DIR]
                   [--app-arg ARG ...]

--app-arg passes an argument to the app. Join an argument that starts with a
dash with `=`, as in --app-arg=--gpu for the GPU present.
"""
import argparse
import importlib.util
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location('update_progress_e2e', HERE / 'update-progress-e2e.py')
_drive = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_drive)
Keys, LineReader, EXE = _drive.Keys, _drive.LineReader, _drive.EXE
# (macOS key code, X keysym, Windows virtual key)
Keys.CODES['m'] = (46, 'm', 0x4D)

PREFIX = 'prismattyc-host: launch: '
UI = 'prismattyc-host: ui: '
CASES = ('cold', 'warm', 'second')
FIGURES = ('to_main_ms', 'to_window_ms', 'to_frame_ms')


def unix_ms():
    return time.time() * 1000.0


class Profile:
    """A private home, config and pmux socket for one run."""

    def __init__(self, bins, out, app_args=()):
        self.bins = bins
        self.app_args = list(app_args)
        self.out = out
        self.root = Path(tempfile.mkdtemp(prefix='plaunch-'))
        for name in ('home', 'config', 'data', 'state', 'runtime'):
            (self.root / name).mkdir(mode=0o700)
        self.config = self.root / 'config.toml'
        # The splash is off, so the first frame is the terminal itself, and
        # the new-window key is not taken by the splash.
        self.config.write_text('splash = false\nstart_at_login = false\nautomatic_update_checks = false\n'
                               'install_agent_skills = false\n'
                               + ('[mux]\nshell = "cmd.exe"\n' if os.name == 'nt' else '')
                               + '[keys]\nnew_window = "ctrl+shift+m"\n')
        env = {k: v for k, v in os.environ.items() if not k.startswith(('PMUX', 'PRISMATTYC_', 'XDG_'))}
        env.update(PRISMATTYC_CONFIG=str(self.config), PRISMATTYC_NO_AGENT_SKILLS='1',
                   PRISMATTYC_LAUNCH_TIMING='1', PRISMATTYC_UI_EVENTS='1',
                   PATH=str(bins) + os.pathsep + env['PATH'])
        if os.name == 'nt':
            env.update(USERPROFILE=str(self.root / 'home'), LOCALAPPDATA=str(self.root / 'data'),
                       APPDATA=str(self.root / 'config'))
            self.socket = []
        else:
            sock = self.root / 'runtime' / 'pmux.sock'
            env.update(HOME=str(self.root / 'home'), SHELL='/bin/sh', XDG_RUNTIME_DIR=str(self.root / 'runtime'),
                       XDG_CONFIG_HOME=str(self.root / 'config'), XDG_DATA_HOME=str(self.root / 'data'),
                       XDG_STATE_HOME=str(self.root / 'state'), PMUX_SOCKET=str(sock))
            self.socket = ['--socket', str(sock)]
        self.env = env

    def pmux(self, *words, check=True):
        result = subprocess.run([str(self.bins / ('pmux' + EXE)), *self.socket, *words], env=self.env,
                                cwd=self.root, capture_output=True, text=True, timeout=60)
        if check and result.returncode:
            raise AssertionError(f'pmux {" ".join(words)}: {result.stdout}{result.stderr}')
        return result

    def close(self):
        self.pmux('stop', check=False)
        shutil.rmtree(self.root, ignore_errors=True)


def launch(profile, log):
    """Spawn the app and return (process, reader, spawn time)."""
    started = unix_ms()
    app = subprocess.Popen([str(profile.bins / ('prismattyc-host' + EXE)), *profile.app_args],
                           env=profile.env, cwd=profile.root,
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors='replace')
    keep = lambda line: line.startswith((PREFIX, UI))
    return app, LineReader(app, log, keep), started


def milestones(reader, window, started, timeout=120):
    """Wait for `window`'s milestones and return the figures from `started`."""
    seen = {}
    while 'first_frame' not in seen:
        line = reader.await_line(lambda line: line.startswith(PREFIX),
                                 f'launch milestones for window {window}', timeout)
        event = json.loads(line[len(PREFIX):])
        if event['phase'] == 'main' or event['window'] == window:
            seen[event['phase']] = event['unix_ms']
    figures = {'to_window_ms': seen['window_created'] - started, 'to_frame_ms': seen['first_frame'] - started}
    if 'main' in seen:
        figures['to_main_ms'] = seen['main'] - started
    return figures


def modal(reader, timeout=30):
    """The modal the app last reported, from its UI change lines. The first
    line follows the first frame, so wait until there is one."""
    deadline = time.monotonic() + timeout
    while not any(line.startswith(UI) for line in reader.kept):
        assert time.monotonic() < deadline, 'no UI change line from the app'
        time.sleep(0.02)
    for line in reversed(reader.kept):
        if line.startswith(UI):
            return json.loads(line[len(UI):])['ui'].get('modal')
    return None


def dismiss_modal(reader, keys):
    """A launch with saved sessions asks whether to restore them, and that
    prompt takes keys. Close it with Escape before the new-window key."""
    if modal(reader) is None:
        return
    keys.press('Escape')
    reader.await_line(lambda line: line.startswith(UI) and json.loads(line[len(UI):])['ui'].get('modal') is None,
                      'the launch prompt closed', 30)


def stop(app, reader):
    if app.poll() is None:
        app.terminate()
        try:
            app.wait(10)
        except subprocess.TimeoutExpired:
            app.kill()
            app.wait()
    reader.thread.join(10)


def one_run(bins, out, index, relay, app_args):
    run = {}
    # Cold: no server is running.
    profile = Profile(bins, out, app_args)
    try:
        app, reader, started = launch(profile, out / f'run{index}-cold-host.log')
        try:
            run['cold'] = milestones(reader, 1, started)
        finally:
            stop(app, reader)
    finally:
        profile.close()
    # Warm, then the second window.
    profile = Profile(bins, out, app_args)
    try:
        profile.pmux('up')
        app, reader, started = launch(profile, out / f'run{index}-warm-host.log')
        keys = None
        try:
            run['warm'] = milestones(reader, 1, started)
            keys = Keys(app.pid, relay)
            run['warm_prompt'] = modal(reader)
            dismiss_modal(reader, keys)
            asked = unix_ms()
            keys.press('m', ctrl=True, shift=True)
            run['second'] = milestones(reader, 2, asked)
        finally:
            if keys:
                keys.close()
            stop(app, reader)
    finally:
        profile.close()
    return run


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--bins', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--runs', type=int, default=5)
    parser.add_argument('--key-relay', type=Path, help='send keys through a relay (macOS guest)')
    parser.add_argument('--app-arg', action='append', default=[], help='an argument for the app (repeatable)')
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    bins = args.bins.resolve()
    runs = []
    for index in range(1, args.runs + 1):
        runs.append(one_run(bins, out, index, args.key_relay, args.app_arg))
        print(f'run {index}: {json.dumps(runs[-1])}', flush=True)
    medians = {case: {figure: round(statistics.median(run[case][figure] for run in runs), 1)
                      for figure in FIGURES if all(figure in run[case] for run in runs)}
               for case in CASES}
    result = {'platform': platform.platform(), 'machine': platform.machine(), 'runs': runs,
              'medians': medians}
    (out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    rows = ['| Case | Spawn to main (ms) | Spawn to window (ms) | Spawn to first frame (ms) |',
            '| --- | ---: | ---: | ---: |']
    for case in CASES:
        values = medians[case]
        rows.append(f'| {case} | {values.get("to_main_ms", "-")} | {values["to_window_ms"]} | '
                    f'{values["to_frame_ms"]} |')
    table = '\n'.join(rows)
    (out / 'result.md').write_text(f'Median of {args.runs} runs on {result["platform"]}\n\n{table}\n')
    print(table)
    return 0


if __name__ == '__main__':
    sys.exit(main())
