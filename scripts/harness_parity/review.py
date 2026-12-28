"""D4 evidence checks. Never runs, publishes or changes the selected daemon."""

import hashlib
import json
import re
import statistics
import subprocess
from copy import deepcopy
from pathlib import Path

from . import host, oracle

EVIDENCE = oracle.CRATE / "docs/evidence"
LEDGER = EVIDENCE / "review-v1.json"
PLATFORMS = {"darwin-arm64", "windows-amd64", "linux-amd64", "linux-arm64"}
BUDGET_SHA = "12aaef000f814a9d440f8f3e668162a4c7b044560bf502ecf1e7f1fbf6cd5ebc"
HEX = re.compile(r"[a-f0-9]{64}")
PASS = "通过"
NA = "不适用"


def fingerprint(*, include_tests=False):
    """Cover new, modified and deleted inputs even before the first commit."""
    roots = (
        "crates/tuka-harness",
        "scripts",
        "testdata",
        "daemon",
        "desktop",
        "android",
        "computer-use",
        "builtin-skills",
        "relay",
        "browser-use",
        "package.json",
    )
    names = (
        subprocess.check_output(
            ["git", "ls-files", "-co", "--exclude-standard", "-z", "--", *roots],
            cwd=oracle.ROOT,
        )
        .decode()
        .split("\0")
    )
    h = hashlib.sha256()
    for name in sorted(set(names)):
        if (
            not name
            or name.startswith("crates/tuka-harness/docs/")
            or name == "crates/tuka-harness/README.md"
        ):
            continue
        p = oracle.ROOT / name
        if not include_tests and (
            (
                name.startswith("scripts/")
                and name
                not in ("scripts/build-tukad.py", "scripts/tukad-pe-imports.go")
            )
            or name.endswith("_test.go")
            or name.startswith(
                (
                    "testdata/",
                    "crates/tuka-harness/tests/",
                    "crates/tuka-harness/examples/",
                )
            )
        ):
            continue
        if p.is_file():
            h.update(name.encode() + b"\0" + hashlib.sha256(p.read_bytes()).digest())
    return h.hexdigest()


def matrix():
    """Cross-check assigned IDs against the two fixture manifests and Go probes."""
    fixtures = json.loads((oracle.BASE / "manifest.json").read_text())["suites"]
    specs = json.loads((oracle.BASE / "orchestration.json").read_text())
    cases = {
        case: phase
        for phase, rows in {**fixtures, **host.matrix()}.items()
        for case in rows
    }
    cases.update({case: "P05A" for case in specs})
    rows = {}
    for line in (oracle.CRATE / "docs/GO-PARITY.md").read_text().splitlines():
        if not re.match(r"^\| [A-Z]+-[0-9]+ \|", line):
            continue
        col = line.split(" | ")
        case = col[0][2:]
        if (
            len(col) != 12
            or case in rows
            or case not in cases
            or not col[1].startswith("[" + cases[case] + "]")
        ):
            raise ValueError("duplicate or inconsistent case " + case)
        rows[case] = col
    if len(rows) != 66 or rows.keys() != cases.keys() or len(specs) != 14:
        raise ValueError("incomplete review matrix")
    return cases, specs, rows


def requirements(phase, is_spec):
    if is_spec:
        return [NA, PASS, NA]
    if phase == "P01":
        return [PASS, NA, PASS]
    return [PASS, PASS, PASS]


def inputs():
    cases, specs, rows = matrix()
    # Preserve the three result columns independently. A missing observation
    # cannot be covered by a previous phase or a specification-only test.
    obligations = {}
    for case, phase in cases.items():
        expected = requirements(phase, case in specs)
        obligations[case] = {
            "phase": phase,
            "oracle": "spec" if case in specs else "go",
            "required": expected,
            "observed": rows[case][7:10],
            "evidence": rows[case][10],
        }
    return {
        "format": 1,
        "frozen": oracle.SHA,
        "reference": oracle.PAIRED,
        "source": fingerprint(),
        "suite": fingerprint(include_tests=True),
        "matrix": oracle.sha(oracle.CRATE / "docs/GO-PARITY.md"),
        "reports": {
            phase: oracle.sha(EVIDENCE / (phase + "-R01.md"))
            for phase in sorted(set(cases.values()))
        },
        "cases": obligations,
    }


def identifiers(expected):
    # The matrix digest binds results, labels and report links. List the
    # oracle for every ID separately so Go and spec checks cannot be mixed.
    return {
        **expected,
        "cases": {case: row["oracle"] for case, row in expected["cases"].items()},
    }


