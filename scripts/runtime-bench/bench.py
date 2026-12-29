"""Verify the published runtime results or benchmark the working tree against 125c7e2."""

import argparse
import csv
import json
import os
import re
import subprocess
import sys
import tempfile
import zipfile
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from statistics import median

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
BASE = "125c7e245465f4b324e27253b3b3c6321411e45c"
DATA = ROOT / "docs" / "benchmarks" / f"runtime-{BASE[:7]}"
VARIANTS = ("before", "after")
ROW = ("scenario", "metric", "unit", "variant", "round", "n", "p50", "p95")


def read_csv(path):
    with path.open(encoding="utf-8", newline="") as source:
        return list(csv.DictReader(source))


def summarize(rows, rounds=None):
    """Take medians of per-round quantiles, never pool samples across runs."""
    groups = defaultdict(dict)
    for row in rows:
        key = row["scenario"], row["metric"]
        observation = row["variant"], int(row["round"])
        if (observation in groups[key] or row["variant"] not in VARIANTS
                or observation[1] < 1 or int(row["n"]) < 1
                or not 0 <= int(row["p50"]) <= int(row["p95"])):
            raise ValueError(f"Invalid or duplicate observation: {key} {observation}")
        groups[key][observation] = row
    for (scenario, metric), samples in sorted(groups.items()):
        if "/bytes/" in scenario:
            # Write volume depends on lock acquisition order. Keep these in rounds.csv.
            continue
        count = rounds or max(i for _, i in samples)
        expected = {(v, i) for v in VARIANTS for i in range(1, count + 1)}
        if samples.keys() != expected:
            raise ValueError(f"Unpaired rounds: {scenario} {metric}")
        dimensions = {(s["unit"], s["n"]) for s in samples.values()}
        if len(dimensions) != 1:
            raise ValueError(f"Inconsistent units or sample sizes: {scenario} {metric}")
        unit, n = dimensions.pop()
        result = dict(scenario=scenario, metric=metric, unit=unit, n_per_round=n, rounds=count)
        for variant in VARIANTS:
            data = [s for (v, _), s in samples.items() if v == variant]
            p95 = [int(s["p95"]) for s in data]
            result[variant + "_p50"] = median(int(s["p50"]) for s in data)
            result[variant + "_p95"] = median(p95)
            result[variant + "_p95_min"] = min(p95)
            result[variant + "_p95_max"] = max(p95)
        for quantile in ("p50", "p95"):
            old, new = (result[v + "_" + quantile] for v in VARIANTS)
            result[quantile + "_delta_percent"] = round(100 * (new / old - 1), 2) if old else ""
        yield result


def verify():
    rows = read_csv(DATA.with_name(DATA.name + "-rounds.csv"))
    stages = read_csv(DATA.with_name(DATA.name + "-stages.csv"))
    published = read_csv(DATA.with_suffix(".csv"))
    actual = list(summarize(rows))
    if (len(rows), len(stages), len(published), len(actual)) != (19040, 90, 855, 855):
        raise ValueError("Incomplete 125c7e2 evidence")
    for result, saved in zip(actual, sorted(published, key=lambda r: (r["scenario"], r["metric"]))):
        if result.keys() != saved.keys():
            raise ValueError("Unexpected summary columns")
        for field, value in result.items():
            if (saved[field] if isinstance(value, str) else float(saved[field])) != value:
                raise ValueError(f"Mismatch: {saved['scenario']} {saved['metric']} {field}")
    stage_groups = defaultdict(list)
    for row in stages:
        key = tuple(row[k] for k in ("phase", "variant", "scenario", "metric", "unit"))
        if int(row["n"]) < 1 or not 0 <= int(row["p50"]) <= int(row["p95"]):
            raise ValueError(f"Invalid candidate observation: {key}")
        stage_groups[key].append(int(row["round"]))
    if any(sorted(ids) != [1, 2, 3] for ids in stage_groups.values()):
        raise ValueError("Incomplete candidate comparison")
    split = defaultdict(list)
    for row in rows:
        if "/bytes/" in row["scenario"]:
            if row["metric"] != "claim_ack" or row["unit"] != "ns" or int(row["n"]) < 30:
                raise ValueError(f"Invalid write-size observation: {row['scenario']}")
            split[row["scenario"], row["variant"]].append(row)
    expected = {(f"sizecheck/overlap/16384/1/bytes/{size}", v)
                for size in (5159, 104297) for v in VARIANTS}
    if split.keys() != expected:
        raise ValueError("Missing write-size groups")
    for key, group in sorted(split.items()):
        if sorted(int(s["round"]) for s in group) != list(range(1, 13)):
            raise ValueError(f"Incomplete write-size group: {key}")
        print(*key, "n=", sum(int(s["n"]) for s in group),
              "p50 (ns)=", median(int(s["p50"]) for s in group),
              "p95 (ns)=", median(int(s["p95"]) for s in group))
    print(f"Verified {len(actual)} metrics from {len(rows)} rows; {len(stage_groups)} stage groups complete.")


