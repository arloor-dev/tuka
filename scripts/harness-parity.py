#!/usr/bin/env python3
"""Read-only parity checks. Export writes a new file outside the fixture tree."""

import argparse
import copy
import json
import subprocess
import sys
from pathlib import Path

from harness_parity.oracle import (
    BASE,
    PROBES,
    REFERENCES,
    ROOT,
    SHA,
    TARGET,
    export,
    sha,
    tests,
)


def require(value, reason):
    if not value:
        raise ValueError(reason)


def first(a, b, path=""):
    if type(a) is not type(b):
        return path, a, b
    if isinstance(a, (list, dict)):
        keys = (
            range(max(len(a), len(b)))
            if isinstance(a, list)
            else list(a) + [k for k in b if k not in a]
        )
        for k in keys:
            sub = f"{path}[{k}]" if isinstance(k, int) else f"{path}.{k}"
            try:
                diff = first(a[k], b[k], sub)
            except (KeyError, IndexError):
                return (
                    sub,
                    "present"
                    if (k < len(a) if isinstance(k, int) else k in a)
                    else "absent",
                    "shape differs",
                )
            if diff:
                return diff
    elif a != b:
        return path, a, b
    return None


def compare(case, seed, expected, actual):
    diff = first(expected, actual)
    if diff:
        path, a, b = diff
        step = path.partition("]")[0].lstrip("[")
        raise ValueError(
            f"case={case} step={step} field={path} expected={str(a)[:80]} actual={str(b)[:80]} seed={seed}"
        )


def baseline():
    m = json.loads((BASE / "manifest.json").read_text())
    require(
        m["version"] == 1 and m["source"] == SHA and set(m["seeds"]) == set(PROBES),
        "invalid manifest",
    )
    require(
        m["probe_sha256"] == sha(ROOT / "scripts/harness_parity/probes.py"),
        "probe drift",
    )
    expected = {}
    for seed, meta in m["seeds"].items():
        data = BASE / "cases" / (seed + ".json")
        path = BASE / "expected" / (seed + ".json")
        require(
            meta["oracle"] == "go"
            and meta["input_sha256"] == sha(data)
            and meta["expected_sha256"] == sha(path),
            seed + " drift",
        )
        require(
            meta["tests"] == ["/".join(pair) for pair in tests(PROBES[seed])],
            seed + " tests",
        )
        rows = json.loads(path.read_text())
        script = json.loads(data.read_text())
        require(
            rows
            and len(rows) == meta["count"]
            and script["case_id"] == seed
            and script["observations"] == [x["kind"] for x in rows]
            and script["scripted_inputs"]
            and script["invariants"],
            seed + " incomplete",
        )
        for i, x in enumerate(rows):
            require(
                x["case_id"] == seed
                and x["step"] == i
                and x["layer"] == meta["layer"]
                and x["logical_id"]
                and x["attempt"] > 0
                and x["payload"]
                and all(0 <= c < i for c in x["causes"]),
                seed + " invalid observation",
            )
        expected[seed] = rows
    return m, expected


def mutations(expected):
    for seed, change, path in [
        (
            "tools",
            lambda t: t[1]["payload"].update(first="read", second="patch"),
            "[1].payload.first",
        ),
        ("tools", lambda t: t[3]["payload"].pop("signature"), "[3].payload.signature"),
        ("tools", lambda t: t[0]["payload"].update(edits=2), "[0].payload.edits"),
        ("reset", lambda t: t.pop(1), "[1].step"),
        (
            "compact",
            lambda t: t[2]["payload"].update(shared_session=True),
            "[2].payload.shared_session",
        ),
    ]:
        changed = copy.deepcopy(expected[seed])
        change(changed)
        diff = first(expected[seed], changed)
        require(diff and diff[0] == path, f"missed mutation {seed} {path}")
        print("REJECT", seed, path)


def spec(record, actual):
    require(
        record.get("oracle") == "spec"
        and record.get("invariants")
        and record.get("counterexamples")
        and record.get("terminal")
        and actual.get("trace")
        and actual.get("terminal") == record["terminal"],
        "incomplete spec or trace",
    )
    for name, want in record["invariants"].items():
        require(
            name in actual["trace"] and first(want, actual["trace"][name]) is None,
            "invariant: " + name,
        )
    for name, bad in record["counterexamples"].items():
        require(
            name in record["invariants"] and first(record["invariants"][name], bad),
            "ineffective negative: " + name,
        )


