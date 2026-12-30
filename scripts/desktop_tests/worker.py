"""Remote-only worker. CWD is the unique run directory prepared by test-desktop.py."""
import contextlib
import ctypes
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import runpy
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import traceback

from suites import EnvironmentMismatch, PTY_CASES, SCENES, replay_env, terminal_profiles, validate
import metrics
from mac_replay import MacReplay

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = ROOT / 'results'
WIN = sys.platform == 'win32'
PLATFORM = 'windows' if WIN else 'macos'
EXT = '.exe' if WIN else ''
CARGO = Path.home() / '.cargo/bin' / ('cargo' + EXT)
TARGET = ROOT.parent / 'target'
DRIVER = ROOT / ('driver' + EXT)
RELEASE = ROOT / ('candidate-bin' + EXT)
BASE = ROOT / ('baseline-bin' + EXT)


def save(name, data):
    path = OUT / name
    tmp = path.with_suffix('.tmp')
    tmp.write_text(json.dumps(data, indent=2, ensure_ascii=False, allow_nan=False), encoding='utf8')
    tmp.replace(path)


@contextlib.contextmanager
def isolated():
    # Old releases used tuka-replay-<PID>. Never let even a reused PID see another run.
    with tempfile.TemporaryDirectory(dir=ROOT) as tmp:
        old = os.environ.copy()
        try:
            os.environ.update(TEMP=tmp, TMP=tmp, TMPDIR=tmp)
            yield Path(tmp)
        finally:
            os.environ.clear()
            os.environ.update(old)


def command(cmd, name, timeout, **kwargs):
    with (OUT / (name + '.log')).open('wb') as log:
        subprocess.run(cmd, stdout=log, stderr=subprocess.STDOUT, timeout=timeout, check=True, **kwargs)


def cargo(name, *args, version='candidate', dest=None, test_args=()):
    src = ROOT / version / 'desktop'
    os.environ['TUKA_TERMINAL_ARCHIVES'] = str(ROOT / 'terminal-archives')
    if not WIN:
        os.environ['MACOSX_DEPLOYMENT_TARGET'] = '14.0'
    # The shared target contains third-party dependencies. Always invalidate path inputs
    # after archive extraction, including when switching revisions with identical mtimes.
    for path in src.rglob('*'):
        if path.is_file():
            path.touch()
    command([CARGO, *args, '--offline', '--locked', *test_args], name, 2700, cwd=src)
    if args[0] == 'test':
        text = (OUT / (name + '.log')).read_text(encoding='utf8', errors='replace')
        result = re.search(r'test result: ok\. ([1-9]\d*) passed; 0 failed; (\d+) ignored;', text)
        if not result:
            raise AssertionError('missing nonempty passing test result')
        summary = dict(passed=int(result[1]), ignored=int(result[2]))
        if name == 'terminal-native':
            match = re.search(r'terminal: 30 sessions, echo p50=(\d+)us p95=(\d+)us', text)
            if not match or not re.search(r'terminal: 100000 lines .+, history=5000', text):
                raise AssertionError('missing native stress evidence')
            summary.update(grid_p50_us=int(match[1]), grid_p95_us=int(match[2]))
            summary.update(terminal_profiles(text))
        if not WIN and name in ('default', 'timeline', 'minimal'):
            for test in ('native_round_trip', 'profile_free_platform_shell', 'macos_system_tui_and_repl',
                         'close_reaps_hup_ignoring_foreground_job', 'paste_bytes',
                         'bounded_writes_late_resize_and_final_wake', 'blocked_writer_exit_and_reopen',
                         'paste_utf8_boundaries_and_normalization'):
                if not re.search(r'^test terminal::.*::' + test + r' \.\.\. ok$', text, re.M):
                    raise AssertionError('missing terminal test: ' + test)
        return summary
    if dest:
        built = TARGET / ('release' if '--release' in args else 'debug') / ('tuka' + EXT)
        shutil.copy2(built, dest)
        if WIN and version == 'candidate':
            for file in ('ghostty-vt.dll', 'conpty.dll', 'OpenConsole.exe'):
                shutil.copy2(built.parent / file, dest.parent / file)
        return {'sha256': hashlib.sha256(dest.read_bytes()).hexdigest(), 'bytes': dest.stat().st_size}


def unlocked():
    if not WIN and b'"CGSSessionScreenIsLocked"=Yes' in subprocess.check_output(
            ['ioreg', '-n', 'Root', '-d1'], timeout=10):
        raise EnvironmentMismatch('macOS session locked')


