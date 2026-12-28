#!/usr/bin/env python3
"""Build isolated native fixtures for each platform. Never signs or installs."""

import argparse
import json
from pathlib import Path

from harness_parity import oracle, platforms

if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("action", choices=("build", "run", "compare", "summary"))
    p.add_argument("--reference", choices=oracle.REFERENCES, default=oracle.PAIRED)
    p.add_argument("--target")
    p.add_argument("--report", type=Path, help="stdout of a paired --waves run")
    p.add_argument(
        "--out",
        type=Path,
        help="new target/ directory for build, existing pair for run",
    )
    p.add_argument(
        "--rg", type=Path, help="target's bundled ripgrep for isolated launch"
    )
    p.add_argument(
        "--waves",
        type=int,
        default=0,
        help="macOS only, sustain four concurrent sessions every 10 seconds for N rounds",
    )
    args = p.parse_args()
    if args.action == "summary":
        if not args.waves or not args.report or args.out or args.rg or args.target:
            p.error("summary requires --report and --waves only")
        try:
            with args.report.open(encoding="utf-8") as lines:
                print(json.dumps(platforms.soak_summary(lines, args.waves), indent=2))
        except (OSError, ValueError) as error:
            p.error(str(error))
        p.exit()
    if not args.out or args.report:
        p.error("build, run and compare require --out and do not accept --report")
    args.target = args.target or platforms.machine()
    if args.waves and (
        args.action == "build"
        or platforms.machine() != "darwin-arm64"
        or not 1 <= args.waves <= 100000
    ):
        p.error("--waves requires a macOS run or compare, with 1..100000 rounds")
    root = args.out.resolve()
    if args.action == "compare" and args.target != platforms.machine():
        p.error("cross build with build, run on the target platform")
    if args.action != "run":
        platforms.build_pair(args.reference, args.target, root)
    if args.action != "build":
        platforms.run_pair(root, args.rg, waves=args.waves)
