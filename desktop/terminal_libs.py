"""Fetch pinned release archives on the controller, extract only the target SDK."""
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import zipfile

CACHE = Path(__file__).resolve().parent / 'target' / 'terminal-libs'
GHOSTTY = 'https://release.files.ghostty.org/libghostty-vt/1.1.0/'
MAC = 'ghostty-vt-1.1.0.xcframework.zip'
WIN = 'ghostty-vt-1.1.0-x86_64-windows-gnu.zip'
PTY = 'conpty.zip'
ARCHIVES = {
    MAC: (GHOSTTY + MAC, 'b5f38b438b152a9814ecb17b97b8303e61a56533613034f4486af4395def236a'),
    WIN: (GHOSTTY + WIN, '60682358c929102311e06f73581359bbf2f14deeb6aa146ceb56d013755a2d7c'),
    PTY: ('https://api.nuget.org/v3-flatcontainer/microsoft.windows.console.conpty/'
          '1.25.261218001/microsoft.windows.console.conpty.1.25.261218001.nupkg',
          '86e2d70f26646b6d717471d31d3c66651de9c2d96fd3e893a798e1682c9054ed'),
}


def archive(name):
    url, digest = ARCHIVES[name]
    cache = Path(os.environ.get('TUKA_TERMINAL_ARCHIVES', CACHE))
    path = cache / name
    if not path.exists():
        if 'TUKA_TERMINAL_ARCHIVES' in os.environ or os.getenv('CARGO_NET_OFFLINE') == 'true':
            raise FileNotFoundError(f'Offline build needs {path} from {url}')
        cache.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=cache) as tmp:
            candidate = Path(tmp) / name
            subprocess.run(['curl.exe' if os.name == 'nt' else 'curl', '-fsSL',
                            '--retry', '2', url, '-o', candidate], check=True)
            if hashlib.sha256(candidate.read_bytes()).hexdigest() != digest:
                raise ValueError(f'Wrong SHA-256 for {url}')
            os.replace(candidate, path)
    if hashlib.sha256(path.read_bytes()).hexdigest() != digest:
        raise ValueError(f'Wrong SHA-256 for {path}. Remove it and fetch {url} again.')
    return path


def extract(package, prefix, dest):
    with zipfile.ZipFile(archive(package)) as z:
        for name in z.namelist():
            if not name.startswith(prefix) or name.endswith('/'):
                continue
            file = dest / name[len(prefix):]
            file.parent.mkdir(parents=True, exist_ok=True)
            data = z.read(name)
            if not file.is_file() or file.read_bytes() != data:
                file.write_bytes(data)


def prepare(target, dest):
    if target == 'macos':
        extract(MAC, 'ghostty-vt.xcframework/macos-arm64_x86_64/', dest)
        return
    if target == 'windows':
        extract(WIN, WIN[:-4] + '/include/', dest / 'Headers')
        extract(WIN, WIN[:-4] + '/lib/ghostty-vt.lib', dest / 'ghostty-vt.lib')
        extract(WIN, WIN[:-4] + '/bin/ghostty-vt.dll', dest / 'ghostty-vt.dll')
    extract(PTY, 'runtimes/win-x64/native/', dest)
    extract(PTY, 'build/native/runtimes/x64/', dest)


if __name__ == '__main__':
    prepare(sys.argv[1], Path(sys.argv[2]))
