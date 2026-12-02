#!/usr/bin/env python3
"""Keys still work after the pmux server restarts under an open window.

Drives a real Prismattyc host (Linux, under Xvfb) against a private pmux
server. A Space session is open in the window and takes typed text. The
server is then restarted (an orderly stop that saves the sessions and a start
that restores them, or --crash: killed and started again). After the window
reattaches, a typed line must reach the restored shell, and the new-tab key
must still open a tab.

Usage: server-restart-keys-e2e.py --bins DIR --out DIR [--crash]
"""
import argparse
import json
import os
import shutil
import signal
import subprocess
import tempfile
import time
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bins', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--crash', action='store_true')
    args = parser.parse_args()
    bins, out = args.bins.resolve(), args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    frames = out / 'frames'
    frames.mkdir()
    runtime = Path(tempfile.mkdtemp(prefix='pkeys-', dir='/tmp'))
    for name in ('home', 'config', 'data', 'state', 'project'):
        (out / name).mkdir()
    # Frames are published: every shell gets a neutral prompt.
    for profile in ('.profile', '.bash_profile', '.bashrc', '.zshrc'):
        (out / 'home' / profile).write_text("PS1='demo> '\nPROMPT='demo> '\n")
    config = out / 'config.toml'
    config.write_text('splash = false\nstart_at_login = true\nautomatic_update_checks = false\n'
                      'install_agent_skills = false\nspace_startup = "fresh"\nchrome_style = "graphite"\n')
    env = {k: v for k, v in os.environ.items() if not k.startswith(('PMUX', 'PRISMATTYC_', 'XDG_'))}
    env.update(HOME=str(out / 'home'), SHELL='/bin/sh', PS1='demo> ',
               PATH=f'{bins}:/usr/bin:/bin:/usr/sbin:/sbin',
               PMUX_SOCKET=str(runtime / 'pmux.sock'), XDG_RUNTIME_DIR=str(runtime),
               XDG_DATA_HOME=str(out / 'data'), XDG_CONFIG_HOME=str(out / 'config'),
               XDG_STATE_HOME=str(out / 'state'), PRISMATTYC_CONFIG=str(config),
               PRISMATTYC_NO_AGENT_SKILLS='1', PRISMATTYC_NO_LOGIN_SERVICE='1',
               PRISMATTYC_DUMP_PRESENT=str(out / 'present.png'),
               PRISMATTYC_E2E_WINDOW_CELLS='120x34')
    result = {'status': 'FAIL', 'restart': 'crash' if args.crash else 'stop and start', 'checks': []}
    host = None

    def cli(*words, check=True):
        p = subprocess.run([str(bins / 'pmux'), '--socket', env['PMUX_SOCKET'], *words], env=env,
                           cwd=out / 'project', capture_output=True, text=True, timeout=120)
        if check and p.returncode:
            raise AssertionError(f'pmux {" ".join(words)} failed: {p.stderr.strip()}')
        return p.stdout

    def wait(probe, label, timeout=30):
        end = time.monotonic() + timeout
        last = None
        while time.monotonic() < end:
            try:
                value = probe()
                if value:
                    return value
                last = value
            except (OSError, KeyError, ValueError, TypeError, IndexError, AssertionError) as error:
                last = error
            time.sleep(.2)
        raise AssertionError(f'timeout: {label} (last: {last!r})')

    def status():
        return json.loads(cli('render-status', '--json'))['windows'][0]

    def capture(name):
        time.sleep(.8)
        shutil.copy(out / 'present.png', frames / f'{name}.png')

    def record(check):
        result['checks'].append(check)
        print('PASS ' + check, flush=True)

    def new_tab_key_acts(label):
        """The new-tab key either adds a tab or asks for the new session's name."""
        tabs = status()['tab_count']
        subprocess.run(['xdotool', 'key', '--clearmodifiers', 'ctrl+shift+t'], check=True, env=env)
        state = wait(lambda: (s := status()) and (s['tab_count'] == tabs + 1 or s['session_prompt_open']) and s,
                     label, timeout=15)
        if state['session_prompt_open']:
            subprocess.run(['xdotool', 'key', 'Escape'], check=True, env=env)
            wait(lambda: not status()['session_prompt_open'], 'the name prompt closes')
            return 'asked for a session name'
        return 'opened a tab'

    def typed_line_arrives(name, label):
        target = out / 'home' / name
        subprocess.run(['xdotool', 'type', '--delay', '20', f'echo ok > {target}'], check=True, env=env)
        subprocess.run(['xdotool', 'key', 'Return'], check=True, env=env)
        wait(target.exists, label, timeout=10)

    try:
        host = subprocess.Popen([str(bins / 'prismattyc-host')], env=env, cwd=out / 'project',
                                stdout=open(out / 'host.log', 'w'), stderr=subprocess.STDOUT,
                                start_new_session=True)
        wait(lambda: (out / 'present.png').exists(), 'first frame', timeout=60)
        wid = wait(lambda: subprocess.run(['xdotool', 'search', '--onlyvisible', '--pid', str(host.pid)],
                                          capture_output=True, text=True, env=env).stdout.split()[-1],
                   'host window')
        subprocess.run(['xdotool', 'windowactivate', '--sync', wid], env=env)
        subprocess.run(['xdotool', 'windowfocus', '--sync', wid], env=env)
        wait(lambda: status()['server'] == 'running', 'server running', timeout=60)
        cli('space', 'create', 'work', '--session-name', 'work-1', '--no-attach')
        cli('space', 'open', 'work', '--no-run')
        wait(lambda: status()['space'] == 'work' and status()['focused_session'], 'Space open', timeout=60)
        typed_line_arrives('typed-before', 'keys reach the shell before the restart')
        record('typing reaches the Space session before the restart')
        record('the new-tab key ' + new_tab_key_acts('the new-tab key acts before the restart'))
        wait(lambda: any('"work-1"' in p.read_text() for p in (out / 'data').rglob('workspace.json')),
             'workspace checkpoint')
        capture('1-before')

        before = status()['focused_session']
        if args.crash:
            os.kill(int((runtime / 'pmux.pid').read_text()), signal.SIGKILL)
            # Without a supervisor, start it the way the server card does.
            if not (runtime / 'pmux.login.lock').exists():
                wait(lambda: status()['server'] != 'running', 'the window sees the server go')
                cli('up', '--restore-workspace')
        else:
            cli('stop', '--save')
            wait(lambda: status()['server'] != 'running', 'the window sees the server stop')
            cli('up', '--restore-workspace')
        wait(lambda: status()['server'] == 'running' and status()['space'] == 'work'
             and status()['focused_session'], 'reattached', timeout=60)
        record(f"the window reattached (session {before} -> {status()['focused_session']})")
        capture('2-after-restart')

        typed_line_arrives('typed-after', 'keys reach the restored shell after the restart')
        record('typing reaches the restored session after the restart')
        record('after the restart the new-tab key ' + new_tab_key_acts('the new-tab key acts after the restart'))
        capture('3-typed-after-restart')
        assert host.poll() is None
        result['status'] = 'PASS'
    finally:
        (out / 'result.json').write_text(json.dumps(result, indent=2))
        if host and host.poll() is None:
            host.terminate()
            try:
                host.wait(10)
            except subprocess.TimeoutExpired:
                host.kill()
        subprocess.run([str(bins / 'pmux'), '--socket', env['PMUX_SOCKET'], 'stop'], env=env,
                       capture_output=True, timeout=30)
        shutil.rmtree(runtime, ignore_errors=True)
        print('SERVER_RESTART_KEYS_E2E_COMPLETE: ' + result['status'], flush=True)


if __name__ == '__main__':
    main()
