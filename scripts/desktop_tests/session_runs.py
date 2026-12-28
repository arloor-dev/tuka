"""Disposable native client fixture. No credentials in argv, reports or archives."""
import contextlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]


@contextlib.contextmanager
def fixture(seed=True, *, daemon=None):
    if daemon is None:
        from harness_parity import oracle
        oracle.prepare_local()
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / 'handoff'
        env = dict(os.environ, TUKA_RUN_FIXTURE_DIR=tmp, TUKA_RUN_SEED=str(int(seed)))
        proc = subprocess.Popen(['go', 'test', '-gcflags=all=-N -l', '-count=1', '-timeout=15m',
                                 './internal/api', '-run', '^TestSessionRunNativeFixture$'],
                                cwd=daemon or ROOT / 'daemon', env=env)
        try:
            deadline = time.monotonic() + 120
            while not path.exists():
                if proc.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError('native fixture unavailable')
                time.sleep(.1)
            yield path
        finally:
            (Path(tmp) / 'done').touch()
            try:
                proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                proc.terminate()
                proc.wait(timeout=10)
            if proc.returncode:
                raise RuntimeError('fixture did not shut down cleanly')


@contextlib.contextmanager
def tunnel(host, folder, ssh):
    shared = os.environ.get('TUKA_RUN_HANDOFF')
    with (contextlib.nullcontext(Path(shared)) if shared else fixture()) as path:
        data = json.loads(path.read_text())
        port = int(data['port'])
        subprocess.run(['scp', *ssh, '-q', str(path), host + ':' + folder + '/handoff'], check=True, timeout=30)
        if host == 'macmini' and (Path.home() / folder / 'handoff').is_file():
            yield []
            return
        yield ['-oExitOnForwardFailure=yes', '-R', f'127.0.0.1:{port}:127.0.0.1:{port}']