def replay(binary, case, name, renderer=None):
    unlocked()
    if case in ('terminal', 'ax', *PTY_CASES):
        build = 'build-baseline' if binary == BASE else 'build-candidate'
        digest = next(c['result']['sha256'] for c in report['cases'] if c['name'] == build)
        metrics.verify_binary(binary, digest)
    with isolated() as tmp, (OUT / (name + '.log')).open('wb') as log:
        env = dict(os.environ, **replay_env(case))
        if case in ('session-runs', 'async-client'):
            handoff = ROOT / 'handoff'
            if not handoff.is_file():
                raise RuntimeError(f'missing {case} fixture')
            env['TUKA_RUN_HANDOFF'] = str(handoff)
        if renderer:
            env['TUKA_TIMELINE_RENDERER'] = renderer
        if case == 'terminal':
            env['TUKA_BENCH_TERMINAL_IMAGES'] = '1'
        if case == 'terminal' and not WIN:
            env['TUKA_BENCH_AX'] = '1'
        if case in PTY_CASES:
            env = {k: env[k] for k in ('TMPDIR', 'TEMP', 'TMP', 'TUKA_TIMELINE_RENDERER')}
            env.update(HOME=str(tmp), TUKA_DATA_DIR=str(tmp / 'data'), PATH='/usr/bin:/bin',
                       LANG='en_US.UTF-8', TUKA_BENCH_SCENE='S6', TUKA_BENCH_VERIFY=case)
        proc = subprocess.Popen([binary, '--timeline-bench'], env=env,
                                stdout=log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
        try:
            if case == 'isolation':
                stale = tmp / f'tuka-replay-{proc.pid}'
                stale.mkdir()
                marker = stale / 'settings.json'
                marker.write_bytes(b'test marker')
            if case == 'ax' or (case in ('terminal', 'pty-input') and not WIN):
                subprocess.run([ROOT / 'activate', str(proc.pid)], timeout=4, check=True)
            if WIN and case == 'terminal':
                try:
                    result = powershell('uia.ps1', proc.pid, '-Terminal')
                except Exception:
                    proc.wait(timeout=40)  # Keep the independent grid/assertion log.
                    raise
                if 'PASS: terminal UIA' not in result:
                    raise AssertionError(result)
                print(result, flush=True)
            proc.wait(timeout=40)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
            if case in PTY_CASES:
                log.flush()
                raw = Path(log.name).read_text(encoding='utf8', errors='replace')
                recorders = set(re.findall(r'^recorder tab=(\d+) pid=(\d+) ', raw, re.M))
                pids = {int(pid) for _, pid in recorders}
                deadline = time.monotonic() + 3
                for pid in sorted(pids):
                    if pid <= 1:
                        raise AssertionError('invalid recorder PID')
                    while True:
                        try:
                            os.kill(pid, 0)
                        except ProcessLookupError:
                            break
                        if time.monotonic() >= deadline:
                            raise AssertionError(f'fixture PID {pid} still present')
                        time.sleep(.025)
                # Input replaces the first tab, then fills all 16 live slots across groups.
                expected = 1 + 16 if case == 'pty-input' else 2
                tabs = {int(tab) for tab, _ in recorders}
                if not proc.returncode and (tabs != set(range(1, expected + 1)) or
                                            len(pids) != expected or len(recorders) != expected):
                    raise AssertionError(f'expected {expected} stable tab/PID pairs, got {sorted(recorders)}')
                print(f'{case}: recorder PIDs {sorted(pids)} gone', flush=True)
        text = Path(log.name).read_text(encoding='utf8', errors='replace')
        validate(case, proc.returncode, text, macos=not WIN)
        if case == 'isolation' and (marker.read_bytes() != b'test marker' or
                                    list(tmp.glob('tuka-replay-*')) != [stale]):
            raise AssertionError('replay touched isolated preferences')
        return [line for line in text.splitlines() if line.startswith(
            ('PASS:', 'terminal-input-paint:', 'terminal-hidden:', 'terminal-paint:',
             'terminal-ui:', 'terminal-runs:', 'terminal:'))]


def powershell(script, pid, *flags):
    cmd = ['powershell.exe', '-NoProfile', '-File', HERE / script, str(pid), *flags]
    p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=18)
    text = p.stdout.decode('utf-8-sig', errors='replace').strip()
    if p.returncode:
        raise RuntimeError(f'{script} exit {p.returncode}: {text}')
    return text


def memory(pid):
    if WIN:
        return json.loads(powershell('memory.ps1', pid))
    return {'footprint': bench['sample'](pid)[2]}


