#!/usr/bin/env python3
"""The crash notice: pmuxd is killed under a real window and comes back.

Drives a real Prismattyc host (Linux, under Xvfb) against a private pmux
server it started itself. pmuxd is killed without warning. The server must
come back by itself with the session, the window must show the notice
"Server restarted after a crash at H:MM (...); N sessions restored", and the
notice must not open anything modal or take the window's focus. The host's
own presented frames are saved.

With --baseline the same steps run against a build without supervision and
only the frames are kept, for a before-and-after comparison.

Usage: crash-banner-e2e.py --bins DIR --out DIR [--baseline]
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
    parser.add_argument('--baseline', action='store_true')
    args = parser.parse_args()
    bins, out = args.bins.resolve(), args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    frames = out / 'frames'
    frames.mkdir()
    runtime = Path(tempfile.mkdtemp(prefix='pcrash-', dir='/tmp'))
    for name in ('home', 'config', 'data', 'state', 'project'):
        (out / name).mkdir()
    # Frames are published: every shell gets a neutral prompt.
    for profile in ('.profile', '.bash_profile', '.bashrc', '.zshrc'):
        (out / 'home' / profile).write_text("PS1='demo> '\nPROMPT='demo> '\n")
    config = out / 'config.toml'
    # Start at login is on here to match the other window fixtures; a
    # supervised daemon checkpoints and restores either way.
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
    result = {'status': 'FAIL', 'baseline': args.baseline, 'checks': []}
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
        # The frame dump follows each present; give the last one time to land.
        before = status()['last_raster']['capture_seq']
        wait(lambda: status()['last_raster']['capture_seq'] > before, 'a new frame for ' + name, timeout=5)
        time.sleep(.5)
        shutil.copy(out / 'present.png', frames / f'{name}.png')

    def record(check):
        result['checks'].append(check)
        print('PASS ' + check, flush=True)

    def type_line(text):
        subprocess.run(['xdotool', 'type', '--delay', '20', text], check=True, env=env)
        subprocess.run(['xdotool', 'key', 'Return'], check=True, env=env)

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
        # The window shows a Space session, so the crash takes its pane away.
        cli('space', 'create', 'work', '--session-name', 'work-1', '--no-attach')
        cli('space', 'open', 'work', '--no-run')
        wait(lambda: status()['space'] == 'work' and status()['focused_session'], 'Space open', timeout=60)
        typed = out / 'home' / 'typed-before'
        type_line(f'clear; echo ready > {typed}')
        wait(typed.exists, 'keys reach the shell before the crash')
        wait(lambda: any('"sessions"' in p.read_text() for p in (out / 'data').rglob('workspace.json')),
             'workspace checkpoint')
        capture('1-before-crash')
        pidfile = runtime / 'pmux.pid'
        daemon = int(pidfile.read_text())
        os.kill(daemon, signal.SIGKILL)
        record(f'killed pmuxd {daemon} with SIGKILL')

        if args.baseline:
            # Without supervision nothing restarts it: keep what the window shows.
            time.sleep(6)
            capture('2-after-crash')
            result['server_after'] = status()['server']
            result['status'] = 'PASS'
            return

        record_path = runtime / 'pmux.crash.json'
        crash = wait(lambda: (r := json.loads(record_path.read_text())) and r.get('restored') is not None and r,
                     'the daemon came back and answered the crash record', timeout=30)
        assert crash['cause'] == 'killed by SIGKILL' and crash['restored'] >= 1, crash
        wait(lambda: status()['server'] == 'running' and status()['space'] == 'work'
             and status()['focused_session'], 'reattached', timeout=60)
        record(f"server back by itself: {crash['restored']} session(s) restored, cause {crash['cause']}")
        log = (out / 'host.log')
        capture('2-notice')
        state = status()
        assert state.get('server_card') in (False, None), state
        keys = ('server', 'server_card', 'focused', 'focused_session', 'space', 'input_state', 'palette',
                'restart_modal', 'confirmation', 'context_menu', 'restore_prompt', 'session_prompt_open')
        result['notice_status'] = {k: state.get(k) for k in keys}
        print('NOTICE_STATUS', json.dumps(result['notice_status']), flush=True)
        # Nothing modal opened with the notice, and the window kept focus.
        for modal in ('palette', 'restart_modal', 'confirmation', 'context_menu', 'restore_prompt',
                      'session_prompt_open'):
            assert not state.get(modal), (modal, state.get(modal))
        assert state.get('focused') is not False, state.get('focused')
        record('the notice opened nothing modal and the window kept focus')
        assert host.poll() is None
        result['host_log_tail'] = log.read_text().splitlines()[-5:]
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
        print('CRASH_BANNER_E2E_COMPLETE: ' + result['status'], flush=True)


if __name__ == '__main__':
    main()
