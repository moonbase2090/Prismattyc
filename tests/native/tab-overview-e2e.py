#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""The tab overview in a real window: open, move, filter, open a tab, close.

Drives a real Prismattyc host against a private pmux server. A Space named
work gets four tabs (a build log, a log stream, a split with code and notes,
and a shell), and a second Space named other stays closed. The drive then:
- opens the overview with its default key and checks every tab has a card,
  the current tab is selected and shown as a true render, the others as
  minimaps, and the closed Space as a name card;
- checks that opening it resized no pane (nothing under it reflows);
- reloads the config with another theme while it is open and checks the
  selected card is rendered again, then switches back;
- keeps a hidden ticker tab printing and checks its card follows at most ten
  times a second (or, with --reduced-motion, stays a snapshot), and that a
  letter sent to it under the overview shows as mail on its card;
- moves with the arrows, filters by typing, and opens the match with Enter;
- reopens it, closes it with Escape and with its own key, and checks the tab
  in front did not change.

Keys go to the host process (macOS) or its X11 window (Linux, under Xvfb).
The host's own presented frames are saved for each step, each once the
scrim behind the overview has finished fading in.

Usage: tab-overview-e2e.py --bins DIR --out DIR
"""
import argparse
import ctypes
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

MAC = sys.platform == 'darwin'
MAC_CODES = {'g': 5, 'j': 38, '1': 18, '4': 21, '5': 23, 'l': 37, 'o': 31, 'Return': 36, 'Escape': 53, 'Right': 124, 'Left': 123,
             'Down': 125, 'Up': 126}
MAC_FLAGS = {'shift': 1 << 17, 'ctrl': 1 << 18, 'alt': 1 << 19}

ESC = '\\033'
SCRIPTS = {
    'build': f'''
for c in core mux host render config palette spaces theme fonts input update; do
  printf '{ESC}[1;32m   Compiling{ESC}[0m %s v0.3.82\\n' "$c"
done
printf '{ESC}[1;33mwarning{ESC}[0m: unused variable: `width`\\n'
printf '   {ESC}[1;34m-->{ESC}[0m src/render.rs:41:9\\n'
for t in parses_keys draws_cells keeps_layout reads_config; do
  printf 'test %s ... {ESC}[32mok{ESC}[0m\\n' "$t"
done
printf '{ESC}[1;32m    Finished{ESC}[0m dev profile in 4.2s\\n'
''',
    'logs': f'''
i=0
for m in "request served" "cache warm" "slow query" "request served" "retrying upload" \\
         "request served" "disk at 81%" "upload failed" "request served" "cache warm" \\
         "request served" "slow query" "request served" "request served"; do
  i=$((i+1))
  case "$m" in
    *failed*) l="{ESC}[41;97m ERROR {ESC}[0m";;
    *slow*|*disk*|*retry*) l="{ESC}[33m WARN  {ESC}[0m";;
    *) l="{ESC}[34m INFO  {ESC}[0m";;
  esac
  printf '{ESC}[90m10:%02d:%02d{ESC}[0m %b %s\\n' $((i/2)) $((i*7%60)) "$l" "$m"
done
''',
    'code': f'''
printf '{ESC}[7m  render.rs                                                       {ESC}[0m\\n'
n=1
while IFS= read -r line; do
  printf '{ESC}[90m%3d{ESC}[0m  %b\\n' "$n" "$line"; n=$((n+1))
done <<'EOF'
{ESC}[35mfn{ESC}[0m draw(cells: &[Cell], out: &mut Frame) {{
    {ESC}[35mfor{ESC}[0m cell {ESC}[35min{ESC}[0m cells {{
        out.fill(cell.rect(), cell.bg);
        {ESC}[35mif{ESC}[0m cell.ink() {{
            out.glyph(cell, {ESC}[36m"mono"{ESC}[0m);
        }}
    }}
}}
EOF
''',
    # Busy output in a tab that stays hidden: its card must keep up, at most
    # ten times a second.
    'ticker': '''
i=0
while :; do
  i=$((i+1))
  printf 'tick %d\\n' "$i"
  sleep 0.05
done
''',
    'notes': '''
printf 'TODO\\n\\n- check the overview frames\\n- try a long tab name\\n- read it with a screen reader\\n'
''',
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bins', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--reduced-motion', action='store_true',
                        help='turn on reduced_motion: cards are a snapshot until the selection moves')
    args = parser.parse_args()
    bins, out = args.bins.resolve(), args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    frames = out / 'frames'
    frames.mkdir()
    runtime = Path(tempfile.mkdtemp(prefix='ptov-', dir='/tmp'))
    for name in ('home', 'config', 'data', 'state', 'project', 'scripts'):
        (out / name).mkdir()
    # Frames are published: every shell gets a neutral prompt.
    for profile in ('.profile', '.bash_profile', '.bashrc', '.zshrc'):
        (out / 'home' / profile).write_text("PS1='work> '\nPROMPT='work> '\n")
    config = out / 'config.toml'
    config.write_text('splash = false\nstart_at_login = false\nautomatic_update_checks = false\n'
                      'install_agent_skills = false\nspace_startup = "fresh"\nchrome_style = "graphite"\n'
                      + ('reduced_motion = true\n' if args.reduced_motion else '')
                      + '[keys]\njoin_pane = "ctrl+alt+j"\n')
    for name, body in SCRIPTS.items():
        # Each program draws its screen, then waits without a prompt.
        (out / 'scripts' / f'{name}.sh').write_text(body + 'exec sleep 100000\n')
    env = {k: v for k, v in os.environ.items() if not k.startswith(('PMUX', 'PRISMATTYC_', 'XDG_'))}
    env.update(HOME=str(out / 'home'), SHELL='/bin/sh', PS1='work> ',
               PATH=f'{bins}:/usr/bin:/bin:/usr/sbin:/sbin',
               PMUX_SOCKET=str(runtime / 'pmux.sock'), XDG_RUNTIME_DIR=str(runtime),
               XDG_DATA_HOME=str(out / 'data'), XDG_CONFIG_HOME=str(out / 'config'),
               XDG_STATE_HOME=str(out / 'state'), PRISMATTYC_CONFIG=str(config),
               PRISMATTYC_NO_AGENT_SKILLS='1', PRISMATTYC_DUMP_PRESENT=str(out / 'present.png'),
               PRISMATTYC_E2E_WINDOW_CELLS='150x42', PRISMATTYC_UI_EVENTS='1')
    result = {'status': 'FAIL', 'platform': sys.platform, 'checks': []}
    host = None

    def cli(*words, check=True):
        p = subprocess.run([str(bins / 'pmux'), '--socket', env['PMUX_SOCKET'], *words], env=env,
                           cwd=out / 'project', capture_output=True, text=True, timeout=120)
        with (out / 'commands.jsonl').open('a') as log:
            log.write(json.dumps({'args': list(words), 'exit': p.returncode,
                                  'stdout': p.stdout[-4000:], 'stderr': p.stderr[-4000:]}) + '\n')
        if check and p.returncode:
            raise AssertionError(f'pmux {" ".join(words)} failed: {p.stderr.strip()}')
        return p.stdout

    def wait(probe, label, timeout=30):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            try:
                value = probe()
                if value:
                    return value
            except (OSError, KeyError, ValueError, TypeError, IndexError, AssertionError):
                pass
            time.sleep(.2)
        raise AssertionError('timeout: ' + label)

    def status():
        return json.loads(cli('render-status', '--json'))['windows'][0]

    if MAC:
        cg = ctypes.cdll.LoadLibrary('/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices')
        cf = ctypes.cdll.LoadLibrary('/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation')
        cg.CGEventCreateKeyboardEvent.restype = ctypes.c_void_p
        cg.CGEventCreateKeyboardEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint16, ctypes.c_bool]
        cg.CGEventSetFlags.argtypes = [ctypes.c_void_p, ctypes.c_uint64]
        cg.CGEventPostToPid.argtypes = [ctypes.c_int, ctypes.c_void_p]
        cf.CFRelease.argtypes = [ctypes.c_void_p]

    def seq():
        return status()['last_raster']['capture_seq']

    def key(name, mods=()):
        try:
            before = seq()
        except (AssertionError, KeyError, ValueError):
            before = None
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
        if before is not None:
            try:
                wait(lambda: seq() > before, 'frame after ' + name, timeout=5)
            except AssertionError:
                pass
        time.sleep(.3)

    def ui_state():
        # The app prints a change line after each presented frame in which the
        # open modal or its scrim changed (PRISMATTYC_UI_EVENTS=1).
        lines = [line for line in (out / 'host.log').read_text().splitlines() if ': ui: ' in line]
        return json.loads(lines[-1].split(': ui: ', 1)[1])['ui'] if lines else {}

    def capture(name):
        # Capture once the scrim has finished fading in (or is gone), so the
        # saved frame is the one a person sees, not the first of the fade.
        wait(lambda: (ui := ui_state()) is not None and (
            ui.get('modal') is None or (ui.get('scrim') or {}).get('settled')), 'scrim settled ' + name)
        time.sleep(1.2)
        shutil.copy(out / 'present.png', frames / f'{name}.png')
        (frames / f'{name}.json').write_text(json.dumps(status().get('tab_overview'), indent=2))

    def record(check):
        result['checks'].append(check)
        print('PASS ' + check, flush=True)

    def overview():
        return status().get('tab_overview')

    def sizes():
        return sorted(map(tuple, (tuple(map(int, r[1])) for r in status()['visible_pane_content_rects'])))

    try:
        host = subprocess.Popen([str(bins / 'prismattyc-host')], env=env, cwd=out / 'project',
                                stdout=open(out / 'host.log', 'w'), stderr=subprocess.STDOUT,
                                start_new_session=True)
        wait(lambda: (out / 'present.png').exists(), 'first frame', timeout=60)
        if not MAC:
            wid = wait(lambda: subprocess.run(['xdotool', 'search', '--onlyvisible', '--pid', str(host.pid)],
                                              capture_output=True, text=True, env=env).stdout.split()[-1],
                       'host window')
            subprocess.run(['xdotool', 'windowactivate', '--sync', wid], env=env)
            subprocess.run(['xdotool', 'windowfocus', '--sync', wid], env=env)
        wait(lambda: status()['server'] == 'running', 'server running', timeout=60)

        cli('space', 'create', 'work', '--session-name', 'shell', '--no-attach')
        for name in ('build', 'logs', 'code', 'notes', 'ticker'):
            cli('new', '--no-attach', name, '--', '/bin/sh', str(out / 'scripts' / f'{name}.sh'))
        for session in ('build', 'logs', 'code', 'notes', 'ticker'):
            cli('space', 'add', 'work', '--session', session, '--tab', session)
        cli('space', 'create', 'other', '--session-name', 'other-1', '--no-attach')
        cli('space', 'open', 'work', '--no-run')
        wait(lambda: (s := status()) and s['space'] == 'work' and s['tab_count'] == 6 and s,
             'work open with its tabs', timeout=60)
        # Notes joins the code tab as a split, so one card shows two panes.
        key('4', ('ctrl', 'shift'))
        wait(lambda: status()['selected_tab'] == 3, 'code tab in front')
        key('5', ('ctrl', 'shift'))
        wait(lambda: status()['selected_tab'] == 4, 'notes tab in front')
        key('j', ('ctrl', 'alt'))
        wait(lambda: status()['tab_count'] == 5, 'notes joined the code tab')
        key('1', ('ctrl', 'shift'))
        wait(lambda: status()['selected_tab'] == 0, 'first tab in front')
        time.sleep(2)  # let every program draw
        before = sizes()
        capture('1-before')

        key('g', ('ctrl', 'shift'))
        view = wait(overview, 'overview open')
        cards = view['cards']
        tabs = [c for c in cards if c['kind'] == 'tab']
        assert len(tabs) == status()['tab_count'], f'one card per tab: {cards}'
        assert {'build', 'logs', 'code'} <= {c['title'].split(' ·')[0] for c in tabs}, cards
        spaces = [c for c in cards if c['kind'] == 'space']
        assert 'other' in [c['title'] for c in spaces], f'the closed Space is a name card: {cards}'
        assert all(c['preview'] == 'name' for c in spaces), cards
        assert any(c['detail'].startswith('2 panes') for c in tabs), f'the split tab: {cards}'
        chosen = cards[view['selected']]
        assert chosen['current'] and chosen['preview'] == 'true', f'current tab selected, true render: {chosen}'
        assert all(c['preview'] == 'minimap' for c in tabs if c is not chosen), cards
        assert sizes() == before, f'opening resized panes: {before} -> {sizes()}'
        assert view['reader_rows'] and 'current tab' in view['reader_rows'][view['selected']]
        capture('2-overview')
        record(f'open: {len(tabs)} tab cards (one split) and {len(spaces)} Space name cards; the current tab is selected and truly rendered; '
               'no pane was resized')

        # A theme reload while the overview is open renders the selected card
        # again in the new theme instead of reusing the cached picture.
        dark = config.read_text()
        renders = overview()['true_renders']
        config.write_text(dark.replace('chrome_style = "graphite"\n',
                                       'chrome_style = "graphite"\ntheme = "prismattyc-light"\n'))
        wait(lambda: (v := overview()) and v['true_renders'] > renders, 'card rendered in the new theme')
        capture('2b-theme-reloaded')
        renders = overview()['true_renders']
        config.write_text(dark)
        wait(lambda: (v := overview()) and v['true_renders'] > renders, 'card rendered back in the old theme')
        record('theme reload with the overview open: the selected card was rendered again, both ways')

        # Live refresh: the ticker keeps printing in a hidden tab. Its card
        # follows at most every 100 ms, and the window repaints only that
        # often; cards whose tabs did not change are not drawn again. With
        # reduced motion the cards stay a snapshot.
        def renders(view, title):
            return next(c['renders'] for c in view['cards'] if c['title'].split(' ·')[0] == title)
        first, painted = overview(), seq()
        time.sleep(3.0)
        then, painted = overview(), seq() - painted
        raster_ms = status()['last_raster']['timing']['raster_us'] / 1000
        refreshed = then['live']['refreshes'] - first['live']['refreshes']
        ticker = renders(then, 'ticker') - renders(first, 'ticker')
        assert renders(then, 'build') == renders(first, 'build'), 'an unchanged card is not drawn again'
        if args.reduced_motion:
            assert then['live']['reduced_motion']
            assert refreshed == 0 and ticker == 0, f'snapshot cards: {refreshed} refreshes, {ticker} ticker draws'
            assert painted <= 3, f'no repaints for output under the overview: {painted} frames'
            capture('2c-snapshot')
            record(f'reduced motion: in 3 s of ticker output, no refresh and {painted} frames; cards stayed a snapshot')
        else:
            # At most one refresh per 100 ms. A slow debug frame lowers the
            # count, so the floor only proves the card kept following.
            assert 1 <= refreshed <= 33, f'at most 10 refreshes a second: {refreshed} in 3 s'
            assert 1 <= ticker <= refreshed, f'the ticker card followed its tab: {ticker} draws'
            assert painted <= refreshed + 5, f'output under the overview repaints only on refresh: {painted} frames'
            capture('2c-live')
            record(f'live: in 3 s of ticker output, {refreshed} refreshes, {painted} frames, '
                   f'{ticker} ticker card draws (last frame {raster_ms:.0f} ms); unchanged cards reused')

        # Card text follows the tabs while the overview is open: a letter to
        # the hidden ticker session shows as mail on its card (text is not
        # motion, so reduced motion keeps it current too).
        cli('mail', '--as', 'e2e', 'send', 'ticker', '--summary', 'check the ticker', '--body', 'hello')
        try:
            named = wait(lambda: (v := overview()) and any(
                c['title'].split(' ·')[0] == 'ticker' and 'mail' in c['description'] for c in v['cards']) and v,
                'card text follows new mail')
        except AssertionError:
            raise AssertionError(f"card text after a letter: {json.dumps(overview()['cards'])}") from None
        assert named['live']['text_refreshes'] >= 1, named['live']
        record('a letter to a hidden tab under the open overview: its card shows the mail')

        start = overview()['selected']
        before_move = overview()
        key('Right')
        moved = wait(lambda: (v := overview()) and v['selected'] != start and v, 'selection moved')
        assert moved['cards'][moved['selected']]['preview'] == 'true', 'the true render follows the selection'
        if args.reduced_motion:
            after_move = overview()
            assert renders(after_move, 'ticker') == renders(before_move, 'ticker') + 1, \
                'reduced motion: a new selection takes a new snapshot'
            record('reduced motion: moving the selection took a new snapshot of the cards')
        capture('3-moved')
        record('Right moved the selection; the true render moved with it')

        for letter in 'lo':
            key(letter)
        filtered = wait(lambda: (v := overview()) and v['filter'] == 'lo' and v, 'filter typed')
        assert [c['title'].split(' ·')[0] for c in filtered['cards']] == ['logs'], filtered['cards']
        capture('4-filtered')
        record('typing "lo" left only the logs card')

        key('Return')
        wait(lambda: overview() is None, 'Enter closes the overview')
        logs_index = [c['title'] for c in tabs].index('logs')
        wait(lambda: status()['selected_tab'] == logs_index, 'logs tab in front')
        capture('5-opened-logs')
        record('Enter opened the logs tab')

        key('g', ('ctrl', 'shift'))
        wait(overview, 'overview reopened')
        key('Escape')
        wait(lambda: overview() is None, 'Escape closes')
        assert status()['selected_tab'] == logs_index, 'Escape changed nothing'
        key('g', ('ctrl', 'shift'))
        wait(overview, 'overview reopened again')
        key('g', ('ctrl', 'shift'))
        wait(lambda: overview() is None, 'its own key closes it')
        assert status()['selected_tab'] == logs_index
        record('Escape and the overview key both close it without changing the tab')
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
        shutil.rmtree(runtime, ignore_errors=True)
    print('TAB_OVERVIEW_COMPLETE: ' + result['status'], flush=True)


if __name__ == '__main__':
    main()
