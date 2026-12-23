"""Build the standalone Windows x64 remote terminal daemon, including its PTY."""
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]


def main():
    output = ROOT / 'desktop/target/tukad-windows-x64.zip'
    output.parent.mkdir(parents=True, exist_ok=True)
    sdk = runpy.run_path(str(ROOT / 'desktop/terminal_libs.py'))
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        stage = Path(tmp)
        sdk['prepare']('conpty', stage)
        subprocess.run(['go', 'build', '-trimpath', '-ldflags=-s -w', '-o',
                        stage / 'tukad.exe', './cmd/tukad'],
                       cwd=ROOT / 'daemon', check=True,
                       env=dict(os.environ, GOOS='windows', GOARCH='amd64', CGO_ENABLED='0'))
        archive = stage / output.name
        with zipfile.ZipFile(archive, 'w', zipfile.ZIP_DEFLATED) as z:
            for file in ('tukad.exe', 'conpty.dll', 'OpenConsole.exe'):
                z.write(stage / file, file)
            z.write(ROOT / 'desktop/src/terminal/LICENSES.txt', 'terminal-licenses.txt')
        os.replace(archive, output)
    print(output)


if __name__ == '__main__':
    main()
