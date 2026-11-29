#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Overlay keys resolve through the keymap's overlay contexts, in a real window.

The config moves `cancel` from Escape to Ctrl+Alt+Q in [key_contexts.palette],
[key_contexts.find] and [key_contexts.overview]. For the command palette,
find and the tab overview, the drive checks with the app's render status:

- the global chord opens the overlay, and the status's context stack names
  it on top;
- Escape no longer closes it;
- a typed letter still reaches its query;
- Ctrl+Alt+Q closes it, and the stack is the terminal alone again.

Keys go to the host process (macOS) or its X11 window (Linux, under Xvfb).

Usage: overlay-keys-e2e.py --bins DIR --out DIR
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
MAC_CODES = {'p': 35, 'f': 3, 'g': 5, 'q': 12, 'x': 7, 'y': 16, 'z': 6, 'Escape': 53}
MAC_FLAGS = {'shift': 1 << 17, 'ctrl': 1 << 18, 'alt': 1 << 19}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bins', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    args = parser.parse_args()
    bins, out = args.bins.resolve(), args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    runtime = Path(tempfile.mkdtemp(prefix='ptovl-', dir='/tmp'))
    for name in ('home', 'config', 'data', 'state', 'project'):
        (out / name).mkdir()
    received = out / 'received'
    config = out / 'config.toml'
    config.write_text(
        'splash = false\nstart_at_login = false\nautomatic_update_checks = false\n'
        'install_agent_skills = false\nspace_startup = "fresh"\n'
        '[key_contexts.palette]\ncancel = "ctrl+alt+q"\n'
        '[key_contexts.find]\ncancel = "ctrl+alt+q"\n'
        '[key_contexts.overview]\ncancel = "ctrl+alt+q"\n')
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
        host = subprocess.Popen([str(bins / 'prismattyc-host'), '/bin/sh', '-c', f'exec cat > {received}'],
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

        # Command palette: its query is the status value; null when closed.
        key('p', ('ctrl', 'shift'))
        wait(lambda: status()['palette'] == '', 'Ctrl+Shift+P opens the palette')
        assert keys_state()['contexts'][:2] == ['palette', 'text'], keys_state()['contexts']
        key('Escape')
        time.sleep(.6)
        assert status()['palette'] == '', 'Escape no longer closes the palette'
        key('x')
        wait(lambda: status()['palette'] == 'x', 'a letter types into the palette')
        key('q', ('ctrl', 'alt'))
        wait(lambda: status()['palette'] is None, 'Ctrl+Alt+Q closes the palette')
        assert keys_state()['contexts'] == ['terminal'], keys_state()['contexts']
        record('palette: on top of the context stack; Escape stays open, x types, Ctrl+Alt+Q closes')

        # Find.
        key('f', ('ctrl', 'shift'))
        wait(lambda: keys_state()['find_active'], 'Ctrl+Shift+F opens find')
        assert keys_state()['contexts'][0] == 'find', keys_state()['contexts']
        key('Escape')
        time.sleep(.6)
        assert keys_state()['find_active'], 'Escape no longer closes find'
        key('q', ('ctrl', 'alt'))
        wait(lambda: not keys_state()['find_active'], 'Ctrl+Alt+Q closes find')
        record('find: Escape stays open, Ctrl+Alt+Q closes')

        # Tab overview: its filter shows typed text.
        key('g', ('ctrl', 'shift'))
        wait(lambda: status()['tab_overview'] is not None, 'Ctrl+Shift+G opens the overview')
        assert keys_state()['contexts'][0] == 'overview', keys_state()['contexts']
        key('Escape')
        time.sleep(.6)
        assert status()['tab_overview'] is not None, 'Escape no longer closes the overview'
        key('z')
        wait(lambda: status()['tab_overview']['filter'] == 'z', 'a letter filters the overview')
        key('q', ('ctrl', 'alt'))
        wait(lambda: status()['tab_overview'] is None, 'Ctrl+Alt+Q closes the overview')
        record('tab overview: Escape stays open, z filters, Ctrl+Alt+Q closes')

        assert got() == b'', f'no overlay key reached the program: {got()!r}'
        record('no overlay key reached the program')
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
    print('OVERLAY_KEYS_COMPLETE: ' + result['status'], flush=True)


if __name__ == '__main__':
    main()
