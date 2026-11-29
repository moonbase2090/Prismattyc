#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Drive Go to directory in a real window and capture its frames.

The drive starts a private daemon and one session, `work`, whose shell
starts in PROJECT. PROJECT holds the folders `alpha`, `beta` (with
`beta/inner`) and `.hidden`, and a file. It opens the app on `work`, then:

1. presses Ctrl+Shift+G and waits for the listing of PROJECT: four rows
   (`.`, `..`, `alpha/`, `beta/`), the hidden folder and the file left out;
2. types `b` and waits for one row (`beta/`);
3. presses Tab and waits for the listing of `beta`: three rows, one level
   deeper;
4. presses Enter on the first row (`.`, the folder being listed) and waits
   for the picker to close. A new session must then exist whose pane's
   working directory, as the pmux server reports it, is PROJECT/beta, and
   whose shell prints that folder;
5. opens the picker again and closes it with Escape.

Waits are on the app's change lines (PRISMATTYC_UI_EVENTS=1), which carry
the picker's row count, depth and loading state, never on fixed time.
Captures go to OUT: picker-open.png, picker-filtered.png, picker-beta.png
and after-open.png, each the frame the app presented
(PRISMATTYC_DUMP_PRESENT), and with --screenshots the whole screen too.

  dir-picker-e2e.py --bins target/release --out DIR [--key-relay DIR] [--screenshots]
