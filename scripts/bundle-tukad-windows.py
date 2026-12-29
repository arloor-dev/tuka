"""Build the standalone Windows x64 remote terminal daemon, including its PTY."""
import os
from pathlib import Path
import runpy
import subprocess
import sys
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
        subprocess.run([sys.executable, ROOT / 'scripts/build-tukad.py', 'build',
                        '--target', 'windows-amd64', '--output', stage / 'tukad.exe',
                        '--licenses', stage / 'database-licenses.txt'], check=True)
        runpy.run_path(str(ROOT / 'scripts/bundle-msvc-runtime.py'))['main'](stage)
        subprocess.run([sys.executable, ROOT / 'scripts/build-tukad.py', 'verify',
                        '--output', stage / 'tukad.exe'], check=True)
        archive = stage / output.name
        with zipfile.ZipFile(archive, 'w', zipfile.ZIP_DEFLATED) as z:
            for file in stage.iterdir():
                if file != archive:
                    z.write(file, file.name)
            for skill in sorted((ROOT / 'builtin-skills').glob('*/SKILL.md')):
                if skill.is_file():
                    z.write(skill, skill.relative_to(ROOT))
            z.write(ROOT / 'desktop/src/terminal/LICENSES.txt', 'terminal-licenses.txt')
        os.replace(archive, output)
    print(output)


if __name__ == '__main__':
    main()
