"""Optimized benchmark and separate debug-build API diagnostics."""

import json
import math
import platform
import statistics
import subprocess
import time
from pathlib import Path
from tempfile import TemporaryDirectory

from . import host, oracle, review

BENCH = Path(__file__).parent / "fixtures/benchmark.go"
BUDGET = oracle.BASE / "performance.json"


def build(directory, candidate, reference):
    src, env = host.prepare(directory, candidate, reference)
    path = src / "cmd/harness-bench"
    path.mkdir()
    code = BENCH.read_text()
    (path / "main.go").write_text(
        code if candidate else code.replace(host.KERNEL, host.SDK)
    )
    binary = directory / "bench"
    subprocess.run(
        [
            "go",
            "build",
            "-trimpath",
            "-ldflags=-linkmode=external -s -w",
            "-o",
            str(binary),
            "./cmd/harness-bench",
        ],
        cwd=src,
        env=env,
        check=True,
    )
    return binary


def trial(binary, directory):
    directory.mkdir()
    env = {
        "HOME": str(directory),
        "TMPDIR": str(directory),
        "GOMAXPROCS": "4",
        "TZ": "UTC",
        "ADK_MAX_LLM_CALLS": "-1",
    }
    start = time.perf_counter_ns()
    with subprocess.Popen(
        [str(binary)], env=env, cwd=directory, stdout=subprocess.PIPE, bufsize=0
    ) as proc:
        try:
            if proc.stdout.readline() != b"FIRST_TURN\n":
                raise ValueError("no first turn")
            cold = time.perf_counter_ns() - start
            raw, _ = proc.communicate(timeout=180)
        finally:
            if proc.poll() is None:
                proc.kill()
        if proc.returncode:
            raise ValueError("benchmark failed")
    elapsed = time.perf_counter_ns() - start
    record = json.loads(raw)
    record["Metrics"]["cold_ns"] = cold
    validate_trial(record)
    print(binary.parent.name, directory.name, f"{elapsed / 1e9:.2f}s", flush=True)
    return record


def validate_trial(record):
    expected = {
        "warm": 128,
        "stream": 128,
        "stream_first": 128,
        "warm_first": 128,
        "tools": 128,
        "cancel": 128,
        "history_100": 40,
        "history_500": 40,
        "history_1000": 40,
        "wal_turn": 24,
        "reopen": 24,
        "heap_bytes": 11,
        "resident_bytes": 11,
    }
    if expected != {name: len(vals) for name, vals in record["Times"].items()}:
        raise ValueError("incomplete time series")
    if any(type(n) is not int or n < 0 for v in record["Times"].values() for n in v):
        raise ValueError("invalid timing")


def quantile(samples, fraction):
    return sorted(samples)[math.ceil(len(samples) * fraction) - 1]


def stats(trials):
    summary = {}
    for key in trials[0]["Times"]:
        if key in ("heap_bytes", "resident_bytes"):
            continue
        for q in (50, 95):
            values = [quantile(r["Times"][key], q / 100) for r in trials]
            summary[key + "_p" + str(q)] = values
    for key in trials[0]["Metrics"]:
        summary[key] = [r["Metrics"][key] for r in trials]
    return summary


def compare(data, limits):
    rows = {}
    candidate = stats(data["candidate"])
    for key, values in stats(data["reference"]).items():
        other = candidate[key]
        baseline, actual = [statistics.median(v) for v in (values, other)]
        rate, margin = limits[key]
        limit = baseline * (1 + rate) + margin
        rows[key] = {
            "reference": baseline,
            "candidate": actual,
            "limit": round(limit, 1),
            "passed": actual <= limit,
        }
    if not rows or set(rows) != set(limits) or set(candidate) != set(limits):
        raise ValueError("budget and metric set differ")
    return rows


def summary(report):
    """Retain the two ordered series per metric so reviewers can redo Q06."""
    budget = json.loads(BUDGET.read_text())
    trials = report["trials"]
    if (
        report["budget"] != review.BUDGET_SHA
        or oracle.sha(BUDGET) != report["budget"]
        or report["bench"] != budget["bench"]
        or report["bench"] != oracle.sha(BENCH)
        or report["platform"] != budget["platform"]
        or report["reference"] != budget["reference"]
        or set(trials) != {"reference", "candidate"}
    ):
        raise ValueError("not a paired Q06 report")
    for batch in trials.values():
        if len(batch) != budget["pairs"]:
            raise ValueError("incorrect number of process pairs")
        for record in batch:
            validate_trial(record)
            if set(stats([record])) != set(budget["limits"]):
                raise ValueError("incomplete trial metrics")
    if compare(trials, budget["limits"]) != report["results"]:
        raise ValueError("trial results disagree with the reported comparison")
    return {
        **{
            k: report[k]
            for k in ("source", "reference", "budget", "platform", "bench", "binaries")
        },
        "pairs": budget["pairs"],
        "samples": {role: stats(batch) for role, batch in trials.items()},
    }


