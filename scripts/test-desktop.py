"""Run isolated desktop tests over SSH, or explicitly on the Mac mini itself."""
import argparse
from desktop_tests.session_runs import tunnel
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
import hashlib
import io
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import uuid

from desktop_tests.suites import plan, SUITES, SCENES

ROOT = Path(__file__).resolve().parents[1]
MAC_CLIENT = ('desktop/macos/stage-update.sh', 'desktop/macos/credentials/client.m', 'desktop/macos/credentials/protocol.h')
INPUTS = ('desktop/Cargo.lock', 'desktop/Cargo.toml', 'desktop/build.rs', 'desktop/tuka.rc',
          'desktop/src', 'desktop/assets', 'crates/tuka-pty/Cargo.toml', 'crates/tuka-pty/src', 'desktop/terminal_libs.py', *MAC_CLIENT, 'testdata/session-runs/v1')
HOSTS = {'macos': 'macmini', 'windows': 'windows'}
# Keep macmini awake for the entire worker, including builds and gaps between replays.
# Tie assertions to the command, not a fixed timer or a detached background process.
WORKERS = {
    'macos': '/usr/bin/caffeinate -diu python3 -X utf8 -u scripts/desktop_tests/worker.py',
    'windows': 'powershell.exe -NoProfile -File scripts/desktop_tests/windows.ps1',
}
SSH = ['-oBatchMode=yes', '-oConnectTimeout=12', '-oServerAliveInterval=15']


def git(*args):
    return subprocess.check_output(['git', *args], cwd=ROOT)


def source(path):
    return (path.startswith('testdata/session-runs/v1/') and path.endswith('.json') or path in INPUTS[:4] or path in ('desktop/src/terminal/ghostty/bridge.c', 'desktop/terminal_libs.py') or path in MAC_CLIENT or path == 'desktop/src/terminal/LICENSES.txt'
            or path == 'crates/tuka-pty/Cargo.toml'
            or path.startswith(('desktop/src/', 'crates/tuka-pty/src/')) and path.endswith('.rs')
            or path.startswith('desktop/assets/') and Path(path).suffix in
            {'.svg', '.icns', '.ico', '.rgba', '.png'})


def package(archive, config):
    # No recursive filesystem copy, symlinks, ignored local files, git metadata or user fixtures.
    with tarfile.open(archive, 'w:gz') as tar:
        def add(name, data):
            item = tarfile.TarInfo(name)
            item.size = len(data)
            tar.addfile(item, io.BytesIO(data))

        def local(name):
            path = ROOT / name
            if path.is_symlink() or path.resolve() != path:
                raise ValueError('Refusing linked input: ' + name)
            return path.read_bytes()

        files = git('ls-files', '-z', '--cached', '--others', '--exclude-standard', '--', *INPUTS)
        for name in sorted(set(files.decode().split('\0'))):
            if source(name) and (ROOT / name).exists():
                add('candidate/' + name, local(name))
        if config.get('matrix'):
            import runpy
            libs = runpy.run_path(str(ROOT / 'desktop/terminal_libs.py'))
            keys = []
            if 'macos' in config['matrix']:
                keys.append('MAC')
            if 'windows' in config['matrix']:
                keys.extend(('WIN', 'PTY'))
            for key in keys:
                name = libs[key]
                add('terminal-archives/' + name, libs['archive'](name).read_bytes())
        if config['baseline']:
            ref = config['baseline']
            # Older baselines predate the XPC client; archive rejects absent pathspecs.
            paths = git('ls-tree', '--name-only', '-z', ref, '--', *INPUTS).decode().split('\0')
            tree = git('archive', '--format=tar', ref, '--', *filter(None, paths))
            with tarfile.open(fileobj=io.BytesIO(tree)) as snapshot:
                for item in snapshot:
                    if item.isfile() and source(item.name):
                        add('baseline/' + item.name, snapshot.extractfile(item).read())
        for name in ('bench-timeline.py', 'test-desktop-ui.py', 'desktop_tests/suites.py',
                     'desktop_tests/worker.py', 'desktop_tests/metrics.py', 'desktop_tests/mac_replay.py',
                     'desktop_tests/windows.ps1',
                     'desktop_tests/uia.ps1', 'desktop_tests/memory.ps1', 'desktop_tests/activate.swift'):
            add('scripts/' + name, local('scripts/' + name))
        add('config.json', json.dumps(config).encode())