def fixture(case):
    d = driver['Driver'](DRIVER)
    d.deadline += 120
    try:
        for _ in range(40):
            windows = d.send('windows')['windows']
            if len(windows) == 2:
                break
            time.sleep(.1)
        else:
            raise AssertionError('fixture not ready')
        d.send('target ' + str(windows[0]['id']))
        d.node('id:gallery')
        if case == 'uia':
            result = powershell('uia.ps1', d.proc.pid)
            if 'PASS: UIA' not in result:
                raise AssertionError(result)
        else:
            result = {}
            for i in range(31):
                if i:
                    d.click('id:gallery')
                    d.click('id:img-viewer-next')
                    d.status('page=Some(1)')
                    d.click('id:img-viewer-close')
                    d.status('page=None')
                if i in (0, 5, 15, 30):
                    result[str(i)] = memory(d.proc.pid)
            time.sleep(3)
            result['settled'] = memory(d.proc.pid)
        d.send('quit')
        if d.proc.wait(6):
            raise RuntimeError('fixture exited abnormally')
        return result
    finally:
        d.close()


def functional(case):
    unlocked()
    if case == 'driver':
        with isolated():
            command([sys.executable, '-X', 'utf8', HERE.parent / 'test-desktop-ui.py', '--binary', DRIVER],
                    case, 115)
    elif case in ('uia', 'gallery'):
        with isolated():
            return fixture(case)
    elif case in ('ax', 'baseline-ax'):
        for i in range(3):
            try:
                return replay(BASE if case == 'baseline-ax' else RELEASE, 'ax', f'{case}-{i+1}')
            except EnvironmentMismatch:
                if i == 2:
                    raise
    elif case == 'terminal':
        return [replay(RELEASE, case, 'terminal-' + renderer, renderer) for renderer in ('virtual', 'legacy')]
    elif case == 'isolation':
        return [replay(RELEASE, case, f'isolation-{i+1}') for i in range(3)]
    else:
        return replay(RELEASE, case, case)


def measure(scene, version, rep, name):
    from types import SimpleNamespace
    args = SimpleNamespace(binary=BASE if version == 'baseline' else RELEASE,
                           soak=scene == 'soak', ax=False, manual=False, workspace=True,
                           steady_caret=False, steady_scrollbar=False, neutral_focus=False,
                           idle_probe=scene == 'idle', scale=15 if scene == 'soak' else .1 if config['quick'] else 1)
    extra = []
    stop = threading.Event()
    sampler = None

    def monitor(proc):
        start = time.monotonic()
        while not stop.wait(4 if not extra else 28):
            try:
                extra.append(dict(seconds=time.monotonic()-start, **memory(proc.pid)))
            except Exception as exc:
                extra.append({'error': str(exc)})

    def started(proc):
        nonlocal sampler
        if WIN and args.soak:
            sampler = threading.Thread(target=monitor, args=(proc,))
            sampler.start()

    with isolated():
        try:
            row = bench['run'](args, {'idle': 'S3', 'soak': 'S4'}.get(scene, scene),
                               'virtual', rep, launch=subprocess.Popen if WIN else MacReplay, on_start=started)
        finally:
            stop.set()
            if sampler:
                sampler.join()
    row.update(version=version, probe=scene, system_memory=extra, scale=args.scale)
    save(name + '.json', row)
    return row


def run_case(name, fn, *args, **kwargs):
    start = time.monotonic()
    print('START', name, flush=True)
    record = {'name': name, 'status': 'passed'}
    report['cases'].append(record)
    try:
        record['result'] = fn(*args, **kwargs)
        if isinstance(record['result'], dict) and record['result'].get('failures'):
            record['status'] = 'failed'
    except (Exception, SystemExit) as exc:
        record['status'] = 'invalid' if isinstance(exc, EnvironmentMismatch) else 'failed'
        record['error'] = str(exc)
        traceback.print_exc()
    record['seconds'] = round(time.monotonic() - start, 2)
    if record['status'] != 'passed':
        report['failed'].append(name)
    print(record['status'], name, flush=True)
    save('report.json', report)
    return record['status'] == 'passed'


