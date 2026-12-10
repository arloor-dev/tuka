#!/usr/bin/env python3
"""Bounded, self-cleaning integration runner; never changes user apps or preferences."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time

HERE = Path(__file__).resolve().parent
MAC = HERE.parent.parent
REPO = MAC.parent.parent
parser = argparse.ArgumentParser()
parser.add_argument('--output', type=Path)
parser.add_argument('--investigate', action='store_true', help='also run first-mouse/ordering and native scroll diagnostic experiments')
parser.add_argument('--real-app', default='MITM Desktop', help='read-only real-world window preflight; never sends input')
parser.add_argument('--cross-space', action='store_true', help='run only the fullscreen/other-Space live probe')
parser.add_argument('--cross-space-diagnostics', action='store_true', help='run the phase 1 lower-level input matrix in place of production assertions')
parser.add_argument('--cross-space-isolated', action='store_true', help='create a disposable fullscreen window and restore the real foreground at exit')
parser.add_argument('--cross-space-cycles', type=int, default=2, help='number of normal/minimized/hidden activation cycles')
parser.add_argument('--cross-space-mitm', type=int, metavar='WID', help='test the real MITM Desktop read-only and production scroll gate')
parser.add_argument('--cross-space-mitm-scroll', type=float, nargs=2, metavar=('RX', 'RY'),
                    help='also test down/up at the verified top-of-list sidebar point; requires --cross-space-mitm')
parser.add_argument('--cross-space-mitm-edge', choices=['top', 'bottom'], default='top',
                    help='starting list edge, verified visually before enabling the reversible scroll')
parser.add_argument('--configuration', choices=['debug', 'release'], default='debug')
options = parser.parse_args()
if not 1 <= options.cross_space_cycles <= 5:
    parser.error('--cross-space-cycles must be in 1..5')
if options.cross_space_mitm_scroll and not (options.cross_space_mitm and options.cross_space_diagnostics):
    parser.error('--cross-space-mitm-scroll requires --cross-space-mitm and --cross-space-diagnostics')
if (options.cross_space_mitm or options.cross_space_diagnostics or options.cross_space_isolated) and not options.cross_space:
    parser.error('cross-Space options require --cross-space')

def require_unlocked_session():
    # Query WindowServer directly; no fixture or input delivery is needed.
    probe = subprocess.run(['swift', '-e', '''
import CoreGraphics
import Foundation
let session = CGSessionCopyCurrentDictionary() as? [String: Any]
let value = session?["CGSSessionScreenIsLocked"]
let locked = (value as? Bool) ?? (value as? NSNumber)?.boolValue ?? false
exit(locked ? 3 : 0)
'''], capture_output=True, text=True, timeout=60)
    if probe.returncode == 3:
        print('BLOCKED: macOS screen is locked (CGSSessionScreenIsLocked=1); unlock the screen before running GUI integration tests.', flush=True)
        raise SystemExit(3)
    if probe.returncode != 0:
        print('BLOCKED: unable to determine macOS screen-lock state: ' + probe.stderr, flush=True)
        raise SystemExit(4)

require_unlocked_session()
output = options.output.resolve() if options.output else Path(tempfile.mkdtemp(
    prefix='tuka-cross-space-report-' if options.cross_space else 'tuka-red-report-'))
output.mkdir(parents=True, exist_ok=True)
checks = []
active = None
active_stop_file = None

def stop_group(proc):
    # This group was created for this test only. Reap descendants even after host exit.
    try:
        os.killpg(proc.pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    time.sleep(.08)
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    proc.wait()

def request_cross_space_stop(proc):
    active_stop_file.touch()
    try:
        proc.wait(timeout=22)
    except subprocess.TimeoutExpired:
        pass

def interrupt(signum, frame):
    if active:
        if active_stop_file is not None:
            request_cross_space_stop(active)
        stop_group(active)
    raise SystemExit(128 + signum)

signal.signal(signal.SIGTERM, interrupt)
signal.signal(signal.SIGINT, interrupt)

def run(name, args, cwd=MAC, timeout=120, stop_file=None):
    global active, active_stop_file
    start = time.monotonic()
    with (output / (name + '.log')).open('w') as log:
        active = subprocess.Popen([str(a) for a in args], cwd=cwd, stdout=log,
                                  stderr=subprocess.STDOUT, start_new_session=True)
        active_stop_file = stop_file
        try:
            code = active.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            if active_stop_file is not None:
                request_cross_space_stop(active)
            code = 124
        finally:
            stop_group(active)
            active = None
            active_stop_file = None
    checks.append(dict(name=name, exit=code, seconds=round(time.monotonic()-start, 2)))
    print(f'{"PASS" if code == 0 else "FAIL"} {name}: exit={code} ({checks[-1]["seconds"]}s)', flush=True)
    return code

def verify_source_contracts():
    # Structural contracts complement runtime probes without pressing global modifier keys.
    injector = (MAC/'Sources/MacCtlCore/EventInjector.swift').read_text()
    overlay = (MAC/'Sources/MacCtlCore/CursorOverlay.swift').read_text()
    bundle = (REPO/'scripts/bundle-macos.sh').read_text()
    contracts = []
    contracts.append(dict(scenario='S2.3', name='private event sources', pass_=('.privateState' in injector and 'EventSource: nil' not in injector and 'Event2Source: nil' not in injector),
                          detail='Require private-state event sources for mouse, key, Unicode and wheel; source audit, no physical modifier synthesis.'))
    activation = injector.split('private static func activateViaSystemEvents', 1)[1]
    contracts.append(dict(scenario='S3.3', name='bounded activation fallback (source contract)',
                          pass_=('proc.waitUntilExit()' not in activation and 'systemUptime < deadline' in activation and 'proc.terminate()' in activation),
                          detail='Require a bounded process deadline; actual activation latency is not measured against user apps.'))
    branch = overlay.split('func apply(event: OverlayEvent)', 1)[1].split('// Hide background badge', 1)[0]
    contracts.append(dict(scenario='S3.2', name='background virtual cursor suppression (source contract)',
                          pass_='hideCursorImmediately()' in branch and 'return' in branch,
                          detail='Background branch hides cursor before return; actual overlay subprocess is monitored separately. Pixel rendering is not asserted.'))
    contracts.append(dict(scenario='S3.2', name='overlay hides dock icon (source contract)',
                          pass_=('setActivationPolicy(.prohibited)' in overlay and 'let p = OverlayPanel(' in overlay
                                 and 'canBecomeKey: Bool { false }' in overlay and 'canBecomeMain: Bool { false }' in overlay
                                 and 'cp "$ROOT_DIR/computer-use/macos/.build/release/mac-ctl" "$APP_DIR/Contents/Helpers/mac-ctl"' in bundle
                                 and '"$APP_DIR/Contents/MacOS/mac-ctl"' not in bundle
                                 and 'mac-ctl.app' not in bundle),
                          detail='Require prohibited overlay activation, a non-key and non-main panel, and mac-ctl packaged as a bare executable in Contents/Helpers.'))
    for c in contracts:
        c['pass'] = c.pop('pass_')
        print(('PASS' if c['pass'] else 'FAIL')+' '+c['scenario']+' '+c['name'])
    (output/'contracts.json').write_text(json.dumps(contracts, indent=2))
    return any(not c['pass'] for c in contracts)

# Capture source identity without including unrelated workspace changes/content.
source_hashes = {str(p.relative_to(REPO)): hashlib.sha256(p.read_bytes()).hexdigest()
                 for p in sorted((MAC/'Sources').rglob('*.swift'))}
(output/'source-hashes.json').write_text(json.dumps(source_hashes, indent=2))
if options.cross_space:
    binary = MAC/'.build'/options.configuration/'mac-ctl'
    configuration = binary.parent
    code = run('build-'+options.configuration, ['swift', 'build', '-c', options.configuration])
    if code == 0:
        (output/'binary.json').write_text(json.dumps(dict(
            path=str(binary.resolve()), sha256=hashlib.sha256(binary.read_bytes()).hexdigest()), indent=2))
        with tempfile.TemporaryDirectory(prefix='tuka-cross-space-fixtures-') as temporary:
            temp = Path(temporary)
            host = temp/'CrossSpaceProbe'
            scratch = temp/'scratch'
            scratch.mkdir()
            frameworks = ['AppKit', 'ApplicationServices', 'CoreGraphics', 'CoreText', 'QuartzCore', 'ScreenCaptureKit']
            code = run('compile-CrossSpaceProbe', [
                'swiftc', '-swift-version', '5', '-I', configuration/'Modules',
                HERE/'CrossSpaceFixture.swift', HERE/'CrossSpaceProbe.swift',
                *sorted((configuration/'MacCtlCore.build').glob('*.swift.o')),
                *(argument for framework in frameworks for argument in ('-framework', framework)),
                '-o', host,
            ])
            if code == 0:
                argv = [host, binary, scratch, output/'cross-space.json', options.cross_space_cycles]
                if options.cross_space_mitm:
                    argv += [options.cross_space_mitm, *(options.cross_space_mitm_scroll or [])]
                if options.cross_space_mitm_edge == 'bottom':
                    argv.append('--bottom')
                if options.cross_space_isolated:
                    argv.append('--isolated')
                if options.cross_space_diagnostics:
                    argv.append('--diagnostics')
                try:
                    code = run('CrossSpaceProbe', argv, timeout=250, stop_file=scratch/'stop')
                finally:
                    # The probe saves the original PID/WID before creating any GUI fixture.
                    # Recheck after forced group cleanup, including timer or signal exits.
                    if (scratch/'recovery.json').exists():
                        recovered = run('cross-space-recovery', [host, '--recover', binary, scratch], timeout=32)
                        code = code or recovered
    changed = [p for p, digest in source_hashes.items() if hashlib.sha256((REPO/p).read_bytes()).hexdigest() != digest]
    checks.append(dict(name='production-source-unchanged-during-run', exit=int(bool(changed)), paths=changed))
    (output/'summary.json').write_text(json.dumps(checks, indent=2))
    print(f'Full results: {output}')
    contract_failures = verify_source_contracts()
    raise SystemExit(code or int(bool(changed) or contract_failures))

builds = [run('build-debug', ['swift', 'build']), run('build-release', ['swift', 'build', '-c', 'release'])]
run('swift-test', ['swift', 'test'])
run('go-test', ['go', 'test', './internal/computeragent/...', './internal/computerclient/...',
                '-gcflags=all=-N -l', '-count=1', '-timeout=120s'], cwd=REPO/'daemon', timeout=150)

with tempfile.TemporaryDirectory(prefix='tuka-red-fixtures-') as temporary:
    temp = Path(temporary)
    binary = MAC/'.build'/options.configuration/'mac-ctl'
    if builds == [0, 0]:
        (output/'binary.json').write_text(json.dumps(dict(path=str(binary.resolve()), sha256=hashlib.sha256(binary.read_bytes()).hexdigest()), indent=2))
        for name in ['BackgroundClick', 'BackgroundScroll', 'RedMatrix'] + (['PointerDeliveryProbe', 'ScrollInterpretation'] if options.investigate else []):
            host = temp/name
            if run('compile-'+name, ['swiftc', '-swift-version', '5', HERE/(name+'.swift'), '-o', host]) != 0:
                continue
            scratch = temp/(name+'-scratch')
            scratch.mkdir()
            # Compiled fixture removes Swift interpreter startup from UI timing.
            argv = [host] if name in ['PointerDeliveryProbe', 'ScrollInterpretation'] else [host, binary]
            if name == 'RedMatrix':
                argv += [output/'matrix.json', scratch]
            require_unlocked_session()
            run(name, argv, timeout=60 if name == 'RedMatrix' else 16)
        # Execute the private canvas's actual layer code without production edits.
        probe = temp/'OverlayProbe.swift'
        probe.write_text('\n'.join((p.read_text() for p in [MAC/'Sources/MacCtlCore/Models.swift', MAC/'Sources/MacCtlCore/CursorOverlay.swift', HERE/'OverlayRenderingProbe.swift'])))
        if run('compile-OverlayProbe', ['swiftc', '-swift-version', '5', probe, '-o', temp/'OverlayProbe']) == 0:
            run('OverlayProbe', [temp/'OverlayProbe'], timeout=5)
        run('real-app-windows', [binary, 'windows', '--app', options.real_app], timeout=4)
        real_listing = (output/'real-app-windows.log').read_text()
        real_rows = [line for line in real_listing.splitlines() if line.startswith('wid=')]
        visible_background = [line for line in real_rows if not any(tag in line for tag in ['[offscreen]', '[other-space]', '[hidden]', '[minimized]', '[front]'])]
        real_result = dict(scenario='S4.3', name='real-world preflight', status='UNVERIFIED',
                           detail='No visible background target; no input sent.' if not visible_background else 'Read-only preflight found a background target. Real-app scrolling is not attempted by the self-contained suite.',
                           windows=real_listing)
        (output/'real-world.json').write_text(json.dumps(real_result, indent=2))

contract_failures = verify_source_contracts()
changed = [p for p, digest in source_hashes.items() if hashlib.sha256((REPO/p).read_bytes()).hexdigest() != digest]
checks.append(dict(name='production-source-unchanged-during-run', exit=int(bool(changed)), paths=changed))
(output/'summary.json').write_text(json.dumps(checks, indent=2))
print(f'Full results: {output}')
raise SystemExit(int(any(c['exit'] for c in checks) or contract_failures))
