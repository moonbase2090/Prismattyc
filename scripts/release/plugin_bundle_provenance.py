#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Prepare a verified bundle or compare its identity with built native consumers."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import sys
import subprocess
import tempfile

from launch_timeout import launch_timeout

REPO = Path(__file__).resolve().parents[2]
CONSUMERS = ('pmux', 'pmuxd', 'pmux-mcp', 'prismattyc-host', 'pmux-activity-monitor')


def prepare():
    command = [sys.executable, str(REPO / 'scripts/release/prepare-plugin-bundle.py')]
    command.extend(['--target-dir', os.environ.get('CARGO_TARGET_DIR', str(REPO / 'target'))])
    explicit = os.environ.get('PRISMATTYC_PLUGIN_BUNDLE_DIR')
    if explicit:
        source = Path(explicit).resolve()
        pin = json.loads((source / 'bundle-pin.json').read_bytes())
        command.extend(['--candidate' if pin['source']['kind'] == 'candidate' else '--bundle', str(source)])
    return subprocess.check_output(command, cwd=REPO, text=True, encoding="utf-8").strip()


def bundle_path(bundle=None):
    value = bundle or os.environ.get('PRISMATTYC_PLUGIN_BUNDLE_DIR')
    if not value:
        raise ValueError('prepare a verified plug-in bundle before building or packaging')
    return Path(value).resolve()


def expected_identity(bundle):
    pin_bytes = (bundle / 'bundle-pin.json').read_bytes()
    pin = json.loads(pin_bytes)
    catalog_bytes = (bundle / 'pmux-plugins.json').read_bytes()
    receipt_bytes = (bundle / 'plugin-build-receipt.json').read_bytes()
    for label, data in [('catalog', catalog_bytes), ('receipt', receipt_bytes)]:
        if len(data) != pin[f'{label}_bytes'] or hashlib.sha256(data).hexdigest() != pin[f'{label}_sha256']:
            raise ValueError(f'prepared bundle {label} differs from its pin')
    packages = json.loads(catalog_bytes)['packages']
    if {entry['id'] for entry in packages} != {'org.moonbase.activity-monitor', 'org.moonbase.activity-connector'}:
        raise ValueError('packaging requires the real production plug-ins')
    return {
        'version': 1,
        'format': 'pmux-contained-plugin-consumer-v1',
        'catalog_sha256': pin['catalog_sha256'],
        'pin_sha256': hashlib.sha256(pin_bytes).hexdigest(),
        'receipt_sha256': pin['receipt_sha256'],
        'packages': sorted(packages, key=lambda entry: (entry['id'], entry['version'])),
    }


def verify_binaries(bins, bundle=None):
    bundle = bundle_path(bundle)
    expected = expected_identity(bundle)
    revision = subprocess.check_output(['git', 'rev-parse', '--short=12', 'HEAD'], cwd=REPO, text=True, encoding="utf-8").strip()
    suffix = '.exe' if os.name == 'nt' else ''
    matched = None
    # Empty update/config homes keep older launchers from forwarding to another executable.
    with tempfile.TemporaryDirectory(prefix='plugin-binary-probe-') as temporary:
        probe_env = {key:value for key,value in os.environ.items() if not key.startswith(('PMUX', 'PRISMATTYC_', 'XDG_'))}
        probe_env.update(HOME=temporary, USERPROFILE=temporary, APPDATA=temporary, LOCALAPPDATA=temporary,
            XDG_DATA_HOME=temporary, XDG_CONFIG_HOME=temporary, XDG_STATE_HOME=temporary, XDG_RUNTIME_DIR=temporary)
        for name in CONSUMERS:
            binary = Path(bins).resolve() / (name + suffix)
            # A foreign-architecture build's first launch is translated first; see launch_timeout.
            timeout = launch_timeout(binary)
            label = subprocess.check_output([str(binary), '--version'], text=True, encoding="utf-8", timeout=timeout, env=probe_env)
            if not label.startswith(name + ' '):
                raise ValueError(f'{name}: executable reports another binary role')
            data = subprocess.check_output([str(binary), '--plugin-bundle'], text=True, encoding="utf-8", timeout=timeout, env=probe_env)
            identity = json.loads(data)
            if identity.get('core_revision') != revision:
                raise ValueError(f'{name}: executable source revision differs from this checkout')
            actual = {key: identity.get(key) for key in expected}
            actual['packages'] = sorted(actual['packages'], key=lambda entry: (entry['id'], entry['version']))
            if actual != expected:
                raise ValueError(f'{name}: embedded plug-in bundle differs from the prepared bundle')
            if matched is not None and identity != matched:
                raise ValueError(f'{name}: plug-in consumers were built with different identities')
            matched = identity
    return {
        'identity': matched,
        'pin': json.loads((bundle / 'bundle-pin.json').read_bytes()),
        'build_receipt': json.loads((bundle / 'plugin-build-receipt.json').read_bytes()),
    }


def native_build_flags(target=None, crt_static=False):
    encoded = os.environ.get('CARGO_ENCODED_RUSTFLAGS')
    if encoded is not None:
        flags = encoded.split('\x1f') if encoded else []
    else:
        selected = os.environ.get('RUSTFLAGS')
        if selected is None:
            target = target or os.environ.get('CARGO_BUILD_TARGET')
            if target is None and any(key.startswith('CARGO_TARGET_') and key.endswith('_RUSTFLAGS') for key in os.environ):
                compiler = subprocess.check_output(['rustc', '+1.90.0', '-vV'], text=True, encoding="utf-8")
                target = next(line.removeprefix('host: ') for line in compiler.splitlines() if line.startswith('host: '))
            selected = os.environ.get('CARGO_TARGET_' + target.upper().replace('-', '_') + '_RUSTFLAGS', '') if target else ''
        flags = selected.split()
    if crt_static:
        flags.extend(['-C', 'target-feature=+crt-static'])
    roots = [
        (Path.home(), '/build-home'),
        (REPO, '/workspace'),
        (Path(os.environ.get('CARGO_HOME', Path.home() / '.cargo')), '/cargo-home'),
        (Path(os.environ.get('CARGO_TARGET_DIR', REPO / 'target')), '/build-target'),
    ]
    for source, replacement in roots:
        mapping = ['--remap-path-prefix', f'{source.resolve()}={replacement}']
        if not any(flags[index:index + 2] == mapping for index in range(len(flags) - 1)):
            flags.extend(mapping)
    return '\x1f'.join(flags)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('operation', choices=['prepare', 'verify', 'flags'])
    parser.add_argument('--bins', type=Path)
    parser.add_argument('--bundle', type=Path)
    parser.add_argument('--out', type=Path)
    parser.add_argument('--target')
    parser.add_argument('--crt-static', action='store_true')
    args = parser.parse_args()
    if args.operation == 'flags':
        print(native_build_flags(args.target, args.crt_static))
        return
    if args.target or args.crt_static:
        parser.error('--target and --crt-static apply only to flags')
    if args.operation == 'prepare':
        if args.bins or args.bundle or args.out:
            parser.error('prepare uses the reviewed pin or explicit PRISMATTYC_PLUGIN_BUNDLE_DIR')
        print(prepare())
        return
    if args.bins is None:
        parser.error('verify requires --bins')
    proof = verify_binaries(args.bins, args.bundle)
    text = json.dumps(proof, indent=2, sort_keys=True) + '\n'
    if args.out:
        args.out.write_text(text)
    else:
        print(text, end='')


if __name__ == '__main__':
    main()