"""
import argparse
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location('update_progress_e2e', HERE / 'update-progress-e2e.py')
_drive = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_drive)
Keys, LineReader, EXE = _drive.Keys, _drive.LineReader, _drive.EXE

UI = 'prismattyc-host: ui: '
# Each name maps to (macOS key code, X keysym, Windows virtual key).
Keys.CODES.update({'g': (5, 'g', 0x47), 'b': (11, 'b', 0x42), 'e': (14, 'e', 0x45), 'Tab': (48, 'Tab', 0x09)})
WINDOW_CELLS = '112x34'


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--bins', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--key-relay', type=Path)
    parser.add_argument('--screenshots', action='store_true', help='also capture the whole screen')
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    frames = out / 'frames'
    frames.mkdir()
    for name in ('home', 'config', 'data', 'state'):
        (out / name).mkdir()
    project = out / 'project'
    for folder in ('alpha', 'beta/inner', '.hidden'):
        (project / folder).mkdir(parents=True)
    (project / 'README').write_text('not a folder\n')
    bins = args.bins.resolve()
    runtime = Path(tempfile.mkdtemp(prefix='pdir-'))
    config = out / 'config.toml'
    config.write_text('splash = false\nstart_at_login = false\nautomatic_update_checks = false\n'
                      'install_agent_skills = false\nchrome_style = "graphite"\nsession_naming = "auto"\n'
                      + ('[mux]\nshell = "cmd.exe"\n' if os.name == 'nt' else ''))
    env = {k: v for k, v in os.environ.items() if not k.startswith(('PMUX', 'PRISMATTYC_', 'XDG_'))}
    socket_path = None if os.name == 'nt' else runtime / 'prismattyc' / 'pmux.sock'
    if socket_path:
        socket_path.parent.mkdir(mode=0o700)
    env.update(PMUX=str(bins / ('pmux' + EXE)), PRISMATTYC_CONFIG=str(config), PRISMATTYC_NO_AGENT_SKILLS='1',
               PRISMATTYC_UI_EVENTS='1', PRISMATTYC_DUMP_PRESENT=str(frames / 'frame-{seq}.png'),
               PRISMATTYC_E2E_WINDOW_CELLS=WINDOW_CELLS)
    if socket_path:
        env['PMUX_SOCKET'] = str(socket_path)
    if os.name == 'nt':
        env.update(USERPROFILE=str(out / 'home'), LOCALAPPDATA=str(out / 'data'), APPDATA=str(out / 'config'))
    else:
        env.update(HOME=str(out / 'home'), SHELL='/bin/sh', XDG_RUNTIME_DIR=str(runtime),
                   XDG_DATA_HOME=str(out / 'data'), XDG_CONFIG_HOME=str(out / 'config'),
                   XDG_STATE_HOME=str(out / 'state'))
    env['PATH'] = str(bins) + os.pathsep + env['PATH']
    result = {'status': 'FAIL', 'platform': sys.platform, 'checks': []}
    owned, readers = [], []
    keys = app = None

    def cli(*words, timeout=60):
        socket = ['--socket', str(socket_path)] if socket_path else []
        p = subprocess.run([str(bins / ('pmux' + EXE)), *socket, *words], env=env, cwd=project,
                           capture_output=True, text=True, timeout=timeout)
        if p.returncode:
            raise AssertionError(f'pmux {" ".join(words)} exited {p.returncode}: {p.stdout}{p.stderr}')
        return p.stdout

    def record(check):
        result['checks'].append(check)
        print('PASS ' + check, flush=True)

    def change(test, label, timeout=60):
        line = app.await_line(lambda line: line.startswith(UI) and test(json.loads(line[len(UI):])['ui']),
                              label, timeout)
        return json.loads(line[len(UI):])

    def picker(test):
        """A change line whose picker state is loaded and passes `test`."""
        def check(ui):
            state = ui.get('dir_picker')
            return ui.get('modal') == 'directory picker' and state is not None \
                and not state['loading'] and test(state)
        return check

    def capture(name, seq):
        shutil.copy(frames / f'frame-{seq:06d}.png', out / f'{name}.png')
        if not args.screenshots:
            return
        path = out / f'screen-{name}.png'
        if args.key_relay:
            request = (json.dumps({'snap': name}) + '\n').encode()
            assert os.write(keys.requests, request) == len(request), f'short relay write for {name}'
            keys._await_ack(name)
        elif sys.platform == 'darwin':
            subprocess.run(['screencapture', '-x', str(path)], check=True, timeout=60)
        elif sys.platform.startswith('linux'):
            subprocess.run(['import', '-window', 'root', str(path)], check=True, timeout=60)

    def await_text(session, pane, needle):
        """Wait until the pane shows `needle`, through a watching attach."""
        socket = ['--socket', str(socket_path)] if socket_path else []
        watch = subprocess.Popen([str(bins / ('pmux' + EXE)), *socket, 'attach', session, '--watch', '--json',
                                  '--pane', pane], env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                 text=True, errors='replace')
        reader = LineReader(watch, out / 'watch.log', lambda line: needle in line)
        try:
            reader.await_line(lambda line: needle in line, f'{needle!r} in the pane', 60)
        finally:
            watch.terminate()
            watch.wait(10)
            reader.thread.join(10)

    def sessions():
        return {line.split()[1] for line in cli('ls').splitlines() if line.startswith('session ')}

    def pane_of(session):
        block = next(block for block in cli('ls').split('session ')[1:] if block.split()[0] == session)
        return next(line.strip().split()[1] for line in block.splitlines() if line.strip().startswith('pane '))

    try:
        socket = ['--socket', str(socket_path)] if socket_path else []
        daemon = subprocess.Popen([str(bins / ('pmuxd' + EXE)), *socket], env=env, cwd=project,
                                  stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors='replace')
        owned.append(daemon)
        daemon_out = LineReader(daemon, out / 'daemon.log', lambda line: True)
        readers.append(daemon_out)
        daemon_out.await_line(lambda line: line.strip().endswith('pmux.sock'), 'daemon socket line', 60)
        cli('new', '--no-attach', 'work')
        before = sessions()
        host = subprocess.Popen([str(bins / ('prismattyc-host' + EXE)), '--no-splash', '--attach-session', 'work'],
                                env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                                errors='replace')
        owned.append(host)
        app = LineReader(host, out / 'host.log', lambda line: line.startswith(UI))
        readers.append(app)
        change(lambda ui: ui.get('modal') is None, 'first presented frame')
        keys = Keys(host.pid, args.key_relay)

        keys.press('g', ctrl=True, shift=True)
        opened = change(picker(lambda state: state['rows'] == 4), 'listing of the project')
        capture('picker-open', opened['seq'])
        depth = opened['ui']['dir_picker']['depth']
        record('Ctrl+Shift+G lists the pane folder: ., .., alpha/, beta/ (no hidden folder, no file)')

        keys.press('b')
        filtered = change(picker(lambda state: state['rows'] == 1), 'filtered to beta')
        capture('picker-filtered', filtered['seq'])
        record('typing "b" leaves one row, beta/')

        keys.press('Tab')
        inside = change(picker(lambda state: state['rows'] == 3 and state['depth'] == depth + 1), 'listing of beta')
        capture('picker-beta', inside['seq'])
        record('Tab opens beta: ., .., inner/ one level deeper')

        keys.press('Return')
        closed = change(lambda ui: ui.get('modal') is None, 'picker closed after Enter')
        new = sorted(sessions() - before)
        assert len(new) == 1, f'expected one new session, got {new}'
        pane = pane_of(new[0])
        reply = json.loads(cli('dir', 'list', '--pane', pane))
        where = Path(reply['listing']['path']).resolve()
        assert where == (project / 'beta').resolve(), reply
        assert [entry['name'] for entry in reply['listing']['entries']] == ['inner'], reply
        # The new tab's shell prints where it is; capture the frame after.
        cli('send', pane, 'cd' if os.name == 'nt' else 'pwd', '--enter')
        await_text(new[0], pane, 'beta')
        record(f'Enter opened session {new[0]} whose pane works in project/beta')

        # Reopening the picker gives a change line; the frame just before it
        # shows the new tab after its shell printed its folder.
        keys.press('g', ctrl=True, shift=True)
        reopened = change(lambda ui: ui.get('modal') == 'directory picker', 'picker open again')
        capture('after-open', reopened['seq'] - 1)
        change(picker(lambda state: True), 'picker listed again')
        keys.press('Escape')
        change(lambda ui: ui.get('modal') is None, 'picker closed by Escape')
        assert sessions() == before | set(new), 'Escape must not open anything'
        record('Escape closes the picker without opening a terminal')
        result['status'] = 'PASS'
    except Exception as error:
        result['error'] = f'{type(error).__name__}: {error}'
        print('FAIL ' + result['error'], flush=True)
    finally:
        if keys:
            keys.close()
        for process in owned:
            if process.poll() is None:
                process.terminate()
        for process in owned:
            try:
                process.wait(10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        for reader in readers:
            reader.thread.join(10)
        (out / 'result.json').write_text(json.dumps(result, indent=2))
        shutil.rmtree(runtime, ignore_errors=True)
    print(json.dumps({k: result[k] for k in ('status', 'platform')}))
    return 0 if result['status'] == 'PASS' else 1


if __name__ == '__main__':
    sys.exit(main())
