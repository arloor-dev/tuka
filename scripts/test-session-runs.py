"""Run on an isolated emulator, never against a paired device or production daemon."""
import argparse
import contextlib
import tempfile
import shutil
from harness_parity import oracle
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import xml.etree.ElementTree as ET
from desktop_tests.session_runs import fixture, ROOT

parser = argparse.ArgumentParser()
parser.add_argument('--serial', required=True)
parser.add_argument('--process', action='store_true', help='also force-stop the isolated debug app and verify recovery in a new process')
parser.add_argument('--desktop', choices=['macos', 'windows'])
parser.add_argument('--ux',action='store_true',help='run streaming, edit, steer and side-chat UX on a separate fixture')
parser.add_argument('--reference', choices=oracle.REFERENCES, help='exercise the same clients against a frozen ADK fixture')
args = parser.parse_args()
if args.ux and (args.desktop or args.process):
    parser.error('--ux requires a separate fixture')
if not args.serial.startswith('emulator-'):
    parser.error('isolated emulator required')
adb = ['adb', '-s', args.serial]
run = adb + ['shell', 'run-as', 'com.arloor.tuka.debug']
android = ROOT / 'android'
env = dict(os.environ, ANDROID_SERIAL=args.serial)
gradle = ['bash', 'gradlew']
subprocess.run(gradle + ['installProdDebug', 'assembleProdDebugAndroidTest'], cwd=android, env=env, check=True)
with contextlib.ExitStack() as stack:
    daemon = None
    if args.reference:
        tree = Path(stack.enter_context(tempfile.TemporaryDirectory())).resolve()
        daemon = oracle.snapshot(tree, args.reference)
        # Identical model-level fixture. Earlier clients bypassed the LLM loop
        # when a raw agent.Run callback yielded hand-built events.
        name = 'internal/api/session_run_native_test.go'
        shutil.copyfile(ROOT / 'daemon' / name, daemon / name)
    handoff = stack.enter_context(fixture(seed=False, daemon=daemon))
    port = json.loads(handoff.read_text())['port']
    mapping = f'tcp:{port}'
    subprocess.run(adb + ['reverse', '--no-rebind', mapping, mapping], check=True)
    try:
        subprocess.run(run + ['mkdir', '-p', 'files'], check=True)
        subprocess.run(adb + ['shell', '-T', f'run-as com.arloor.tuka.debug sh -c "umask 077; cat >files/queue-{port}"'], input=handoff.read_bytes(), check=True)
        if args.process:
            apk = android / 'app/build/outputs/apk/androidTest/prod/debug/app-prod-debug-androidTest.apk'
            subprocess.run(adb + ['install', '-r', '-t', str(apk)], check=True)
            proc_cmd = adb + ['shell', 'am', 'instrument', '-w', '-e', 'class',
                              'com.arloor.tuka.feature.agent.SessionRunProcessTest', '-e', 'runPort', str(port), '-e', 'processPhase']
            runner = 'com.arloor.tuka.debug.test/androidx.test.runner.AndroidJUnitRunner'
            with subprocess.Popen(proc_cmd + ['submit', runner], stdout=subprocess.PIPE, text=True) as sender:
                deadline = time.monotonic() + 50
                while subprocess.run(run + ['test', '-s', f'files/accepted-{port}']).returncode:
                    if sender.poll() is not None or time.monotonic() >= deadline:
                        raise RuntimeError('submission did not reach the process-kill barrier')
                    time.sleep(.2)
                subprocess.run(adb + ['shell', 'am', 'force-stop', 'com.arloor.tuka.debug'], check=True)
                sender.communicate(timeout=10)
            resumed = subprocess.run(proc_cmd + ['recover', runner], capture_output=True, text=True, timeout=75)
            if resumed.returncode or 'OK (1 test)' not in resumed.stdout or 'FAILURES' in resumed.stdout:
                errors = [line for line in resumed.stdout.splitlines() if 'SessionRunProcessTest.kt:' in line]
                raise RuntimeError('process recovery failed: ' + str(errors[:3]))
            print('PASS: process kill, new PID receipt reconciliation, Activity recreation')
            subprocess.run(adb + ['shell', '-T', f'run-as com.arloor.tuka.debug sh -c "umask 077; cat >files/queue-{port}"'], input=handoff.read_bytes(), check=True)
        prefix = '-Pandroid.testInstrumentationRunnerArguments.'
        case = 'com.arloor.tuka.feature.agent.' + ('SessionRunUxRegressionTest' if args.ux else 'SessionRunNativeClientTest')
        cmd = gradle + ['connectedProdDebugAndroidTest', prefix+'class='+case, prefix+f'runPort={port}']
        if args.desktop:
            cmd.append(prefix+'desktop=yes')
        with subprocess.Popen(cmd, cwd=android, env=env) as tests:
            if args.desktop:
                deadline = time.monotonic() + 120
                while subprocess.run(run + ['test', '-e', f'files/ready-{port}']).returncode:
                    if tests.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError('Android did not reach the queue barrier')
                    time.sleep(.5)
                subprocess.run([sys.executable, 'scripts/test-desktop.py', 'regression', '--platform', args.desktop, '--suite', 'session-runs'],
                               env=dict(os.environ, TUKA_RUN_HANDOFF=str(handoff)), cwd=ROOT, check=True)
            if tests.wait(timeout=150):
                raise RuntimeError('Android instrumentation failed')
        files = (android/'app/build/outputs/androidTest-results/connected').rglob('TEST-*.xml')
        cases = [t for f in files for t in ET.parse(f).iter('testcase') if t.get('classname') == case]
        if len(cases) != 1 or any(t.find(x) is not None for t in cases for x in ('skipped','failure','error')):
            raise RuntimeError('missing, skipped or failed instrumentation test')
        print(f'PASS: {case}, 1 executed, 0 skipped')
    finally:
        subprocess.run(adb + ['reverse', '--remove', mapping])
        if subprocess.run(adb + ['shell', 'pm', 'path', 'com.arloor.tuka.debug'], stdout=subprocess.DEVNULL).returncode == 0:
            subprocess.run(run + ['rm', '-f', f'files/queue-{port}', f'files/ready-{port}', f'files/accepted-{port}'])