def local_mac(platform, archive, out, run_id, cancel):
    if platform != 'macos' or sys.platform != 'darwin' or json.loads(subprocess.check_output(
            ['system_profiler', 'SPHardwareDataType', '-json'], timeout=15)
            )['SPHardwareDataType'][0]['machine_name'] != 'Mac mini':
        raise RuntimeError('local worker requires the Mac mini test host')
    folder = Path.home() / 'tuka-desktop-tests' / run_id
    folder.mkdir(mode=0o700, parents=True)
    dest = out / platform
    dest.mkdir()
    env = {k: v for k, v in os.environ.items() if k in (
        'HOME', 'USER', 'LOGNAME', 'PATH', 'LANG', 'TMPDIR', 'LC_ALL', 'SHELL', 'DEVELOPER_DIR')}
    with (dest / 'transport.log').open('wb') as log:
        subprocess.run(['tar', '-xzf', archive], cwd=folder, check=True, env=env)
        shutil.copyfile(out / 'config.json', folder / 'config.json')
        cases = json.loads((out / 'config.json').read_text())['matrix'][platform]
        with tunnel(None, folder, SSH, cases), subprocess.Popen(shlex.split(WORKERS[platform]), cwd=folder, env=env,
                              start_new_session=True, stdin=subprocess.DEVNULL,
                              stdout=log, stderr=subprocess.STDOUT) as proc:
            while proc.poll() is None:
                if cancel.wait(1):
                    (folder / 'cancel').touch()
                    break
            proc.wait()
    shutil.copytree(folder / 'results', dest / 'results')
    report = json.loads((dest / 'results/report.json').read_text(encoding='utf8'))
    if not report['complete'] or proc.returncode != report['exit_code']:
        raise RuntimeError(f'incomplete local worker: {folder}')
    shutil.rmtree(folder)
    print((dest / 'results/summary.md').read_text(encoding='utf8'), flush=True)
    return dict(host='macmini-local', status=report['status'], failed=report['failed'])


def remote(platform, archive, out, run_id, cancel):
    host = HOSTS[platform]
    win = platform == 'windows'
    folder = 'tuka-desktop-tests/' + run_id
    dest = out / platform
    dest.mkdir()
    status = {'host': host, 'status': 'error'}
    print(f'{host}: {folder}', flush=True)
    with (dest / 'transport.log').open('wb') as log:
        def call(cmd, timeout=120, check=True):
            return subprocess.run(cmd, timeout=timeout, check=check, stdout=log,
                                  stderr=subprocess.STDOUT, start_new_session=True)

        def ssh(command, **kwargs):
            return call(['ssh', *SSH, host, command], **kwargs)

        try:
            ssh(f'New-Item -Type Directory {folder} -ErrorAction Stop' if win else
                f'umask 077; mkdir -p tuka-desktop-tests && mkdir {folder}')
            call(['scp', *SSH, '-q', str(archive), f'{host}:{folder}/input.tgz'], timeout=600)
            launch = WORKERS[platform]
            # Keep the control channel alive on Ctrl-C until the remote task's finally
            # has unregistered it. Do not send an interrupt to unrelated desktop apps.
            cases = json.loads((out / 'config.json').read_text())['matrix'][platform]
            with tunnel(host, folder, SSH, cases) as forwarding:
                cmd = ['ssh', *SSH, *forwarding, host, f'cd {folder} && tar -xzf input.tgz && {launch}']
                with subprocess.Popen(cmd, stdout=log, stderr=subprocess.STDOUT, start_new_session=True) as result:
                    deadline = time.monotonic() + 6*3600
                    try:
                        while result.poll() is None:
                            if cancel.wait(1) or time.monotonic() >= deadline:
                                ssh(f'cd {folder} && ' + ('New-Item cancel -Type File' if win else 'touch cancel'),
                                    check=False, timeout=20)
                                result.wait(timeout=60)
                                break
                    finally:
                        if result.poll() is None:
                            result.kill()
            call(['scp', *SSH, '-qr', f'{host}:{folder}/results', str(dest)])
            report = json.loads((dest / 'results/report.json').read_text(encoding='utf8'))
            if cancel.is_set() or not report['complete'] or result.returncode != report['exit_code']:
                raise RuntimeError(f"incomplete run or SSH exit mismatch ({result.returncode})")
            status.update(status=report['status'], failed=report['failed'])
            # Remove only this run after a complete transfer. Never touch other runs or Cargo caches.
            ssh(f'Remove-Item -LiteralPath {folder} -Recurse -Force -ErrorAction Stop' if win else
                f'rm -rf -- {folder}')
        except Exception as exc:
            status.update(status='error', error=str(exc), remote=folder)
    print(f'{host}: {status}', flush=True)
    return status