def run(mode, reference, output):
    pilot = mode == "pilot"
    rounds = 5
    if not pilot:
        budget = json.loads(BUDGET.read_text())
        if (
            oracle.sha(BUDGET) != review.BUDGET_SHA
            or budget["reference"] != reference
            or budget["bench"] != oracle.sha(BENCH)
            or budget["platform"] != platform.system() + "-" + platform.machine()
        ):
            raise ValueError("unpaired performance budget")
        rounds = budget["pairs"]
    if output.exists():
        raise ValueError("choose a new output path")
    if oracle.TARGET.resolve() not in output.resolve().parents:
        raise ValueError("performance output must stay under target")
    source = review.fingerprint()
    with TemporaryDirectory(prefix="tuka-bench-") as tmp:
        root = Path(tmp).resolve()
        binaries = {"reference": build(root / "reference", False, reference)}
        if not pilot:
            binaries["candidate"] = build(root / "candidate", True, reference)
        data = {k: [] for k in binaries}
        for n in range(rounds):
            for name in list(binaries)[:: 1 if n % 2 == 0 else -1]:
                data[name].append(trial(binaries[name], root / (str(n) + "-" + name)))
        if review.fingerprint() != source:
            raise ValueError("candidate changed during performance run")
        report = {
            "source": source,
            "reference": reference,
            "platform": platform.system() + "-" + platform.machine(),
            "bench": oracle.sha(BENCH),
            "binaries": {k: oracle.sha(p) for k, p in binaries.items()},
            "trials": data,
        }
        if not pilot:
            report["budget"] = oracle.sha(BUDGET)
            report["results"] = compare(data, budget["limits"])
        with output.open("x") as f:
            json.dump(report, f, indent=2)
        if pilot:
            for key, values in stats(data["reference"]).items():
                print(key, min(values), statistics.median(values), max(values))
        else:
            for key, row in report["results"].items():
                print(
                    "PASS" if row["passed"] else "FAIL",
                    key,
                    row["reference"],
                    row["candidate"],
                    row["limit"],
                )
            if not all(r["passed"] for r in report["results"].values()):
                raise ValueError("performance budget failed")


def profile(reference):
    """Queue instrumentation uses an agent fixture and a debug Go build."""
    with TemporaryDirectory(prefix="tuka-queue-profile-") as folder:
        for name in ("reference", "candidate"):
            work = Path(folder).resolve() / name
            src, env = host.prepare(work, name == "candidate", reference)
            env["TUKA_RUN_PROFILE"] = "1"
            result = subprocess.run(
                [
                    "go",
                    "test",
                    "-gcflags=all=-N -l",
                    "-count=1",
                    "-json",
                    "-run",
                    "^TestSessionRunProfile$",
                    "./internal/api",
                ],
                cwd=src,
                env=env,
                text=True,
                capture_output=True,
                check=False,
                timeout=150,
            )
            measured = {}
            passed = set()
            for line in result.stdout.splitlines():
                event = json.loads(line)
                test = event.get("Test", "")
                if event["Action"] == "pass" and test:
                    passed.add(test)
                if event["Action"] in ("skip", "fail", "build-fail"):
                    raise ValueError("queue diagnostic skipped or failed")
                if event["Action"] != "output" or "/" not in test:
                    continue
                text = event["Output"].strip()
                if (
                    " p50=" in text
                    or "idle_cpu_one_core=" in text
                    or "reconnect_body_bytes_per_turn=" in text
                ):
                    measured.setdefault(test.split("/")[1], []).append(
                        text.rsplit(": ", 1)[-1]
                    )
            if (
                result.returncode
                or passed
                != {
                    "TestSessionRunProfile",
                    "TestSessionRunProfile/shared",
                    "TestSessionRunProfile/immediate",
                }
                or {mode: len(rows) for mode, rows in measured.items()}
                != {"immediate": 4, "shared": 5}
            ):
                raise ValueError("incomplete queue diagnostics")
            print(name, json.dumps(measured, sort_keys=True), flush=True)