def blockers(expected, record):
    """Differentiate an invalid receipt from valid evidence of a blocked release."""
    errors = []
    for field, value in identifiers(expected).items():
        if type(record.get(field)) is not type(value) or record[field] != value:
            errors.append("stale or missing " + field)
    for case, row in expected["cases"].items():
        phase = row["phase"]
        if (
            row["observed"] != row["required"]
            or row["evidence"] != f"[{phase}-R01](evidence/{phase}-R01.md)"
        ):
            errors.append(case + " incomplete")
    platforms = record.get("platforms", {})
    if set(platforms) != PLATFORMS:
        errors.append("incomplete platform inventory")
    for name in sorted(PLATFORMS):
        entry = platforms.get(name, {})
        if (
            entry.get("reference") != expected["reference"]
            or entry.get("source") != expected["source"]
            or entry.get("platform") != name
            or entry.get("fixture")
            != oracle.sha(Path(__file__).parent / "fixtures/platform/main.go")
            or set(entry.get("binaries", {})) != {"candidate", "reference"}
            or len(set(entry.get("binaries", {}).values())) != 2
            or not all(
                HEX.fullmatch(value)
                for value in [
                    entry.get("probe", ""),
                    *entry.get("binaries", {}).values(),
                ]
            )
        ):
            errors.append(name + " unpaired build")
        if entry.get("execution") != "native" or entry.get("checks") != {
            "reference": 4,
            "candidate": 4,
        }:
            errors.append(name + " native drill missing")
    perf = record.get("performance", {})
    budget = json.loads((oracle.BASE / "performance.json").read_text())
    samples = perf.get("samples", {})
    binaries = perf.get("binaries", {})
    if (
        perf.get("budget") != BUDGET_SHA
        or oracle.sha(oracle.BASE / "performance.json") != BUDGET_SHA
        or budget["reference"] != expected["reference"]
        or perf.get("source") != expected["source"]
        or perf.get("pairs") != budget["pairs"]
        or perf.get("platform") != budget["platform"]
        or perf.get("reference") != expected["reference"]
        or perf.get("bench") != budget["bench"]
        or perf.get("bench")
        != oracle.sha(Path(__file__).parent / "fixtures/benchmark.go")
        or set(binaries) != {"reference", "candidate"}
        or any(
            not isinstance(value, str) or not HEX.fullmatch(value)
            for value in binaries.values()
        )
        or binaries["reference"] == binaries["candidate"]
        or set(samples) != {"reference", "candidate"}
        or any(
            type(series) is not dict or set(series) != set(budget["limits"])
            for series in samples.values()
        )
    ):
        errors.append("unpaired or incomplete Q06")
    else:
        for key, (ratio, margin) in budget["limits"].items():
            a, b = (samples[role][key] for role in ("reference", "candidate"))
            # Growth measures after minus before. GC and page reclamation
            # can make these two deltas negative. All readings are integers.
            signed = key in {"heap_growth", "resident_growth"}
            if (
                any(
                    type(series) is not list
                    or len(series) != budget["pairs"]
                    or any(
                        type(v) is not int
                        or not -(1 << 63) <= v < (1 << 63)
                        or (v < 0 and not signed)
                        for v in series
                    )
                    for series in (a, b)
                )
                or statistics.median(b) > statistics.median(a) * (1 + ratio) + margin
            ):
                errors.append("Q06 " + key)
    if record.get("clients") != {
        "desktop": "pass",
        "android": "pass",
        "restart_orders": 4,
    }:
        errors.append("client drill missing")
    if record.get("roundtrip") != {
        "plain": 2,
        "sqlcipher": 2,
        "missing_increments_rejected": True,
    }:
        errors.append("reverse drill missing")
    return errors


def gate():
    required = inputs()
    record = json.loads(LEDGER.read_text())
    errors = blockers(required, record)
    for error in errors:
        print("HOLD", error)
    if errors:
        raise ValueError("D4 blocked. No deployment actions were taken.")
    print("D4 evidence complete. Deployment requires a separate decision.")