def prepare_baseline(tree):
    # The pinned source and test-only patch stay outside the checkout and its index.
    archive = tree / "source.zip"
    subprocess.run(["git", "archive", "--format=zip", "-o", archive, BASE, "crates",
                    "desktop/Cargo.toml", "testdata/harness/migration.json"], cwd=ROOT, check=True)
    with zipfile.ZipFile(archive) as source:
        source.extractall(tree)
    subprocess.run(["git", "apply", "--no-index", HERE / "baseline.patch"], cwd=tree, check=True)


def build(tree):
    command = ["cargo", "test", "--quiet", "--release", "--locked", "--no-run", "--lib",
               "-p", "tuka-runtime", "-p", "tuka-agent", "--message-format=json-render-diagnostics"]
    if tree != ROOT:
        command.extend(["--target-dir", tree / "target"])
    output = subprocess.check_output(command, cwd=tree / "crates", text=True)
    binaries = {}
    for line in output.splitlines():
        event = json.loads(line)
        if event["reason"] == "compiler-artifact" and event.get("executable") and event["profile"]["test"]:
            binaries[event["target"]["name"]] = event["executable"]
    if binaries.keys() != {"tuka_agent", "tuka_runtime"}:
        raise ValueError(f"Unexpected test binaries: {list(binaries)}")
    return binaries


def measure(binaries, variant, trial, env):
    for name, binary in sorted(binaries.items()):
        command = [binary, "runtime_perf_", "--ignored", "--nocapture", "--test-threads=1"]
        if sys.platform == "darwin":
            command = ["/usr/bin/time", "-l", *command]
        run = subprocess.run(command, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        if run.returncode or "test result: ok. 2 passed;" not in run.stdout:
            raise RuntimeError(f"{name} benchmarks failed:\n{run.stdout[-2000:]}")
        for line in run.stdout.splitlines():
            if "PERF " in line:
                scenario, metric, p50, p95, *extra = line.split("PERF ", 1)[1].split()
                n = next((s[2:] for s in extra if s.startswith("n=")), "30")
                if metric.endswith("_ns"):
                    metric, unit = metric[:-3], "ns"
                elif metric.endswith("bytes"):
                    unit = "B"
                else:
                    unit = "writes/s" if metric == "writes_per_s" else "count"
                yield scenario, metric, unit, variant, trial, n, p50, p95
            peak = re.fullmatch(r"\s*(\d+)\s+(maximum resident set size|peak memory footprint)\s*", line)
            if peak:
                size, metric = peak.groups()
                yield "peak/" + name[5:], metric.replace(" ", "_"), "B", variant, trial, 1, size, size


def compare(args):
    env = os.environ.copy()
    env.pop("TUKA_PERF_FIXED_ORDER", None)
    if args.fixed_order:
        env["TUKA_PERF_FIXED_ORDER"] = "1"
    if args.output.exists():
        raise FileExistsError(f"Choose a new output directory: {args.output}")
    rows = []
    with tempfile.TemporaryDirectory(prefix="tuka-runtime-") as tmp:
        tree = Path(tmp).resolve()
        prepare_baseline(tree)
        with ThreadPoolExecutor() as pool:
            binaries = dict(zip(VARIANTS, pool.map(build, [tree, ROOT])))
        for trial in range(1, args.rounds + 1):
            # Avoid measurement interference; each scenario keeps its full concurrency.
            for variant in VARIANTS if trial % 2 else reversed(VARIANTS):
                print(f"Round {trial}/{args.rounds}: {variant}", flush=True)
                for sample in measure(binaries[variant], variant, trial, env):
                    rows.append(dict(zip(ROW, sample)))
    results = list(summarize(rows, args.rounds))
    # Check both binaries even if a metric was missing on *both* sides.
    cases = len(env["TUKA_PERF_CASES"].split(",")) if "TUKA_PERF_CASES" in env else 12
    expected = 138 + 84 + 13 * cases  # delivery, history, persistence/overlap
    if sum(not r["scenario"].startswith("peak/") for r in results) != expected:
        raise ValueError(f"Expected {expected} paired metrics excluding process peaks")
    args.output.mkdir(parents=True, exist_ok=False)
    with (args.output / "rounds.csv").open("x", encoding="utf-8", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=ROW, lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
    with (args.output / "summary.csv").open("x", encoding="utf-8", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=list(results[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(results)
    print(f"{len(results)} metrics written to {args.output}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    actions.add_parser("verify", help="recompute the published summary without building Rust")
    command = actions.add_parser("compare", help="build both versions and alternate benchmark runs")
    command.add_argument("output", type=Path, help="new output directory (must not exist)")
    command.add_argument("--rounds", type=int, default=3, help="paired rounds (default: 3)")
    command.add_argument("--fixed-order", action="store_true", help="use original thread creation order")
    options = parser.parse_args()
    if options.action == "verify":
        verify()
    else:
        if options.rounds < 1:
            parser.error("--rounds must be positive")
        compare(options)
