"""Build two isolated tukad executables, run only on a matching platform."""

import json
import os
import re
import runpy
import shutil
import statistics
import subprocess
from concurrent.futures import ThreadPoolExecutor
from itertools import chain
from pathlib import Path
from tempfile import TemporaryDirectory

from . import host, oracle, review

FIXTURE = Path(__file__).parent / "fixtures/platform/main.go"


def soak_summary(lines, waves):
    """Recheck both probes from their interleaved stdout, without a live host."""
    if not 1 <= waves <= 100000:
        raise ValueError("expected 1..100000 waves")
    checkpoints = sorted({1, waves, *range(30, waves + 1, 30)})
    samples = {"reference": [], "candidate": []}
    completed = {}
    final = (
        f"PASS waves={waves} turns={4 * waves + 1} model_calls={8 * waves + 2} "
        "encrypted, concurrent sessions, reconnect, isolation, lock, restart, shutdown"
    )
    for line in lines:
        role, _, observation = line.rstrip().partition(" ")
        if role not in samples or role in completed:
            raise ValueError("unknown probe or observation after completion")
        series = samples[role]
        if observation == final and len(series) == len(checkpoints):
            rss = [kb for _, kb in series]
            completed[role] = {
                "samples": len(series),
                "elapsed_ms": series[-1][0],
                "rss_kib": {
                    "first": rss[0],
                    "median": statistics.median(rss),
                    "max": max(rss),
                    "last": rss[-1],
                },
            }
            continue
        match = re.fullmatch(
            r"SAMPLE waves=(\d+) calls=(\d+) rss_kib=(\d+) elapsed_ms=(\d+)",
            observation,
        )
        if not match or len(series) >= len(checkpoints):
            raise ValueError(f"{role} missing or unexpected sample")
        n, calls, kb, ms = map(int, match.groups())
        if (
            n != checkpoints[len(series)]
            or calls != 8 * n + 2
            or kb <= 0
            or ms < (n - 1) * 10000
            or (series and ms < series[-1][0])
        ):
            raise ValueError(f"{role} invalid sample at wave {n}")
        series.append((ms, kb))
    if completed.keys() != samples.keys():
        raise ValueError("both probes must finish and pass restart checks")
    return {
        "waves": waves,
        "turns_per_process": 4 * waves + 1,
        "model_calls_per_process": 8 * waves + 2,
        **completed,
    }


def machine():
    return "-".join(
        subprocess.check_output(
            ["go", "env", "GOHOSTOS", "GOHOSTARCH"],
            cwd=oracle.ROOT / "daemon",
            text=True,
        ).splitlines()
    )


def build_pair(reference, target, destination):
    build = runpy.run_path(str(oracle.ROOT / "scripts/build-tukad.py"))
    if target not in build["TARGETS"]:
        raise ValueError("unsupported platform")
    if oracle.TARGET.resolve() not in destination.resolve().parents:
        raise ValueError("keep test binaries under crates/tuka-harness/target")
    destination.mkdir(parents=True, exist_ok=False)
    # Prepare the same pinned native dependencies before taking the two
    # snapshots. No production data, installed apps or writable session files.
    build["build_harness"](target)
    cc = build["prepare"](target)
    system, arch = target.split("-")
    suffix = ".exe" if system == "windows" else ""
    ldflags = "-linkmode=external -s -w"
    if system == "windows":
        ldflags += " '-extldflags=-O2 -Wl,--strip-debug'"
    report = {
        "source": review.fingerprint(),
        "reference": reference,
        "platform": target,
        "fixture": oracle.sha(FIXTURE),
        "binaries": {},
    }
    with TemporaryDirectory(prefix="tuka-platform-") as temp:
        for name in ("reference", "candidate"):
            tree = Path(temp).resolve() / name
            src, env = host.prepare(
                tree, name == "candidate", reference, cross_build=True
            )
            env.update(GOOS=system, GOARCH=arch, CGO_ENABLED="1", CC=" ".join(cc))
            if system == "linux" and name == "candidate":
                env["CGO_LDFLAGS"] = "-lunwind"
            out = destination / (name + suffix)
            subprocess.run(
                [
                    "go",
                    "build",
                    "-trimpath",
                    "-ldflags=" + ldflags,
                    "-o",
                    out,
                    "./cmd/tukad",
                ],
                cwd=src,
                env=env,
                check=True,
            )
            build["inspect_binary"](out, target)
            report["binaries"][name] = oracle.sha(out)
            print("BUILT", target, name, report["binaries"][name], flush=True)
    probe = destination / ("platform" + suffix)
    env = dict(os.environ, CGO_ENABLED="0", GOOS=system, GOARCH=arch)
    subprocess.run(
        ["go", "build", "-trimpath", "-o", probe, FIXTURE],
        env=env,
        cwd=oracle.ROOT,
        check=True,
    )
    if review.fingerprint() != report["source"]:
        raise ValueError("candidate changed during build")
    report["probe"] = oracle.sha(probe)
    (destination / "build.json").write_text(json.dumps(report, indent=2) + "\n")


def run_pair(destination, rg=None, *, waves=0):
    info = json.loads((destination / "build.json").read_text())
    if (
        info["source"] != review.fingerprint()
        or info["platform"] != machine()
        or info["fixture"] != oracle.sha(FIXTURE)
    ):
        raise ValueError("a matching host and current native probe are required")
    if info["reference"] not in oracle.REFERENCES or set(info["binaries"]) != {
        "reference",
        "candidate",
    }:
        raise ValueError("unreviewed platform pair")
    suffix = ".exe" if os.name == "nt" else ""
    probe = destination / ("platform" + suffix)
    if oracle.sha(probe) != info["probe"]:
        raise ValueError("probe changed")
    if rg:
        dest = destination / ("rg" + suffix)
        if dest.exists() and oracle.sha(dest) != oracle.sha(rg):
            raise ValueError("a different rg is already installed in the fixture")
        if not dest.exists():
            shutil.copyfile(rg, dest)
            dest.chmod(0o700)
    names = ("reference", "candidate")
    for name in names:
        path = destination / (name + suffix)
        if oracle.sha(path) != info["binaries"][name]:
            raise ValueError("platform binary changed")
    if waves:
        # Both processes run against separate databases and mock servers.
        def sustain(name):
            path = destination / (name + suffix)
            with subprocess.Popen(
                [probe, "-waves", str(waves), path],
                cwd=destination,
                stdout=subprocess.PIPE,
                text=True,
            ) as child:
                observations = []
                for line in child.stdout:
                    observation = f"{name} {line.rstrip()}"
                    observations.append(observation)
                    print(observation, flush=True)
                if child.wait():
                    raise ValueError(f"{name} did not complete all {waves} rounds")
                return observations

        with ThreadPoolExecutor(max_workers=2) as pool:
            soak_summary(chain.from_iterable(pool.map(sustain, names)), waves)
        return
    for name in names:
        path = destination / (name + suffix)
        print("NATIVE", name, flush=True)
        subprocess.run([probe, path], cwd=destination, check=True, timeout=420)
