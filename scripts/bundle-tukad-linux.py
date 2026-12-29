#!/usr/bin/env python3
"""Create a headless Linux tukad archive on the build host."""
import argparse
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=["linux-amd64", "linux-arm64"], required=True)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    output = args.output or ROOT / "crates" / "target" / f"tukad-{args.target}.tar.gz"
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        stage = Path(tmp)
        subprocess.run([sys.executable, ROOT / "scripts/build-tukad.py", "build",
                        "--target", args.target, "--output", stage / "tukad",
                        "--licenses", stage / "database-licenses.txt"], check=True)
        with tarfile.open(stage / "bundle.tar.gz", "w:gz") as archive:
            for name in ("tukad", "database-licenses.txt"):
                archive.add(stage / name, arcname=name)
            for skill in sorted((ROOT / "builtin-skills").glob("*/SKILL.md")):
                archive.add(skill, arcname=skill.relative_to(ROOT))
            archive.add(ROOT / "desktop/src/terminal/LICENSES.txt", arcname="terminal-licenses.txt")
        os.replace(stage / "bundle.tar.gz", output)
    print(output)


if __name__ == "__main__":
    main()