def exercise():
    cases = config['matrix'][PLATFORM]
    probes = [case for case in cases if case in (*SCENES, 'soak')]
    debug = {'driver', 'gallery', 'uia'}
    report.update(os=platform.platform(), python=platform.python_version(),
                  cargo=subprocess.check_output([CARGO, '-V'], text=True, timeout=10).strip())
    if 'build' in cases:
        run_case('check', cargo, 'check', 'check', '--all-targets', '--features', 'timeline-bench')
        for name, flags in [('release', []), ('release-minimal', ['--no-default-features'])]:
            path = ROOT / (name + EXT)
            if run_case(name, cargo, name, 'build', '--release', '--bin', 'tuka', *flags, dest=path):
                run_case(name + '-denies-driver', deny_driver, path)
        run_case('streaming-probe', cargo, 'streaming-probe', 'test', '--release',
                 '--features', 'timeline-bench', 'streaming_cpu_probe',
                 test_args=('--', '--ignored', '--nocapture'))
    if 'unit' in cases:
        for name, flags in [('default', []), ('timeline', ['--features', 'timeline-bench']),
                            ('minimal', ['--no-default-features'])]:
            run_case(name, cargo, name, 'test', *flags)
    if 'terminal' in cases:
        run_case('terminal-native', cargo, 'terminal-native', 'test', '--release',
                 '--features', 'timeline-bench', 'terminal_native_stress',
                 test_args=('--', '--ignored', '--nocapture'))
    if not WIN and {'ax', 'terminal', 'terminal-pty'}.intersection(cases):
        command(['swiftc', HERE / 'activate.swift', '-o', ROOT / 'activate'], 'activate', 120)
    if (probes or cases == ['ax']) and config['baseline']:
        run_case('build-baseline', cargo, 'build-baseline', 'build', '--release', '--features',
                 'timeline-bench', version='baseline', dest=BASE)
        if cases == ['ax'] and BASE.exists():
            run_case('baseline-ax', functional, 'baseline-ax')
    if debug.intersection(cases):
        run_case('build-driver', cargo, 'build-driver', 'build', '--features', 'ui-driver', dest=DRIVER)
    if set(cases) - debug - {'unit', 'build'}:
        run_case('build-candidate', cargo, 'build-candidate', 'build', '--release', '--features',
                 'timeline-bench', dest=RELEASE)
        if RELEASE.exists():
            run_case('bench-denies-driver', deny_driver, RELEASE)
    for case in cases:
        if case in ('unit', 'build'):
            continue
        if case == 'terminal-pty':
            if RELEASE.exists():
                for stage in PTY_CASES:
                    run_case(stage, replay, RELEASE, stage, stage)
            continue
        if case in probes:
            run_case(case, metrics.compare, case, config, measure, OUT)
        else:
            run_case(case, functional, case)


def deny_driver(binary):
    with isolated():
        p = subprocess.run([binary, '--ui-driver'], env=dict(os.environ, GPUI_KIT_DRIVER='stdin'),
                           timeout=8, capture_output=True)
        if p.returncode != 2:
            raise AssertionError(f'Release driver exit {p.returncode}, expected 2')


def watch_cancel():
    while True:
        if (ROOT / 'cancel').exists():
            if WIN:
                subprocess.run(['taskkill', '/F', '/T', '/PID', str(os.getpid())])
            else:
                os.killpg(os.getpgrp(), signal.SIGTERM)
            return
        time.sleep(1)


if __name__ == '__main__':
    if ROOT.parent.name != 'tuka-desktop-tests' or Path.cwd() != ROOT or sys.platform not in ('darwin', 'win32'):
        sys.exit('Use scripts/test-desktop.py on the controller')
    OUT.mkdir()
    log = (OUT / 'worker.log').open('w', encoding='utf8', buffering=1)
    sys.stdout = sys.stderr = log
    os.dup2(log.fileno(), 2)
    config = json.loads((ROOT / 'config.json').read_text(encoding='utf8'))
    report = dict(platform=PLATFORM, config=config, complete=False, cases=[], failed=[])
    lock = (ROOT.parent / 'worker.lock').open('a+b')
    try:
        if WIN:
            import msvcrt
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
            ctypes.windll.kernel32.SetThreadExecutionState(0x80000003)
            ctypes.windll.kernel32.SetErrorMode(2)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            if os.getpgrp() != os.getpid():
                os.setpgrp()
            signal.signal(signal.SIGTERM, signal.default_int_handler)
        threading.Thread(target=watch_cancel, daemon=True).start()
        os.environ.update(CARGO_PROFILE_DEV_DEBUG='0', CARGO_TARGET_DIR=str(TARGET),
                          PATH=str(CARGO.parent) + os.pathsep + os.environ['PATH'])
        for key in list(os.environ):
            if key.startswith(('TUKA_', 'GPUI_KIT_DRIVER')):
                del os.environ[key]
        bench = runpy.run_path(str(HERE.parent / 'bench-timeline.py'))
        driver = runpy.run_path(str(HERE.parent / 'test-desktop-ui.py'))
        if set(config['matrix'][PLATFORM]) - {'unit', 'build'}:
            unlocked()
        exercise()
    except (Exception, SystemExit) as exc:
        traceback.print_exc()
        report['failed'].append('worker: ' + str(exc))
    finally:
        lock.close()
        if WIN:
            ctypes.windll.kernel32.SetThreadExecutionState(0x80000000)
    code = int(bool(report['failed']))
    report.update(complete=True, exit_code=code,
                  status='failed' if code else 'diagnostic' if config['quick'] else 'passed')
    save('report.json', report)
    (OUT / 'summary.md').write_text(metrics.markdown(report), encoding='utf8')
    sys.exit(code)
