"""Verify that a Rust-only change reaches a cached Go executable.

Run from scripts/ with python3 -m harness_parity.link_check. All three
builds share paths, compiler caches and flags, including the final -o path.
Only a throwaway copy of the Rust source is changed.
"""

import os
import runpy
import shutil
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

from . import oracle


def main():
    with TemporaryDirectory(prefix="tuka-link-") as tmp:
        root = Path(tmp).resolve()
        for item in [
            "scripts/build-tukad.py",
            "scripts/native-deps.lock.json",
            "crates/tuka-harness",
            "daemon/adkcontextcompact",
        ]:
            src, dst = oracle.ROOT / item, root / item
            dst.parent.mkdir(parents=True, exist_ok=True)
            if src.is_dir():
                shutil.copytree(
                    src, dst, ignore=shutil.ignore_patterns("target", "archive_*.go")
                )
            else:
                shutil.copyfile(src, dst)
        build = runpy.run_path(str(root / "scripts/build-tukad.py"))
        go = root / "daemon/adkcontextcompact"
        system, arch = subprocess.check_output(
            ["go", "env", "GOHOSTOS", "GOHOSTARCH"], cwd=go, text=True
        ).splitlines()
        target = system + "-" + arch
        env = os.environ.copy()
        if system == "windows":
            env["CC"] = "zig cc -target x86_64-windows-gnu"
        probe = go / "probe"
        probe.mkdir()
        (probe / "main.go").write_text("""package main
import (
    "fmt"
    "google.golang.org/adk/v2/tuka/compactionbridge/native"
)
func main() { fmt.Print(native.ShouldCompact(100, 100)) }
""")
        binary = root / ("probe.exe" if system == "windows" else "probe")
        ffi = root / "crates/tuka-harness/ffi/src/lib.rs"
        code = ffi.read_text()
        match = ".should_compact(measured)"
        if code.count(match) != 1:
            raise ValueError("review the Rust probe")
        for value in ("true", "false", "true"):
            ffi.write_text(
                code
                if value == "true"
                else code.replace(match, match + " && measured != 100")
            )
            build["build_harness"](target)
            subprocess.run(
                ["go", "build", "-trimpath", "-o", binary, "./probe"],
                env=env,
                cwd=go,
                check=True,
            )
            if subprocess.check_output([binary], cwd=go, text=True) != value:
                raise ValueError("stale Rust library linked into the Go host")
        print("PASS Rust-only rebuild and rollback reached the same Go executable")


if __name__ == "__main__":
    main()