def parse(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('level', choices=['smoke', 'regression', 'performance', 'soak', 'full'])
    parser.add_argument('--platform', choices=['all', *HOSTS], default='all')
    parser.add_argument('--local-macmini', action='store_true', help='Run directly on the Mac mini without SSH')
    parser.add_argument('--suite', nargs='+', choices=(*SUITES, 'terminal-pty', 'async-client', 'session-runs'), help='Select regression modules')
    parser.add_argument('--baseline', help='Trusted local Git revision (default HEAD for performance/full)')
    parser.add_argument('--scenes', nargs='+', choices=SCENES)
    parser.add_argument('--quick', action='store_true', help='One short diagnostic pair; never an acceptance run')
    parser.add_argument('--dry-run', action='store_true', help='Print the matrix without connecting or building')
    args = parser.parse_args(argv)
    if args.local_macmini and args.platform != 'macos':
        parser.error('--local-macmini requires --platform macos')
    if args.suite and args.level != 'regression':
        parser.error('--suite requires regression')
    if 'terminal-pty' in (args.suite or []) and args.platform != 'macos':
        parser.error('terminal-pty requires --platform macos')
    if args.level != 'performance' and (args.quick or args.scenes):
        parser.error('--quick / --scenes require performance; full cannot be shortened')
    if args.baseline and args.level not in ('performance', 'full', 'soak') and not (
            args.platform == 'macos' and args.suite == ['accessibility']):
        parser.error('--baseline requires performance, soak, full or isolated macOS accessibility')
    if args.level in ('performance', 'full') and not args.baseline:
        args.baseline = 'HEAD'
    if args.baseline:
        try:
            args.baseline = git('rev-parse', '--verify', '--end-of-options', args.baseline+'^{commit}').decode().strip()
        except subprocess.CalledProcessError:
            parser.error('baseline must resolve to a local commit')
    return args


def main():
    args = parse()
    platforms = list(HOSTS) if args.platform == 'all' else [args.platform]
    config = dict(vars(args), head=git('rev-parse', 'HEAD').decode().strip(),
                  dirty=bool(git('status', '--porcelain', '--', *INPUTS)),
                  matrix={p: plan(args, p) for p in platforms})
    if args.dry_run:
        print(json.dumps(config, indent=2))
        return 0
    run_id = datetime.now(timezone.utc).strftime('%Y%m%dT%H%M%SZ-') + uuid.uuid4().hex[:10]
    out = ROOT / 'desktop/target/desktop-tests' / run_id
    out.mkdir(parents=True)
    print(out, flush=True)
    with tempfile.TemporaryDirectory() as tmp:
        archive = Path(tmp) / 'input.tgz'
        package(archive, config)
        config['archive_sha256'] = hashlib.sha256(archive.read_bytes()).hexdigest()
        (out / 'config.json').write_text(json.dumps(config, indent=2), encoding='utf8')
        cancel = threading.Event()
        previous = signal.signal(signal.SIGINT, lambda *_: cancel.set())
        try:
            with ThreadPoolExecutor(max_workers=len(platforms)) as pool:
                worker = local_mac if args.local_macmini else remote
                jobs = {p: pool.submit(worker, p, archive, out, run_id, cancel) for p in platforms}
                results = {p: job.result() for p, job in jobs.items()}
        finally:
            signal.signal(signal.SIGINT, previous)
    (out / 'index.json').write_text(json.dumps(results, indent=2), encoding='utf8')
    if cancel.is_set():
        return 130
    return int(any(r['status'] not in ('passed', 'diagnostic') for r in results.values()))


if __name__ == '__main__':
    sys.exit(main())