def self_test():
    """Construct a synthetic complete review only in memory, then corrupt it."""
    cases, specs, _ = matrix()
    inputs = {
        "suite": "9" * 64,
        "format": 1,
        "frozen": oracle.SHA,
        "reference": oracle.PAIRED,
        "source": "a" * 64,
        "matrix": "b" * 64,
        "reports": {k: "c" * 64 for k in cases.values()},
        "cases": {},
    }
    for case, phase in cases.items():
        statuses = requirements(phase, case in specs)
        inputs["cases"][case] = {
            "phase": phase,
            "oracle": "spec" if case in specs else "go",
            "required": statuses,
            "observed": statuses.copy(),
            "evidence": f"[{phase}-R01](evidence/{phase}-R01.md)",
        }
    budget = json.loads((oracle.BASE / "performance.json").read_text())
    complete = deepcopy(identifiers(inputs))
    complete.update(
        platforms={
            name: {
                "platform": name,
                "source": inputs["source"],
                "reference": oracle.PAIRED,
                "fixture": oracle.sha(
                    Path(__file__).parent / "fixtures/platform/main.go"
                ),
                "probe": "d" * 64,
                "binaries": {"reference": "e" * 64, "candidate": "f" * 64},
                "execution": "native",
                "checks": {"reference": 4, "candidate": 4},
            }
            for name in PLATFORMS
        },
        performance={
            "budget": BUDGET_SHA,
            "source": inputs["source"],
            "pairs": budget["pairs"],
            "platform": budget["platform"],
            "reference": oracle.PAIRED,
            "bench": budget["bench"],
            "binaries": {"reference": "e" * 64, "candidate": "f" * 64},
            "samples": {
                role: {k: [1] * budget["pairs"] for k in budget["limits"]}
                for role in ("reference", "candidate")
            },
        },
        clients={"desktop": "pass", "android": "pass", "restart_orders": 4},
        roundtrip={"plain": 2, "sqlcipher": 2, "missing_increments_rejected": True},
    )
    for key in ("heap_growth", "resident_growth"):
        complete["performance"]["samples"]["reference"][key] = [-2048] * budget["pairs"]
        complete["performance"]["samples"]["candidate"][key] = [-4096] * budget["pairs"]
    if blockers(inputs, complete):
        raise ValueError("valid synthetic review rejected")
    rejected = 0
    for path, bad, reason in [
        (("format",), True, "stale or missing format"),
        (("frozen",), "a" * 40, "stale or missing frozen"),
        (("reference",), oracle.SHA, "stale or missing reference"),
        (("source",), "b" * 64, "stale or missing source"),
        (("matrix",), "d" * 64, "stale or missing matrix"),
        (("reports", "P10"), None, "stale or missing reports"),
        (("cases", "RUN-001"), None, "stale or missing cases"),
        (("cases", "ORCH-001"), "go", "stale or missing cases"),
        (("platforms", "windows-amd64"), None, "incomplete platform inventory"),
        (
            ("platforms", "linux-amd64", "execution"),
            "emulated",
            "linux-amd64 native drill missing",
        ),
        (
            ("platforms", "linux-arm64", "checks", "candidate"),
            3,
            "linux-arm64 native drill missing",
        ),
        (
            ("platforms", "darwin-arm64", "source"),
            "f" * 64,
            "darwin-arm64 unpaired build",
        ),
        (("clients", "android"), "skipped", "client drill missing"),
        (("performance", "pairs"), 1, "unpaired or incomplete Q06"),
        (("performance", "reference"), oracle.SHA, "unpaired or incomplete Q06"),
        (("performance", "bench"), "f" * 64, "unpaired or incomplete Q06"),
        (
            ("performance", "binaries", "candidate"),
            "e" * 64,
            "unpaired or incomplete Q06",
        ),
        (
            ("performance", "samples", "candidate", "cold_ns"),
            [10**15] * 10,
            "Q06 cold_ns",
        ),
        (
            ("performance", "samples", "reference", "warm_p50"),
            [-1] + [1] * 9,
            "Q06 warm_p50",
        ),
        (
            ("performance", "samples", "candidate", "heap_growth"),
            [10**15] * 10,
            "Q06 heap_growth",
        ),
        (
            ("performance", "samples", "reference", "resident_growth"),
            [float("nan")] + [1] * 9,
            "Q06 resident_growth",
        ),
        (
            ("performance", "samples", "candidate", "stream_p50"),
            [1] * 9,
            "Q06 stream_p50",
        ),
        (
            ("performance", "samples", "reference", "reopen_p50"),
            [True] + [1] * 9,
            "Q06 reopen_p50",
        ),
        (("roundtrip", "sqlcipher"), 1, "reverse drill missing"),
    ]:
        copy = deepcopy(complete)
        part = copy
        for key in path[:-1]:
            part = part[key]
        if bad is None:
            del part[path[-1]]
        else:
            part[path[-1]] = bad
        if reason not in blockers(inputs, copy):
            raise ValueError("missed review mutation " + str(path))
        rejected += 1
    for status in ("跳过", "未运行", "失败", NA):
        changed = deepcopy(inputs)
        changed["cases"]["API-003"]["observed"][1] = status
        copy = deepcopy(complete)
        copy["cases"] = identifiers(changed)["cases"]
        if "API-003 incomplete" not in blockers(changed, copy):
            raise ValueError("accepted a missing client case")
        rejected += 1
    print(
        f"PASS CUT-001 synthetic review and {rejected} rejection cases. Run gate separately for D4."
    )
