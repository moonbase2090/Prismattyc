#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Terminal keys resolve through the keymap's terminal context, in a real window.

The app runs `cat > received` in its pane on a raw terminal, so every byte
the program gets is in the file `received` at once. The config moves the selection mark from Ctrl+Space
to Ctrl+Alt+M with [key_contexts.terminal] and adds a [[key_sends]] chord.
The drive then checks, with the app's render status and the received bytes:

- Ctrl+Space no longer marks; it reaches the program as NUL.
- Ctrl+Alt+M marks (keyboard select on), Shift+Right extends, Escape clears.
- The find fallback Ctrl+Shift+/ opens find; Escape closes it.
- Ctrl+Alt+X sends its configured bytes to the program.
- line_start, moved to Ctrl+Alt+A, sends the shell's Ctrl+A on any platform.

Keys go to the host process (macOS) or its X11 window (Linux, under Xvfb).

Usage: terminal-keys-e2e.py --bins DIR --out DIR
"""
import argparse
import ctypes
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

MAC = sys.platform == 'darwin'
MAC_CODES = {'space': 49, 'm': 46, 'x': 7, 'a': 0, 'Right': 124, 'Escape': 53, 'slash': 44}
MAC_FLAGS = {'shift': 1 << 17, 'ctrl': 1 << 18, 'alt': 1 << 19}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bins', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    args = parser.parse_args()
    bins, out = args.bins.resolve(), args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    runtime = Path(tempfile.mkdtemp(prefix='ptkeys-', dir='/tmp'))
    for name in ('home', 'config', 'data', 'state', 'project'):
        (out / name).mkdir()
    received = out / 'received'
    config = out / 'config.toml'
    config.write_text(
        'splash = false\nstart_at_login = false\nautomatic_update_checks = false\n'
        'install_agent_skills = false\nspace_startup = "fresh"\n'
        '[key_contexts.terminal]\n'
        'line_start = "ctrl+alt+a"\n'
        'mark = [{ chord = "ctrl+alt+m", when = "!guest_alt_screen" }]\n'
        '[[key_sends]]\nchord = "ctrl+alt+x"\nbytes = "sent-by-chord"\n')
    env = {k: v for k, v in os.environ.items() if not k.startswith(('PMUX', 'PRISMATTYC_', 'XDG_'))}
    env.update(HOME=str(out / 'home'), SHELL='/bin/sh',
               PATH=f'{bins}:/usr/bin:/bin:/usr/sbin:/sbin',
               PMUX_SOCKET=str(runtime / 'pmux.sock'), XDG_RUNTIME_DIR=str(runtime),
               XDG_DATA_HOME=str(out / 'data'), XDG_CONFIG_HOME=str(out / 'config'),
               XDG_STATE_HOME=str(out / 'state'), PRISMATTYC_CONFIG=str(config),
               PRISMATTYC_NO_AGENT_SKILLS='1', PRISMATTYC_DUMP_PRESENT=str(out / 'present.png'),
               PRISMATTYC_E2E_WINDOW_CELLS='100x30')
    result = {'status': 'FAIL', 'platform': sys.platform, 'checks': []}
    host = None

    def status():
        p = subprocess.run([str(bins / 'pmux'), '--socket', env['PMUX_SOCKET'], 'render-status', '--json'],
                           env=env, capture_output=True, text=True, timeout=30)
        return json.loads(p.stdout)['windows'][0]

    def keys_state():
        return status()['keys']

    def wait(probe, label, timeout=30):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            try:
                value = probe()
                if value:
                    return value
            except (OSError, KeyError, ValueError, TypeError, IndexError):
                pass
            time.sleep(.2)
        raise AssertionError('timeout: ' + label)

    if MAC:
        cg = ctypes.cdll.LoadLibrary('/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices')
        cf = ctypes.cdll.LoadLibrary('/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation')
        cg.CGEventCreateKeyboardEvent.restype = ctypes.c_void_p
        cg.CGEventCreateKeyboardEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint16, ctypes.c_bool]
        cg.CGEventSetFlags.argtypes = [ctypes.c_void_p, ctypes.c_uint64]
        cg.CGEventPostToPid.argtypes = [ctypes.c_int, ctypes.c_void_p]
        cf.CFRelease.argtypes = [ctypes.c_void_p]

    def key(name, mods=()):
        if MAC:
            flags = 0
            for mod in mods:
                flags |= MAC_FLAGS[mod]
            for pressed in (True, False):
                event = cg.CGEventCreateKeyboardEvent(None, MAC_CODES[name], pressed)
                cg.CGEventSetFlags(event, flags)
                cg.CGEventPostToPid(host.pid, event)
                cf.CFRelease(event)
        else:
            subprocess.run(['xdotool', 'key', '--clearmodifiers', '+'.join([*mods, name])],
                           check=True, env=env)
        time.sleep(.4)

    def got():
        return received.read_bytes() if received.exists() else b''

    def record(check):
        result['checks'].append(check)
        print('PASS ' + check, flush=True)

    try:
        host = subprocess.Popen([str(bins / 'prismattyc-host'), '/bin/sh', '-c', f'stty raw -echo; exec cat > {received}'],
                                env=env, cwd=out / 'project', stdout=open(out / 'host.log', 'w'),
                                stderr=subprocess.STDOUT, start_new_session=True)
        wait(lambda: (out / 'present.png').exists(), 'first frame', timeout=60)
        if not MAC:
            wid = wait(lambda: subprocess.run(['xdotool', 'search', '--onlyvisible', '--pid', str(host.pid)],
                                              capture_output=True, text=True, env=env).stdout.split()[-1],
                       'host window')
            subprocess.run(['xdotool', 'windowactivate', '--sync', wid], env=env)
            subprocess.run(['xdotool', 'windowfocus', '--sync', wid], env=env)
        wait(lambda: received.exists(), 'program started')
        state = wait(keys_state, 'keys status')
        assert not state['warnings'], state

        key('space', ('ctrl',))
        wait(lambda: b'\x00' in got(), 'Ctrl+Space reaches the program')
        assert not keys_state()['keyboard_select'], 'the moved mark key no longer marks'
        record('Ctrl+Space reaches the program as NUL once mark moved to Ctrl+Alt+M')

        key('m', ('ctrl', 'alt'))
        wait(lambda: keys_state()['keyboard_select'], 'Ctrl+Alt+M marks')
        key('Right', ('shift',))
        wait(lambda: keys_state()['selection'], 'Shift+Right extends the selection')
        key('Escape')
        wait(lambda: not keys_state()['selection'] and not keys_state()['keyboard_select'], 'Escape clears')
        record('Ctrl+Alt+M marks, Shift+Right extends, Escape clears (terminal context)')

        key('slash', ('ctrl', 'shift'))
        wait(lambda: keys_state()['find_active'], 'the find fallback opens find')
        key('Escape')
        wait(lambda: not keys_state()['find_active'], 'Escape closes find')
        record('Ctrl+Shift+/ opens find through the terminal context')

        key('x', ('ctrl', 'alt'))
        wait(lambda: b'sent-by-chord' in got(), 'the key send reaches the program')
        record('Ctrl+Alt+X sends its [[key_sends]] bytes to the program')

        before = len(got())
        key('a', ('ctrl', 'alt'))
        wait(lambda: b'\x01' in got()[before:], 'line_start sends Ctrl+A')
        record('Ctrl+Alt+A, bound to line_start, sends Ctrl+A to the program')
        result['status'] = 'PASS'
    finally:
        (out / 'result.json').write_text(json.dumps(result, indent=2))
        if host:
            host.terminate()
            try:
                host.wait(10)
            except subprocess.TimeoutExpired:
                host.kill()
        subprocess.run([str(bins / 'pmux'), '--socket', env['PMUX_SOCKET'], 'stop'],
                       env=env, capture_output=True, timeout=30)
    print('TERMINAL_KEYS_COMPLETE: ' + result['status'], flush=True)


if __name__ == '__main__':
    main()
