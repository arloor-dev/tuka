"""Run independent Rust tests and match each declared L1 trace projection."""

import json
import re
import subprocess

from .oracle import CRATE

# L1 compares emitted events, not protocol-specific HTTP edits. Keep exact
# source slices explicit so a missing or added Rust observation is a failure.
PROJECTIONS = {
    "MSG-001": ("tools", 2, 14),
    "MSG-002": ("repair", 0, 3),
    "LOOP-001": ("reset", 0, 4),
    "LOOP-003": ("text", 0, 1),
    "LOOP-004": ("abort", 0, 1),
    "CTL-001": ("steer", 0, 2),
    "HITL-001": ("question", 0, 6),
    "LOOP-002": ("continuation", 0, 7),
    "CTX-001": ("budget", 0, 4),
    "CTX-002": ("compact", 0, 3),
    "CTX-003": ("post_write", 0, 1),
    "CTX-004": ("branch", 0, 2),
    "ORCH-007": ("detached", 0, 3),
}
TESTS = {
    "P02": ["protocol", "replay"],
    "P03": ["engine", "tools", "stream"],
    "P04": ["control", "recovery"],
    "P05": ["context", "compaction", "prompt_cache"],
    "P05A": ["orchestration"],
}


def run(suite):
    args = ["cargo", "test", "--locked", "--quiet"]
    for test in TESTS[suite]:
        args += ["--test", test]
    args += ["--", "--nocapture", "--test-threads=1"]
    log = subprocess.check_output(args, cwd=CRATE, text=True)
    if len(
        re.findall(r"test result: ok[.] [1-9][0-9]* passed; 0 failed; 0 ignored;", log)
    ) != len(TESTS[suite]):
        raise ValueError("unmatched Rust test suite")
    results = {}
    for line in log.splitlines():
        if "HARNESS_V1 " in line:
            key, kind, data = line.split("HARNESS_V1 ", 1)[1].split(" ", 2)
            results.setdefault(key, []).append(
                {"kind": kind, "payload": json.loads(data)}
            )
    return results


def differential(suite, cases, expected, compare):
    results = run(suite)
    for case, seeds in cases.items():
        seed, start, end = PROJECTIONS[case]
        target = [
            {"kind": x["kind"], "payload": x["payload"]}
            for x in expected[seed][start:end]
        ]
        if (
            seed not in seeds
            or not target
            or len(target) != end - start
            or case not in results
        ):
            raise ValueError("missing trace " + case)
        compare(case, seed, target, results[case])
        print("PASS", case, seed, len(target))
