"""Frozen daemon test exporter, independent of any Rust implementation."""

import hashlib
import json
import os
import shutil
import subprocess
import sys
from functools import lru_cache
from pathlib import Path
from tempfile import TemporaryDirectory

from .probes import PROBES, inject

ROOT = Path(__file__).resolve().parents[2]
CRATE = ROOT / "crates/tuka-harness"
TARGET = CRATE / "target"
BASE = ROOT / "testdata/harness/v1"
SHA = "dc175a5c8eb55b303aef4a8978e3b7ddb98839bb"
# Q01 stays immutable even after an independent streaming fix on master.
PAIRED = "e2927508c5783653533458277fad8f294fad014e"
REFERENCES = (SHA, PAIRED)
INTERNAL = "github.com/arloor/tuka/daemon/internal/"


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


@lru_cache(maxsize=1)
def prepare_local():
    """Refresh the cgo archives before copying them or compiling a candidate."""
    subprocess.run(
        [sys.executable, ROOT / "scripts/build-tukad.py", "prepare"],
        cwd=ROOT,
        check=True,
        stdout=sys.stderr,
    )


def tests(probes):
    return list(
        dict.fromkeys((str(Path(file).parent), test) for file, test, *_ in probes)
    )


def environment(tmp):
    allowed = (
        "PATH",
        "LANG",
        "LC_ALL",
        "USER",
        "SYSTEMROOT",
        "CC",
        "CXX",
        "CGO_ENABLED",
        "SDKROOT",
        "DEVELOPER_DIR",
        "GOTOOLCHAIN",
        "GOPROXY",
        "http_proxy",
        "https_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "all_proxy",
        "ALL_PROXY",
        "GOROOT",
    )
    env = {k: v for k, v in os.environ.items() if k in allowed}
    for key in ("GOPATH", "GOCACHE", "GOMODCACHE"):
        env[key] = subprocess.check_output(
            ["go", "env", key], text=True, cwd=ROOT / "daemon"
        ).strip()
    home = tmp / "home"
    home.mkdir(exist_ok=True)
    scratch = tmp / "tmp"
    scratch.mkdir(exist_ok=True, mode=0o700)
    env.update(
        HOME=str(home),
        USERPROFILE=str(home),
        NO_PROXY="localhost,127.0.0.1,::1",
        no_proxy="localhost,127.0.0.1,::1",
        GOWORK="off",
        TMPDIR=str(scratch),
        TMP=str(scratch),
        TEMP=str(scratch),
    )
    return env


def snapshot(tmp, revision=SHA):
    if revision not in REFERENCES:
        raise ValueError("unreviewed reference")
    with (tmp / "src.tar").open("wb") as out:
        subprocess.run(
            [
                "git",
                "archive",
                revision,
                "daemon",
                "relay",
                "builtin-skills",
                "testdata/session-runs",
            ],
            cwd=ROOT,
            stdout=out,
            check=True,
        )
    subprocess.run(["tar", "xf", "src.tar"], cwd=tmp, check=True)
    # Use the existing generated driver and SQLCipher archive from prepare.
    driver = Path("daemon/third_party/go-sqlite3")
    for pattern in ["upstream_*.go", "sqlite3*.h", "native/*/lib*.a"]:
        for src in (ROOT / driver).glob(pattern):
            dest = tmp / src.relative_to(ROOT)
            dest.parent.mkdir(exist_ok=True, parents=True)
            shutil.copyfile(src, dest)
    if not (tmp / driver / "upstream_sqlite3.go").exists():
        raise ValueError("missing prepared SQLCipher driver")
    return tmp / "daemon"


def run_tests(src, env, targets):
    args = [
        "go",
        "test",
        "-gcflags=all=-N -l",
        "-count=1",
        "-json",
        "-run",
        "^(" + "|".join(sorted({name for _, name in targets})) + ")$",
    ]
    args.extend(sorted({"./internal/" + pkg for pkg, _ in targets}))
    run = subprocess.run(
        args, env=env, cwd=src, stdout=subprocess.PIPE, text=True, check=False
    )
    passed, observed = set(), {}
    for line in run.stdout.splitlines():
        row = json.loads(line)
        action = row["Action"]
        key = (
            row.get("Package", "").removeprefix(INTERNAL),
            row.get("Test", "").split("/")[0],
        )
        if action in ("fail", "skip", "build-fail"):
            raise ValueError(f"{key}: {action} (no trace exported)")
        if action == "pass" and "/" not in row.get("Test", ""):
            passed.add(key)
        if action == "output" and "HARNESS_V1 " in row["Output"]:
            kind, payload = row["Output"].split("HARNESS_V1 ", 1)[1].split(" ", 1)
            observed.setdefault(key, []).append((kind, json.loads(payload)))
    if run.returncode or set(targets) - passed:
        raise ValueError(f"missing tests: {set(targets) - passed}")
    return observed


def export():
    TARGET.mkdir(exist_ok=True)
    with TemporaryDirectory(dir=TARGET) as tmp:
        tmp = Path(tmp).resolve()
        src = snapshot(tmp)
        inject(src / "internal")
        targets = [pair for probes in PROBES.values() for pair in tests(probes)]
        return traces(run_tests(src, environment(tmp), targets))


def traces(observed):
    result = {}
    for case, probes in PROBES.items():
        rows = []
        for pkg, test in tests(probes):
            if not observed.get((pkg, test)):
                raise ValueError(f"no observations for {pkg}/{test}")
            prev = None
            for kind, data in observed[(pkg, test)]:
                index = len(rows)
                rows.append(
                    {
                        "case_id": case,
                        "step": index,
                        "layer": "L1",
                        "kind": kind,
                        "logical_id": test,
                        "attempt": 2
                        if case == "reset" and any(x["kind"] == "reset" for x in rows)
                        else 1,
                        "payload": data,
                        "causes": [] if prev is None else [prev],
                    }
                )
                prev = index
        result[case] = rows
    return result
