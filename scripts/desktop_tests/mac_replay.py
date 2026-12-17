"""Run an SSH-started replay in the active macOS LaunchServices session."""
import os
from pathlib import Path
import plistlib
import re
import shutil
import signal
import subprocess
import time


class MacReplay:
    def __init__(self, command, *, env, **kwargs):
        # open -W is a waiter, not the measured process. Each bundle path is unique.
        tmp = Path(env['TMPDIR'])
        app = tmp / 'Replay.app'
        self.exe = app / 'Contents/MacOS/tuka'
        self.exe.parent.mkdir(parents=True)
        shutil.copy2(command[0], self.exe)
        (app / 'Contents/Info.plist').write_bytes(plistlib.dumps(dict(
            CFBundleIdentifier='dev.tuka.offline.replay', CFBundleName='Replay',
            CFBundleExecutable='tuka', CFBundlePackageType='APPL', CFBundleVersion='1')))
        self.output = tmp / 'stdout'
        self.error = tmp / 'stderr'
        self.output.touch()
        self.error.touch()
        args = ['open', '-W', '-n', '--stdout', self.output, '--stderr', self.error]
        for key, value in env.items():
            if key.startswith(('TUKA_BENCH_', 'TUKA_TIMELINE_RENDERER')) or key in ('TMPDIR', 'TMP', 'TEMP'):
                args.extend(['--env', f'{key}={value}'])
        self.waiter = subprocess.Popen([*args, app, '--args', '--timeline-bench'])
        self.stdout = self.lines()
        self.poll = self.waiter.poll
        self.wait = self.waiter.wait

    def find_pid(self):
        result = subprocess.run(['pgrep', '-f', '^' + re.escape(str(self.exe)) + ' --timeline-bench$'],
                                capture_output=True, timeout=3)
        return int(result.stdout) if not result.returncode else None

    def __enter__(self):
        try:
            for _ in range(100):
                self.pid = self.find_pid()
                if self.pid:
                    return self
                if self.poll() is not None:
                    break
                time.sleep(.05)
            raise RuntimeError('LaunchServices did not start the isolated replay')
        except BaseException:
            self.kill()
            raise

    def lines(self):
        with self.output.open(encoding='utf8') as fp:
            pending = ''
            while True:
                line = fp.readline()
                if line:
                    pending += line
                    if pending.endswith('\n'):
                        yield pending
                        pending = ''
                elif self.poll() is not None:
                    break
                else:
                    time.sleep(.005)

    def kill(self):
        pid = self.find_pid()
        if pid:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        try:
            self.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.waiter.kill()
            self.wait()

    def __exit__(self, exc_type, exc, tb):
        # LaunchServices apps are not part of the SSH worker's Unix process group.
        if exc_type or self.poll() is None:
            self.kill()
        stderr = self.error.read_text(encoding='utf8', errors='replace')
        if stderr:
            print(stderr, flush=True)
        # open may exit zero after an app crash. bench.run also requires START/RESULT
        # and IDLE for the focused probe, plus scroll samples from the actual PID.
        self.returncode = self.waiter.returncode or int('panicked at' in stderr or 'fatal runtime error' in stderr)