def self_test():
    record = {
        "oracle": "spec",
        "invariants": {"calls": 0},
        "counterexamples": {"calls": 1},
        "terminal": "waiting",
    }
    actual = {"trace": {"calls": 0}, "terminal": "waiting"}
    spec(record, actual)
    for field in [*record, "trace", "mixed"]:
        try:
            spec(
                {k: v for k, v in record.items() if k != field}
                if field != "mixed"
                else dict(record, oracle="go"),
                actual if field != "trace" else dict(actual, trace={}),
            )
        except ValueError:
            continue
        raise ValueError("invalid spec accepted: " + field)
    require(
        first(1, True)
        and first([], None)
        and first({"x": None}, {})
        and first(["a"], []),
        "type or key loss",
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "mode", choices=["export", "compare", "self-test", "check", "gate"]
    )
    parser.add_argument("--suite", required=True)
    parser.add_argument("--case")
    parser.add_argument("--out", type=Path)
    parser.add_argument(
        "--rg", type=Path, help="bundled ripgrep for the native PLAT-001 probe"
    )
    parser.add_argument(
        "--reference",
        choices=REFERENCES,
        help="ADK reference for paired host runs only",
    )
    args = parser.parse_args()
    if args.reference and (
        args.mode != "compare"
        or args.suite not in ("host", "P06", "P07", "P08", "P09", "P10", "P11", "P12")
    ):
        parser.error("the frozen P01–P05A oracle cannot be changed")
    m, expected = baseline()
    suite = args.suite
    if args.rg and (args.mode != "compare" or args.case != "PLAT-001"):
        parser.error("--rg is only valid for PLAT-001")
    if args.mode == "gate":
        from harness_parity.review import gate

        require(
            suite == "P12" and not args.case and not args.out,
            "gate requires the entire P12 evidence ledger",
        )
        gate()
        return
    if args.mode == "export":
        require(
            suite == "P01"
            and args.out
            and TARGET.resolve() in args.out.resolve().parents,
            "export requires new target/ file",
        )
        result = export()
        with args.out.open("x") as out:
            json.dump(result, out, indent=2)
        return
    if args.mode == "check":
        from harness_parity.rust import run

        require(suite == "P05A", "unknown spec suite")
        records = json.loads((BASE / "orchestration.json").read_text())
        require(
            set(records) == {f"ORCH-{i:03d}" for i in range(1, 16) if i != 7},
            "wrong spec coverage",
        )
        require(not args.case or args.case in records, "unknown spec case")
        results = run(suite)
        for case in [args.case] if args.case else records:
            record = records[case]
            require(
                case in results and len(results[case]) == 1,
                case + " missing observation",
            )
            row = results[case][0]
            actual = {"terminal": row["kind"], "trace": row["payload"]}
            spec(record, actual)
            for key, bad in record["counterexamples"].items():
                changed = copy.deepcopy(actual)
                changed["trace"][key] = bad
                try:
                    spec(record, changed)
                except ValueError as err:
                    require(str(err) == "invariant: " + key, "wrong rejection")
                else:
                    raise ValueError("accepted mutation: " + case)
            print("PASS", case, "spec and negatives")
        return
    if args.mode == "compare" and suite in (
        "host",
        "P06",
        "P07",
        "P08",
        "P09",
        "P10",
        "P11",
        "P12",
    ):
        from harness_parity import host, oracle

        if args.case in host.EXTERNAL:
            if suite != "host" and args.case not in host.matrix()[suite]:
                parser.error("wrong suite for " + args.case)
            if args.case == "CUT-001":
                from harness_parity.review import self_test as review_test

                require(
                    not args.out and not args.reference,
                    "CUT-001 tests the fixed reference pair",
                )
                review_test()
            elif args.case == "PERF-001":
                from harness_parity import performance

                require(args.out, "PERF-001 requires a new --out file under target/")
                performance.run("compare", args.reference or oracle.PAIRED, args.out)
            else:
                from harness_parity import platforms

                require(
                    args.out, "PLAT-001 requires a new --out directory under target/"
                )
                platforms.build_pair(
                    args.reference or oracle.PAIRED,
                    platforms.machine(),
                    args.out.resolve(),
                )
                platforms.run_pair(args.out.resolve(), args.rg)
            return
        if args.out:
            parser.error("paired Go comparisons do not write output")
        host.compare_host(suite, args.case, expected, compare, args.reference or SHA)
        return
    require(suite in m["suites"], "unknown suite")
    cases = m["suites"][suite]
    if args.case:
        require(args.case in cases, "unknown case for suite")
        cases = {args.case: cases[args.case]}
    require(cases and all(cases.values()), "empty cases")
    if args.mode == "self-test":
        require(suite == "P01" and not args.case, "self-test requires all P01 cases")
        self_test()
    if suite == "P01":
        if "BASE-001" in cases:
            for attempt in range(2):
                rows = export()
                require(rows.keys() == expected.keys(), "missing seed")
                for seed in expected:
                    compare("BASE-001", seed, expected[seed], rows[seed])
                print(
                    f"PASS BASE-001 export {attempt + 1}: {len(rows)} seeds, {sum(map(len, rows.values()))} observations"
                )
        if "BASE-002" in cases:
            mutations(expected)
            print("PASS BASE-002")
        return
    from harness_parity.rust import differential

    differential(suite, cases, expected, compare)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, subprocess.CalledProcessError) as e:
        sys.exit(str(e))
