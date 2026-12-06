$ErrorActionPreference = 'Stop'
$env:PYTHONUTF8 = '1'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$proofRoot = 'C:\proof'
$proofResults = Join-Path $proofRoot 'results'
$script:proofPython = $null
New-Item -ItemType Directory -Force -Path $proofResults | Out-Null
function Invoke-ProofNative([string]$Program, [string[]]$NativeArgs) {
    $resolved = Get-Command $Program -ErrorAction Stop
    $savedPreference = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { & $resolved.Source @NativeArgs; $proofNativeExit = $LASTEXITCODE }
    finally { $ErrorActionPreference = $savedPreference }
    if ($proofNativeExit -ne 0) { throw "$Program exited $proofNativeExit" }
}
function Step([string]$Name, [scriptblock]$Action) {
    Write-Output "> $Name"
    try {
        & $Action *>&1 | Tee-Object -FilePath (Join-Path $proofResults "$Name.log")
        Add-Content -LiteralPath (Join-Path $proofResults 'exit-codes.tsv') -Value "$Name`t0"
        Write-Output 'exit: 0'
    } catch {
        $_ | Out-String | Add-Content -LiteralPath (Join-Path $proofResults "$Name.log")
        Add-Content -LiteralPath (Join-Path $proofResults 'exit-codes.tsv') -Value "$Name`t1"
        Write-Output 'exit: 1'
        throw
    }
}
Step 'source' {
    $actual = (& git rev-parse HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or $actual -ne $env:PROOF_EXPECTED_SHA) { throw 'Exact frozen checkout required.' }
    Invoke-ProofNative git @('diff','--exit-code','HEAD')
    Invoke-ProofNative git @('diff','--cached','--exit-code')
    $actual
}
$proofRepo = (Get-Location).Path
Step 'proof-driver-overlay' {
    $migrationDriver = @'
#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Drive an actual old six-binary updater, then explicit contained-launcher repair.

Run on native Linux or Windows with seven matched new binaries and a verified
older official pmux executable. Only HTTPS transport is replaced by a local curl
fixture. No production release, installation, daemon, or session is changed.
"""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.parse
import urllib.request

CORE = ('pmux', 'pmuxd', 'pmux-attach', 'pmux-mcp', 'prismattyc', 'prismattyc-host')
MONITOR = 'pmux-activity-monitor'
REPOSITORY = 'moonbase2090/Prismattyc'


def fetch_old(version, target, directory):
    assert re.fullmatch(r'0\.\d+\.\d+', version), 'Use a stable older release version'
    tag = 'v' + version
    api = f'https://api.github.com/repos/{REPOSITORY}/releases/tags/{tag}'
    request = urllib.request.Request(api, headers={'Accept': 'application/vnd.github+json', 'User-Agent': 'Prismattyc-update-fixture'})
    with urllib.request.urlopen(request, timeout=60) as response:
        raw = response.read(4 * 1024 * 1024 + 1)
    assert len(raw) <= 4 * 1024 * 1024
    metadata = json.loads(raw)
    assert metadata['tag_name'] == tag and metadata['immutable'] and not metadata['draft'] and not metadata['prerelease']
    suffix = '.exe' if 'windows' in target else ''
    name = f'prismattyc-{tag}-{target}-pmux{suffix}'
    selected = [item for item in metadata['assets'] if item['name'] == name]
    assert len(selected) == 1
    asset = selected[0]
    expected_url = f'https://github.com/{REPOSITORY}/releases/download/{tag}/{name}'
    assert asset['browser_download_url'] == expected_url and 0 < asset['size'] <= 256 * 1024 * 1024
    assert re.fullmatch(r'sha256:[a-f0-9]{64}', asset['digest'])
    path = directory / ('verified-old-pmux' + suffix)
    with urllib.request.urlopen(expected_url, timeout=120) as response, path.open('xb') as output:
        assert urllib.parse.urlsplit(response.geturl()).scheme == 'https'
        remaining = asset['size'] + 1
        while remaining:
            data = response.read(min(remaining, 1024 * 1024))
            if not data:
                break
            output.write(data)
            remaining -= len(data)
    assert path.stat().st_size == asset['size'] and 'sha256:' + digest(path) == asset['digest']
    path.chmod(0o700)
    (directory / 'old-release.json').write_bytes(raw)
    return path.resolve()


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


@contextmanager
def held_lock(path):
    with path.open('r+b') as file:
        if os.name == 'nt':
            import msvcrt
            msvcrt.locking(file.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
        try:
            yield
        finally:
            if os.name == 'nt':
                file.seek(0)
                msvcrt.locking(file.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                fcntl.flock(file, fcntl.LOCK_UN)


@contextmanager
def deny_windows_delete(path):
    import ctypes as C
    library = C.WinDLL('kernel32', use_last_error=True)
    library.CreateFileW.argtypes = [C.c_wchar_p, C.c_uint32, C.c_uint32, C.c_void_p, C.c_uint32, C.c_uint32, C.c_void_p]
    library.CreateFileW.restype = C.c_void_p
    library.CloseHandle.argtypes = [C.c_void_p]
    library.CloseHandle.restype = C.c_int
    handle = library.CreateFileW(str(path), 0x80000000, 1, None, 3, 0x80, None)
    assert handle != C.c_void_p(-1).value, C.get_last_error()
    try:
        yield
    finally:
        assert library.CloseHandle(handle)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bins', type=Path, required=True)
    old = parser.add_mutually_exclusive_group(required=True)
    old.add_argument('--old-pmux', type=Path, help='older official executable, verified before this drive')
    old.add_argument('--fetch-old-version', help='fetch and verify an immutable official older release before the drive')
    parser.add_argument('--target', choices=['x86_64-unknown-linux-gnu', 'aarch64-unknown-linux-gnu', 'x86_64-pc-windows-msvc', 'x86_64-pc-windows-gnu'])
    parser.add_argument('--out', type=Path, required=True)
    args = parser.parse_args()
    if sys.platform not in ('linux', 'win32'):
        parser.error('requires native Linux or Windows; macOS uses verified app replacement')
    args.bins = args.bins.resolve()
    args.out.mkdir(parents=True, exist_ok=False)
    target = args.target or ('x86_64-pc-windows-msvc' if os.name == 'nt' else {'x86_64': 'x86_64-unknown-linux-gnu', 'aarch64': 'aarch64-unknown-linux-gnu'}[platform.machine()])
    args.old_pmux = fetch_old(args.fetch_old_version, target, args.out) if args.fetch_old_version else args.old_pmux.resolve()
    suffix = '.exe' if os.name == 'nt' else ''
    commands, checks, blocked = [], [], []
    result = {'status': 'FAIL', 'target': target, 'transport': 'local curl fixture; actual old and new native executables'}
    try:
        with tempfile.TemporaryDirectory(prefix='monitor-cutover-') as temporary:
            root = Path(temporary).resolve()
            prefix, tools, assets, releases = [root / name for name in ('installation', 'tools', 'assets', 'releases')]
            bins = prefix / 'bin'
            for path in (bins, tools, assets, releases):
                path.mkdir(parents=True)
            marker = root / 'old-collector-executed'
            env = {k: v for k, v in os.environ.items() if not k.startswith(('PMUX', 'PRISMATTYC_', 'XDG_'))}
            env.update(HOME=str(root / 'home'), USERPROFILE=str(root / 'home'), APPDATA=str(root / 'config'), LOCALAPPDATA=str(root / 'data'),
                XDG_DATA_HOME=str(root / 'data'), XDG_CONFIG_HOME=str(root / 'config'), XDG_STATE_HOME=str(root / 'state'), XDG_RUNTIME_DIR=str(root / 'runtime'),
                PMUX_SOCKET=str(root / 'runtime/no-daemon.sock'), PATH=str(tools) + os.pathsep + os.environ['PATH'],
                MONITOR_PROOF_ROOT=str(root), MONITOR_PROOF_PYTHON=sys.executable, MONITOR_PROOF_MARKER=str(marker))
            new_identity = json.loads(subprocess.check_output([str(args.bins / ('pmux' + suffix)), '--plugin-bundle'], env=env, text=True, encoding="utf-8"))
            assert new_identity['format'] == 'pmux-contained-plugin-consumer-v1'
            assert {p['id'] for p in new_identity['packages']} == {'org.moonbase.activity-monitor', 'org.moonbase.activity-connector'}
            assert new_identity['pin_sha256'] and new_identity['receipt_sha256']
            assert json.loads(subprocess.check_output([str(args.bins / (MONITOR + suffix)), '--plugin-bundle'], env=env, text=True, encoding="utf-8")) == new_identity
            new_version = new_identity['core_version']
            old_label = subprocess.check_output([str(args.old_pmux), '--version'], env=env, text=True, encoding="utf-8")
            old_version = re.search(r'\b\d+\.\d+\.\d+\b', old_label).group()
            assert tuple(map(int, old_version.split('.'))) < tuple(map(int, new_version.split('.')))
            old_help = subprocess.check_output([str(args.old_pmux), 'update', '--help'], env=env, text=True, encoding="utf-8")
            assert '--repair-monitor-launcher' not in old_help, 'The first process must actually predate auxiliary repair'
            env['MONITOR_PROOF_OLD_VERSION'] = old_version
            helper_source = root / 'fixture.rs'
            helper_source.write_text(r'''use std::{env,fs,path::Path,process::{Command,exit}};
fn main(){
 let name=env::current_exe().unwrap();
 let curl=Path::new(&name).file_stem().unwrap().to_string_lossy().to_ascii_lowercase()=="curl";
 if curl {
  let status=Command::new(env::var_os("MONITOR_PROOF_PYTHON").unwrap())
   .arg(Path::new(&env::var_os("MONITOR_PROOF_ROOT").unwrap()).join("curl.py"))
   .args(env::args_os().skip(1)).status().unwrap();exit(status.code().unwrap_or(99));
 }
 fs::write(env::var_os("MONITOR_PROOF_MARKER").unwrap(),b"executed").unwrap();
 println!("pmux-activity-monitor {}",env::var("MONITOR_PROOF_OLD_VERSION").unwrap());
}
''')
            helper = root / ('transport-helper' + suffix)
            subprocess.run(['rustc', '+1.90.0', '--edition=2021', '-O', str(helper_source), '-o', str(helper)], check=True)
            shutil.copy2(helper, tools / ('curl' + suffix))
            if os.name == 'nt':
                # Rust searches the executable's directory before System32,
                # then the inherited PATH. Scope the transport to our fixture.
                shutil.copy2(helper, bins / 'curl.exe')
            (root / 'curl.py').write_text('''import json,os,pathlib,sys
args=sys.argv[1:];root=pathlib.Path(os.environ['MONITOR_PROOF_ROOT']);url=args[-1]
with (root/'requests.jsonl').open('a') as output:output.write(json.dumps(url)+'\\n')
api='https://api.github.com/repos/moonbase2090/Prismattyc/releases/'
base='https://github.com/moonbase2090/Prismattyc/releases/download/'
if '--output' in args:
 if not url.startswith(base):sys.exit(22)
 source=root/'assets'/url.rsplit('/',1)[-1]
 pathlib.Path(args[args.index('--output')+1]).write_bytes(source.read_bytes())
elif url==api+'latest':print((root/'latest.json').read_text())
elif url.startswith(api+'tags/v'):
 print((root/'releases'/(url.rsplit('/',1)[-1]+'.json')).read_text())
else:sys.exit(22)
''')

            def asset(version, name, source):
                filename = f'prismattyc-v{version}-{target}-{name}{suffix}'
                path = assets / filename
                shutil.copy2(source, path)
                return {'name': filename, 'size': path.stat().st_size, 'digest': 'sha256:' + digest(path),
                    'browser_download_url': f'https://github.com/{REPOSITORY}/releases/download/v{version}/{filename}'}

            def release(version, members):
                value = {'tag_name': 'v' + version, 'draft': False, 'prerelease': False, 'immutable': True, 'assets': members}
                (releases / ('v' + version + '.json')).write_text(json.dumps(value))
                return value

            old_asset = asset(old_version, MONITOR, helper)
            release(old_version, [old_asset])
            current_release = release(new_version, [asset(new_version, name, args.bins / (name + suffix)) for name in (*CORE, MONITOR)])
            monitor_asset = next(a for a in current_release['assets'] if a['name'].endswith('-' + MONITOR + suffix))
            real_monitor = assets / monitor_asset['name']
            original_monitor = root / ('new-monitor-original' + suffix)
            shutil.copy2(real_monitor, original_monitor)
            (root / 'latest.json').write_text(json.dumps(current_release))
            for name in CORE:
                shutil.copy2(args.old_pmux, bins / (name + suffix))
            destination = bins / (MONITOR + suffix)
            shutil.copy2(helper, destination)
            old_hash, new_hash = digest(destination), digest(original_monitor)
            store = root / 'data/prismattyc/updates'
            auxiliary = store / 'monitor-launcher'
            executable = bins / ('pmux' + suffix)

            def cli(*arguments, success=True, program=executable):
                process = subprocess.run([str(program), 'update', *arguments], env=env, text=True, encoding="utf-8", capture_output=True, timeout=120)
                commands.append({'args': arguments, 'exit': process.returncode, 'stdout': process.stdout, 'stderr': process.stderr,
                                 'transport_requests': requests()})
                assert (process.returncode == 0) == success, commands[-1]
                return process

            def requests():
                path = root / 'requests.jsonl'
                return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

            def core_state():
                if os.name == 'nt':
                    pointer = (store / 'windows-current.json').read_bytes()
                    active = store / json.loads(pointer)['current']
                else:
                    pointer = [os.readlink(store / name) if (store / name).exists() else None for name in ('current', 'previous')]
                    active = store / 'current'
                return {'pointer': pointer, 'receipt': (active / 'receipt.json').read_bytes(), 'binaries': {name: digest(active / (name + suffix)) for name in CORE}}

            cli('--bin-dir', str(bins), program=executable)
            expected_downloads = {item['browser_download_url'] for item in current_release['assets']
                                  if item['name'] != monitor_asset['name']}
            assert set(requests()) == expected_downloads | {f'https://api.github.com/repos/{REPOSITORY}/releases/latest'}, commands[-1]
            assert digest(destination) == old_hash and not auxiliary.exists()
            state_before = core_state()
            expected_binaries = {name: digest(args.bins / (name + suffix)) for name in CORE}
            assert state_before['binaries'] == expected_binaries, {'actual':state_before['binaries'], 'expected':expected_binaries}
            if os.name == 'nt':
                active = store / json.loads((store / 'windows-current.json').read_bytes())['current']
                shutil.copy2(helper, active / 'curl.exe')
            checks.append('actual older process updated exactly six core executables and left the legacy monitor unchanged')
            future = '.'.join([*new_version.split('.')[:2], str(int(new_version.split('.')[2]) + 10)])
            (root / 'latest.json').write_text(json.dumps(release(future, [])))
            normal = ('--repair-monitor-launcher', '--from-monitor-version', old_version, '--json')

            def untouched():
                assert digest(destination) == old_hash and core_state() == state_before
                assert not marker.exists(), 'An old unrestricted collector was executed during verification'

            before_requests = len(requests())
            cli('--repair-monitor-launcher', '--json', success=False)
            assert len(requests()) == before_requests
            untouched()
            checked = cli(*normal, '--check')
            assert json.loads(checked.stdout)['status'] == 'would_repair'
            untouched()
            assert not auxiliary.exists(), 'Check created a receipt or backup'
            assert not any(url.endswith('/latest') for url in requests()[before_requests:])
            checks.append('check verified the exact installed release without receipt, backup, launcher, or core mutation')
            other = root / 'other-bin'
            other.mkdir()
            cli(*normal, '--bin-dir', str(other), success=False)
            untouched()
            cli('--repair-monitor-launcher', '--from-monitor-version', new_version, success=False)
            untouched()
            preserved = root / ('legacy-preserved' + suffix)
            shutil.copy2(destination, preserved)
            destination.write_bytes(destination.read_bytes() + b'foreign bytes claiming the same version')
            foreign = digest(destination)
            cli(*normal, success=False)
            assert digest(destination) == foreign and not marker.exists()
            shutil.copy2(preserved, destination)
            destination.unlink()
            try:
                destination.symlink_to(preserved)
            except OSError as error:
                blocked.append('file symlink/reparse prerequisite: ' + str(error))
            else:
                cli(*normal, success=False)
                assert destination.is_symlink() and digest(preserved) == old_hash
                destination.unlink()
            shutil.copy2(preserved, destination)
            untouched()
            checks.append('unknown bytes, wrong source hint, other installation, and available symlink cases refused')

            raw = real_monitor.read_bytes()
            real_monitor.write_bytes(raw[:-1] + bytes([raw[-1] ^ 1]))
            cli(*normal, success=False)
            untouched()
            real_monitor.write_bytes(raw)
            for mutation in ('mutable', 'duplicate', 'missing digest', 'wrong origin'):
                changed = json.loads(json.dumps(current_release))
                item = next(a for a in changed['assets'] if a['name'] == monitor_asset['name'])
                if mutation == 'mutable': changed['immutable'] = False
                elif mutation == 'duplicate': changed['assets'].append(dict(item))
                elif mutation == 'missing digest': item.pop('digest')
                else: item['browser_download_url'] = 'https://example.invalid/monitor'
                (releases / ('v' + new_version + '.json')).write_text(json.dumps(changed))
                cli(*normal, success=False)
                untouched()
                assert 'https://example.invalid/monitor' not in requests()
            (releases / ('v' + new_version + '.json')).write_text(json.dumps(current_release))
            for source, label in ((helper, 'old collector'), (args.bins / ('pmux-mcp' + suffix), 'wrong executable role')):
                shutil.copy2(source, real_monitor)
                changed = json.loads(json.dumps(current_release))
                item = next(a for a in changed['assets'] if a['name'] == monitor_asset['name'])
                item.update(size=real_monitor.stat().st_size, digest='sha256:' + digest(real_monitor))
                (releases / ('v' + new_version + '.json')).write_text(json.dumps(changed))
                cli(*normal, success=False)
                untouched()
                checks.append(label + ' rejected before replacement; old collector never probed')
            shutil.copy2(original_monitor, real_monitor)
            (releases / ('v' + new_version + '.json')).write_text(json.dumps(current_release))
            for path in (store / 'update.lock', prefix / '.prismattyc-install.lock'):
                with held_lock(path):
                    cli(*normal, success=False)
                untouched()
            checks.append('both core-update and installation locks prevent mutation')
            if os.name == 'nt':
                with deny_windows_delete(destination):
                    cli(*normal, success=False)
                untouched()
                pending = json.loads((auxiliary / 'receipt.json').read_text())
                assert pending['installed']['sha256'] == new_hash and pending['previous']['fingerprint']['sha256'] == old_hash
                checks.append('Windows sharing failure preserved old launcher and a recoverable prepared receipt')
                repaired = cli('--repair-monitor-launcher', '--json')
            else:
                repaired = cli(*normal)
            assert json.loads(repaired.stdout)['status'] == 'repaired'
            assert digest(destination) == new_hash and core_state() == state_before and not marker.exists()
            saved = json.loads((auxiliary / 'receipt.json').read_text())
            backup = auxiliary / ('backup-' + old_hash)
            assert digest(backup) == old_hash and saved['installed']['sha256'] == new_hash
            assert saved['previous']['fingerprint']['sha256'] == old_hash
            receipt_before = (auxiliary / 'receipt.json').read_bytes()
            replayed = cli('--repair-monitor-launcher', '--json')
            assert json.loads(replayed.stdout)['status'] == 'current'
            assert (auxiliary / 'receipt.json').read_bytes() == receipt_before
            assert digest(destination) == new_hash and core_state() == state_before
            checks.append('same-version second-process repair installs only the matched frontend; replay is idempotent')
            # Seed the recorded pre-rename state from the operation's actual journal and backup.
            shutil.copy2(backup, destination)
            cli('--repair-monitor-launcher', '--json')
            assert digest(destination) == new_hash and core_state() == state_before and not marker.exists()
            checks.append('recorded old bytes plus prepared receipt resume to the same installed frontend')
            destination.write_bytes(destination.read_bytes() + b'foreign mutation')
            changed_hash = digest(destination)
            before = (auxiliary / 'receipt.json').read_bytes()
            cli('--repair-monitor-launcher', '--json', success=False)
            assert digest(destination) == changed_hash and (auxiliary / 'receipt.json').read_bytes() == before
            shutil.copy2(original_monitor, destination)
            destination.unlink()
            cli('--repair-monitor-launcher', '--json')
            assert digest(destination) == new_hash and core_state() == state_before
            before_rollback = {p.name: digest(p) for p in auxiliary.iterdir() if p.is_file()}
            cli('--rollback')
            assert digest(destination) == new_hash
            assert {p.name: digest(p) for p in auxiliary.iterdir() if p.is_file()} == before_rollback
            active = store / (json.loads((store / 'windows-current.json').read_text())['current'] if os.name == 'nt' else 'current')
            assert all(digest(active / (name + suffix)) == digest(args.old_pmux) for name in CORE)
            assert not (active / (MONITOR + suffix)).exists()
            assert not marker.exists() and not (root / 'runtime/no-daemon.sock').exists()
            checks.append('core rollback restores six old members and preserves auxiliary frontend, history, backup, and receipt')
            result.update(status='PARTIAL' if blocked else 'PASS', old_version=old_version, new_version=new_version,
                old_core_sha256=digest(args.old_pmux), new_monitor_sha256=new_hash, checks=checks, blocked=blocked,
                prepared_state='seeded from the actual journal and verified backup; no SIGKILL timing claim',
                windows_sharing='exercised' if os.name == 'nt' else 'requires native Windows')
    finally:
        (args.out / 'commands.json').write_text(json.dumps(commands, indent=2) + '\n')
        (args.out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps(result, indent=2))
    return 2 if blocked else 0


if __name__ == '__main__':
    raise SystemExit(main())
'@
    $path = Join-Path $proofRepo 'tests/native/monitor-launcher-update-e2e.py'
    [IO.File]::WriteAllText($path, $migrationDriver + "`n", [Text.UTF8Encoding]::new($false))
    if ((Get-FileHash -Algorithm SHA256 $path).Hash.ToLowerInvariant() -ne '34828446dadf63d662dc67f30b3517cc4511da42c9b4cff0a89ef4107e5275fc') { throw 'Proof overlay digest mismatch.' }
    $windowsProbe = @'
#[allow(dead_code)]
#[path = "../../../crates/prismattyc-mux/src/platform/console_vt.rs"]
mod console_vt;

#[cfg(windows)]
mod windows {
    use std::{fs, io, os::windows::process::CommandExt, path::PathBuf, process::Command};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
        System::Console::{
            AllocConsole, FreeConsole, GetConsoleMode, GetStdHandle, SetConsoleMode, SetStdHandle,
            DISABLE_NEWLINE_AUTO_RETURN, ENABLE_VIRTUAL_TERMINAL_INPUT,
            ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
            STD_OUTPUT_HANDLE,
        },
    };

    const IDS: [u32; 3] = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];

    struct Console {
        previous: [HANDLE; 3],
        handles: Vec<HANDLE>,
    }

    impl Drop for Console {
        fn drop(&mut self) {
            unsafe {
                for (id, handle) in IDS.into_iter().zip(self.previous) {
                    SetStdHandle(id, handle);
                }
                for handle in &self.handles {
                    CloseHandle(*handle);
                }
                FreeConsole();
            }
        }
    }

    fn check(success: i32) -> io::Result<()> {
        if success == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn isolated_console() -> io::Result<Console> {
        let previous = IDS.map(|id| unsafe { GetStdHandle(id) });
        unsafe { check(AllocConsole())? };
        let mut console = Console {
            previous,
            handles: Vec::new(),
        };
        for name in ["CONIN$", "CONOUT$"] {
            let wide: Vec<_> = name.encode_utf16().chain(Some(0)).collect();
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            console.handles.push(handle);
        }
        // Deliberately alias stdout/stderr, as a normal Windows console does.
        for (id, handle) in
            IDS.into_iter()
                .zip([console.handles[0], console.handles[1], console.handles[1]])
        {
            unsafe { check(SetStdHandle(id, handle))? };
        }
        Ok(console)
    }

    fn modes() -> io::Result<[u32; 3]> {
        let mut modes = [0; 3];
        for (id, mode) in IDS.into_iter().zip(&mut modes) {
            unsafe { check(GetConsoleMode(GetStdHandle(id), mode))? };
        }
        Ok(modes)
    }

    fn probe() -> io::Result<()> {
        let _console = isolated_console()?;
        let initial = modes()?;
        for input_vt in [false, true] {
            let input = if input_vt {
                initial[0] | ENABLE_VIRTUAL_TERMINAL_INPUT
            } else {
                initial[0] & !ENABLE_VIRTUAL_TERMINAL_INPUT
            };
            let output =
                (initial[1] | DISABLE_NEWLINE_AUTO_RETURN) & !ENABLE_VIRTUAL_TERMINAL_PROCESSING;
            unsafe {
                check(SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), input))?;
                check(SetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), output))?;
            }
            let before = modes()?;
            {
                let guard = super::console_vt::enter_console_vt();
                assert!(guard.stdout_ready());
                let active = modes()?;
                assert_eq!(active[0], input | ENABLE_VIRTUAL_TERMINAL_INPUT);
                assert_eq!(
                    active[1],
                    (output | ENABLE_VIRTUAL_TERMINAL_PROCESSING) & !DISABLE_NEWLINE_AUTO_RETURN
                );
                assert_eq!(active[1], active[2]);
            }
            assert_eq!(
                modes()?,
                before,
                "console mode leaked for input_vt={input_vt}"
            );
        }
        Ok(())
    }

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn curl_resolution() -> io::Result<()> {
        let directory = Scratch(std::env::temp_dir().join(format!(
            "pmux-curl-probe-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        )));
        fs::create_dir(&directory.0)?;
        let tools = directory.0.join("tools");
        fs::create_dir(&tools)?;
        let executable = std::env::current_exe()?;
        let caller = directory.0.join("caller.exe");
        fs::copy(&executable, &caller)?;
        fs::copy(&executable, tools.join("curl.exe"))?;
        let path = std::env::join_paths(std::iter::once(tools).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )))
        .unwrap();
        let call = || {
            Command::new(&caller)
                .arg("--spawn-curl")
                .env("PATH", &path)
                .output()
        };
        let inherited_path = call()?;
        assert!(inherited_path.status.success());
        let fixture = b"pmux-private-curl-fixture\n";
        let path_selected_fixture = inherited_path.stdout == fixture;
        fs::copy(&executable, directory.0.join("curl.exe"))?;
        let beside_executable = call()?;
        assert!(beside_executable.status.success());
        assert_eq!(beside_executable.stdout, fixture);
        println!("PASS curl beside executable selected; inherited PATH selected fixture={path_selected_fixture}");
        Ok(())
    }

    pub fn run() -> io::Result<()> {
        if std::env::current_exe()?
            .file_stem()
            .is_some_and(|name| name == "curl")
        {
            println!("pmux-private-curl-fixture");
            return Ok(());
        }
        if std::env::args().any(|arg| arg == "--spawn-curl") {
            let output = Command::new("curl").arg("--version").output()?;
            use std::io::Write;
            io::stdout().write_all(&output.stdout)?;
            assert!(output.status.success());
            return Ok(());
        }
        if std::env::args().any(|arg| arg == "--isolated-console") {
            probe()?;
            println!(
                "PASS original console modes restored with aliased outputs and VT input off/on"
            );
            return Ok(());
        }
        // Test only in a private child console, never in the CI runner's console.
        let output = Command::new(std::env::current_exe()?)
            .arg("--isolated-console")
            .creation_flags(0x0000_0008) // DETACHED_PROCESS
            .output()?;
        print!("{}", String::from_utf8_lossy(&output.stdout));
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "isolated console probe failed");
        curl_resolution()?;
        Ok(())
    }
}

fn main() -> std::io::Result<()> {
    #[cfg(windows)]
    windows::run()?;
    #[cfg(not(windows))]
    assert!(console_vt::enter_console_vt().stdout_ready());
    Ok(())
}
'@
    $path = Join-Path $proofRepo 'scripts/windows-console-probe/src/main.rs'
    [IO.File]::WriteAllText($path, $windowsProbe + "`n", [Text.UTF8Encoding]::new($false))
    if ((Get-FileHash -Algorithm SHA256 $path).Hash.ToLowerInvariant() -ne 'c712ce4bf406749a3920edec1e3cb623d9c275e840ea21bcffc29f6989dbb485') { throw 'Proof overlay digest mismatch.' }
}
Step 'security-posture' {
    Get-CimInstance Win32_OperatingSystem | Select-Object Caption,Version,OSArchitecture | ConvertTo-Json | Set-Content (Join-Path $proofResults 'os.json')
    if (Get-Command Get-MpComputerStatus -ErrorAction SilentlyContinue) {
        Get-MpComputerStatus | Select-Object AMServiceEnabled,AntivirusEnabled,RealTimeProtectionEnabled | ConvertTo-Json | Set-Content (Join-Path $proofResults 'defender.json')
    }
    'No Smart App Control, Defender, execution-policy, or other security-policy changes are made by this payload.'
}
Step 'python' {
    $existing = Get-Command python.exe -ErrorAction SilentlyContinue
    if ($existing -and $existing.Source -notlike '*\WindowsApps\*') {
        $versionProbe = Join-Path $proofRoot 'python-version.py'
        Set-Content -LiteralPath $versionProbe -Encoding UTF8 -Value 'import sys; sys.exit(0 if sys.version_info >= (3,11) else 1)'
        $versionProcess = Start-Process -FilePath $existing.Source -ArgumentList @($versionProbe) -Wait -PassThru -NoNewWindow
        if ($versionProcess.ExitCode -eq 0) { $script:proofPython = $existing.Source }
    }
    if (-not $script:proofPython) {
        $installer = Join-Path $proofRoot 'python-installer.exe'
        Invoke-WebRequest -UseBasicParsing -Uri 'https://www.python.org/ftp/python/3.12.10/python-3.12.10-amd64.exe' -OutFile $installer
        $signature = Get-AuthenticodeSignature -LiteralPath $installer
        if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch 'Python Software Foundation') { throw 'Python installer publisher verification failed.' }
        $installation = Start-Process -FilePath $installer -ArgumentList @('/quiet','InstallAllUsers=0','TargetDir=C:\proof\Python','PrependPath=0','Include_test=0','Include_launcher=0') -Wait -PassThru
        if ($installation.ExitCode -ne 0) { throw "Python installer exited $($installation.ExitCode)" }
        $script:proofPython = 'C:\proof\Python\python.exe'
    }
    $env:PATH = "$(Split-Path $proofPython);$env:PATH"
    Invoke-ProofNative $proofPython @('-c','import sys; assert sys.version_info >= (3,11); print(sys.version)')
}
Step 'dotnet' {
    if (-not (Get-Command dotnet -ErrorAction SilentlyContinue)) {
        $installer = Join-Path $proofRoot 'dotnet-install.ps1'
        Invoke-WebRequest -UseBasicParsing -Uri 'https://dot.net/v1/dotnet-install.ps1' -OutFile $installer
        & $installer -Channel 8.0 -InstallDir 'C:\proof\dotnet' -NoPath
        if ($LASTEXITCODE -ne 0) { throw 'dotnet SDK installation failed.' }
        $env:PATH = "C:\proof\dotnet;$env:PATH"
    }
    Invoke-ProofNative dotnet @('--info')
}
Step 'toolchain' { Invoke-ProofNative rustup @('toolchain','install','1.90.0','--profile','minimal') }
$env:RUSTUP_TOOLCHAIN = '1.90.0'
$env:CARGO_BUILD_JOBS = '2'
$env:CARGO_INCREMENTAL = '0'
$env:CARGO_TARGET_DIR = 'C:\proof\target'
Step 'console-modes' { Invoke-ProofNative cargo @('run','--locked','--manifest-path','scripts/windows-console-probe/Cargo.toml') }
Step 'bundle' {
    $code = @'
import hashlib,os,pathlib,tarfile,urllib.request
p=pathlib.Path(r"C:\proof\plugin-input.tgz")
with urllib.request.urlopen(os.environ["PROOF_BUNDLE_URL"],timeout=120) as r,p.open("xb") as f:
 while True:
  data=r.read(1024*1024)
  if not data:break
  f.write(data)
assert p.stat().st_size<=8*1024*1024
assert hashlib.sha256(p.read_bytes()).hexdigest()==os.environ["PROOF_BUNDLE_SHA256"]
out=pathlib.Path(r"C:\proof\plugin-bundle");out.mkdir()
with tarfile.open(p) as archive:
 for member in archive:
  assert member.isfile() and pathlib.PurePosixPath(member.name).name==member.name
  with archive.extractfile(member) as source,(out/member.name).open("xb") as target:target.write(source.read())
print("PASS exact shared guest input",os.environ["PROOF_BUNDLE_SHA256"])
'@
    $codePath = Join-Path $proofRoot ('proof-code-' + [guid]::NewGuid().ToString('n') + '.py')
    Set-Content -LiteralPath $codePath -Encoding UTF8 -Value $code
    Invoke-ProofNative $proofPython @($codePath)
}
Remove-Item Env:\PROOF_BUNDLE_URL
$env:PRISMATTYC_PLUGIN_BUNDLE_DIR = 'C:\proof\plugin-bundle'
Step 'native-permissions' {
    $code = @'
import importlib.util,tempfile,sys
from pathlib import Path
sys.path.insert(0,str(Path("scripts").resolve()))
s=importlib.util.spec_from_file_location("proof","scripts/test-plugin-runtime.py");m=importlib.util.module_from_spec(s);s.loader.exec_module(m)
with tempfile.TemporaryDirectory(prefix="plugin-acl-preflight-") as directory:m.private_windows_directory(Path(directory))
print("PASS native fixture permission setup and cleanup")
'@
    $codePath = Join-Path $proofRoot ('proof-code-' + [guid]::NewGuid().ToString('n') + '.py')
    Set-Content -LiteralPath $codePath -Encoding UTF8 -Value $code
    Invoke-ProofNative $proofPython @($codePath)
}
Step 'build-and-package' {
    Invoke-ProofNative powershell.exe @('-NoProfile','-NonInteractive','-File',(Join-Path $proofRepo 'scripts\release\build-windows.ps1'),'-Target','x86_64-pc-windows-msvc','-Output','C:\proof\package')
}
$proofBins = Join-Path $env:CARGO_TARGET_DIR 'x86_64-pc-windows-msvc\release'
Step 'frame-probe' {
    $env:CARGO_ENCODED_RUSTFLAGS = (& $proofPython scripts/release/plugin_bundle_provenance.py flags --target x86_64-pc-windows-msvc --crt-static).TrimEnd("`r","`n")
    if ($LASTEXITCODE -ne 0) { throw 'Native flag preparation failed.' }
    Invoke-ProofNative cargo @('+1.90.0','build','--release','--locked','--target','x86_64-pc-windows-msvc','-p','prismattyc-mux','--example','plugin_frame_probe')
}
Step 'extract-package' {
    $zip = @(Get-ChildItem 'C:\proof\package' -Filter 'prismattyc-*-x86_64-pc-windows-msvc.zip')
    if ($zip.Count -ne 1) { throw 'Expected one actual package ZIP.' }
    Expand-Archive -LiteralPath $zip[0].FullName -DestinationPath 'C:\proof\extracted'
    $payload = @(Get-ChildItem 'C:\proof\extracted' -Directory | Where-Object { Test-Path (Join-Path $_.FullName 'bin\pmux.exe') })
    if ($payload.Count -ne 1) { throw 'Expected one extracted payload.' }
    $script:proofPackagedBins = Join-Path $payload[0].FullName 'bin'
    Get-FileHash -Algorithm SHA256 $zip[0].FullName | Format-List
}
Step 'packaged-provenance' {
    Invoke-ProofNative $proofPython @('scripts/release/plugin_bundle_provenance.py','verify','--bins',$proofPackagedBins,'--bundle',$env:PRISMATTYC_PLUGIN_BUNDLE_DIR,'--out',(Join-Path $proofResults 'plugin-bundle.json'))
}
Step 'packaged-runtime' {
    Invoke-ProofNative $proofPython @('scripts/test-plugin-runtime.py','--bundle',$env:PRISMATTYC_PLUGIN_BUNDLE_DIR,'--bins',$proofPackagedBins,'--frame-probe',(Join-Path $proofBins 'examples\plugin_frame_probe.exe'),'--feature','production')
}
Step 'older-updater-migration' {
    Invoke-ProofNative $proofPython @('tests/native/monitor-launcher-update-e2e.py','--bins',$proofPackagedBins,'--fetch-old-version','0.3.52','--target','x86_64-pc-windows-msvc','--out',(Join-Path $proofResults 'monitor-cutover'))
}
Step 'msi-lifecycle' {
    Invoke-ProofNative powershell.exe @('-NoProfile','-NonInteractive','-File',(Join-Path $proofRepo 'scripts\release\prove-windows-msi.ps1'),'-PackageDir','C:\proof\package','-ProofPath',(Join-Path $proofResults 'msi.txt'))
}
Copy-Item -LiteralPath 'C:\proof\package' -Destination (Join-Path $proofResults 'package') -Recurse
Write-Output 'PASS exact frozen source and shared guest bytes; physical package provenance, real worker/live-terminal/MCP runtime, older-updater repair/sharing/rollback, and MSI lifecycle. No published release or security-policy changes.'
Write-Output 'exit: 0'
exit 0
