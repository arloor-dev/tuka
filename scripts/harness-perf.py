#!/usr/bin/env python3
"""Run a baseline-only pilot or test against the immutable Q06 budget."""

import argparse
import json
from pathlib import Path

from harness_parity import oracle, performance

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("pilot", "compare", "profile", "summary"))
    parser.add_argument("--report", type=Path, help="raw compare JSON for summary")
    parser.add_argument("--reference", choices=oracle.REFERENCES, default=oracle.PAIRED)
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    if args.mode == "summary":
        if args.out or not args.report:
            parser.error("summary requires --report and writes to stdout")
        print(
            json.dumps(
                performance.summary(json.loads(args.report.read_text())), sort_keys=True
            )
        )
    elif args.report:
        parser.error("--report applies only to summary")
    elif args.mode == "profile":
        if args.out:
            parser.error("profile writes only aggregate statistics to stdout")
        performance.profile(args.reference)
    else:
        if not args.out:
            parser.error("--out is required for a benchmark")
        performance.run(args.mode, args.reference, args.out)
