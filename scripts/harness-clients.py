#!/usr/bin/env python3
"""Exercise both native clients against disposable loopback-only harness fixtures."""

import argparse
import contextlib
import json
import re
import runpy
import shlex
import sqlite3
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

from harness_parity import host, oracle

DESKTOP = runpy.run_path(str(oracle.ROOT / "scripts/test-desktop.py"))


@contextlib.contextmanager
def mac_client(tmp):
    archive = tmp / "desktop.tgz"
    DESKTOP["package"](archive, {"matrix": {"macos": ["unit"]}, "baseline": None})
    folder = "tuka-desktop-tests/harness-" + uuid.uuid4().hex

    def remote(script, extra=(), **kwargs):
        cmd = [
            "ssh",
            *DESKTOP["SSH"],
            *extra,
            "macmini",
            "/usr/bin/caffeinate -diu /bin/zsh -lc " + shlex.quote(script),
        ]
        return subprocess.run(cmd, check=True, timeout=600, **kwargs)

    def run(port=None, *, mode="question"):
        # Reuse only the test worker's locked build cache. Never invoke the installed app.
        name = {
            "question": "start_cross_client_question_fixture",
            "async": "stop_cross_client_task_fixture",
            "history": "replay_cross_client_history_fixture",
        }[mode]
        args = ["--no-run"] if port is None else [name, "--", "--ignored"]
        source = f"""set -e
cd {folder}
export CARGO_TARGET_DIR="$HOME/tuka-desktop-tests/target" TUKA_TERMINAL_ARCHIVES="$PWD/terminal-archives"
export MACOSX_DEPLOYMENT_TARGET=14.0 CARGO_PROFILE_DEV_DEBUG=0 PATH="$HOME/.cargo/bin:$PATH"
export TUKA_HITL_FIXTURE_PORT={port or 0}
export TUKA_ASYNC_FIXTURE_PORT={port or 0}
export TUKA_HISTORY_FIXTURE_PORT={port or 0}
python3 - <<'SUB'
import subprocess,fcntl
lock=open("../worker.lock","a+b")
fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
subprocess.run(["cargo","test","--offline","--locked",*{args!r}],cwd="candidate/desktop",check=True)
SUB"""
        forwarding = []
        if (
            port
            and not (Path.home() / folder / "candidate/desktop/Cargo.toml").is_file()
        ):
            forwarding = [
                "-oExitOnForwardFailure=yes",
                "-R",
                f"127.0.0.1:{port}:127.0.0.1:{port}",
            ]
        try:
            process = remote(source, forwarding, stdout=subprocess.PIPE, text=True)
        except subprocess.CalledProcessError as exc:
            for line in (exc.stdout or "").splitlines():
                if "panicked at" in line or line.startswith(("assertion ", "Error: ")):
                    print(line[:240], file=sys.stderr)
            raise
        if port and "test result: ok. 1 passed; 0 failed;" not in process.stdout:
            raise ValueError(f"macOS test missing or skipped: {name}")

    remote(f"umask 077; mkdir -p tuka-desktop-tests && mkdir {folder}")
    try:
        with archive.open("rb") as file:
            remote(f"cd {folder} && tar xzf -", stdin=file)
        run()
        yield run
    finally:
        remote(f"rm -rf -- {folder}")


def android(adb, port, *, mode="question", settled=False):
    mapping = f"tcp:{port}"
    subprocess.run([*adb, "reverse", "--no-rebind", mapping, mapping], check=True)
    try:
        cls, key = {
            "question": (
                "ComposerMenuTest#answerQuestionFromRestartedFixture",
                "hitlPort",
            ),
            "async": (
                "AsyncNativeClientTest#openStreamsAndStopDesktopTask",
                "asyncPort",
            ),
            "history": (
                "HistoryNativeClientTest#replayAcrossModelSwitchCompactAndRollback",
                "historyPort",
            ),
        }[mode]
        cmd = [
            *adb,
            "shell",
            "am",
            "instrument",
            "-w",
            "-e",
            "class",
            "com.arloor.tuka.feature.agent." + cls,
            "-e",
            key,
            str(port),
            *(
                ["-e", "asyncPhase", "settled" if settled else "waiting"]
                if mode == "async"
                else []
            ),
            "com.arloor.tuka.debug.test/androidx.test.runner.AndroidJUnitRunner",
        ]
        response = subprocess.check_output(cmd, timeout=80, text=True)
        if "OK (1 test)" not in response or "FAILURES" in response or "I\n" in response:
            for line in response.splitlines():
                if (
                    ".kt:" in line and cls.split("#")[0] in line
                ) or "AssertionError:" in line:
                    print(line[:240], file=sys.stderr)
            raise ValueError("Android test missing, skipped or failed: " + cls)
    finally:
        subprocess.run([*adb, "reverse", "--remove", mapping], check=True)


@contextlib.contextmanager
def serve(binary, root, env, *, mode="question"):
    path = root / "port"
    path.unlink(missing_ok=True)
    test, key = {
        "question": ("TestQuestionClientFixture", "TUKA_HITL_FIXTURE_DIR"),
        "async": ("TestAsyncNativeClientFixture", "TUKA_ASYNC_FIXTURE_DIR"),
        "history": ("TestHarnessNativeHistoryFixture", "TUKA_HISTORY_FIXTURE_DIR"),
    }[mode]
    process = subprocess.Popen(
        [str(binary), "-test.run=^" + test + "$", "-test.timeout=12m"],
        cwd=root,
        env={**env, key: str(root)},
    )
    try:
        end = time.monotonic() + 30
        while not path.exists() or not path.stat().st_size:
            if process.poll() is not None or time.monotonic() > end:
                raise ValueError(f"{test} failed to start")
            time.sleep(0.05)
        yield int(path.read_text())
        if process.poll() is not None:
            raise ValueError("unexpected fixture exit")
        if mode != "question":
            (root / "done").touch()
            if process.wait(timeout=15):
                raise ValueError(f"{test} fixture failed")
    finally:
        if process.poll() is None:
            process.kill()
        process.wait(timeout=15)


def verify(root):
    end = time.monotonic() + 15
    uri = (root / "fixture.db").as_uri() + "?mode=ro"
    with contextlib.closing(sqlite3.connect(uri, uri=True)) as db:
        while True:
            state = db.execute("select phase from tuka_hitl_questions").fetchall()
            if state == [("closed",)]:
                break
            if time.monotonic() > end:
                raise ValueError(f"unsettled question {state}")
            time.sleep(0.1)
        inputs = results = final = 0
        for (raw,) in db.execute(
            "select content from events where content is not null order by rowid"
        ):
            for part in (json.loads(raw) or {}).get("parts", []):
                fr = part.get("functionResponse") or {}
                inputs += fr.get("name") == "adk_request_confirmation"
                results += (
                    fr.get("name") == "ask_user"
                    and fr["response"].get("status") == "answered"
                )
                text = part.get("text", "")
                final += (
                    text.startswith("Got your answer:")
                    and "android-fixture-choice" in text
                )
        if (inputs, results, final) != (1, 1, 1):
            raise ValueError(
                f"confirmation/receipt/final mismatch {inputs}/{results}/{final}"
            )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--serial",
        required=True,
        help="isolated Android emulator with both debug APKs installed",
    )
    parser.add_argument("--reference", choices=oracle.REFERENCES, default=oracle.PAIRED)
    parser.add_argument(
        "--suite", choices=["all", "question", "async", "history"], default="all"
    )
    args = parser.parse_args()
    if not re.fullmatch("emulator-[0-9]+", args.serial):
        parser.error("isolated emulator required")
    adb = ["adb", "-s", args.serial]
    for pkg in ("com.arloor.tuka.debug", "com.arloor.tuka.debug.test"):
        if (
            not subprocess.check_output([*adb, "shell", "pm", "path", pkg])
            .strip()
            .startswith(b"package:")
        ):
            parser.error("install both debug APKs on the isolated emulator first")
    with tempfile.TemporaryDirectory(prefix="tuka-hitl-") as tmp:
        tmp = Path(tmp).resolve()
        oracle.prepare_local()
        reference = oracle.snapshot(tmp, args.reference)
        for test in ("async_clients_test.go", "native_history_test.go"):
            fixture = Path("internal/api") / test
            (reference / fixture).write_text(
                host.reference_test((oracle.ROOT / "daemon" / fixture).read_text())
            )
        env = oracle.environment(tmp)
        env["TUKA_ASYNC_PARALLEL"] = "1"
        for name, src in (
            ("reference", reference),
            ("candidate", oracle.ROOT / "daemon"),
        ):
            subprocess.run(
                [
                    "go",
                    "test",
                    "-gcflags=all=-N -l",
                    "-c",
                    "-o",
                    str(tmp / name),
                    "./internal/api",
                ],
                cwd=src,
                env=env,
                check=True,
            )
        if args.suite in ("all", "async"):
            for name in ("reference", "candidate"):
                root = tmp / ("async-" + name)
                root.mkdir(mode=0o700)
                with serve(tmp / name, root, env, mode="async") as port:
                    # The existing isolated GPUI replay uses a fixed loopback port.
                    cmd = [
                        "ssh",
                        *DESKTOP["SSH"],
                        "-oExitOnForwardFailure=yes",
                        "-R",
                        f"127.0.0.1:24687:127.0.0.1:{port}",
                        "macmini",
                        "/usr/bin/caffeinate -diu /bin/sh -c 'echo ready; cat >/dev/null'",
                    ]
                    with subprocess.Popen(
                        cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE
                    ) as tunnel:
                        try:
                            if tunnel.stdout.readline() != b"ready\n":
                                raise ValueError("macOS fixture forwarding unavailable")
                            subprocess.run(
                                [
                                    sys.executable,
                                    "scripts/test-desktop.py",
                                    "regression",
                                    "--platform",
                                    "macos",
                                    "--suite",
                                    "async-client",
                                ],
                                cwd=oracle.ROOT,
                                check=True,
                            )
                            android(adb, port, mode="async")
                        finally:
                            tunnel.stdin.close()
                            if tunnel.wait(timeout=20):
                                raise ValueError("macOS forwarding failed")
                    with mac_client(tmp) as stop:
                        stop(port, mode="async")
                    android(adb, port, mode="async", settled=True)
                print(
                    "PASS",
                    name,
                    "native macOS + Android streams, 2 succeeded, 1 cancelled, duplicate cancel, reconnect",
                    flush=True,
                )
        if args.suite == "async":
            return
        with mac_client(tmp) as ask:
            if args.suite in ("all", "history"):
                for name in ("reference", "candidate"):
                    root = tmp / ("history-" + name)
                    root.mkdir(mode=0o700)
                    with serve(tmp / name, root, env, mode="history") as port:
                        ask(port, mode="history")
                        android(adb, port, mode="history")
                    print(
                        "PASS",
                        name,
                        "macOS + Android model switch, manual checkpoint, rollback, stale rejection, 8 wire requests",
                        flush=True,
                    )
                if args.suite == "history":
                    return
            for first, second in (
                ("reference", "reference"),
                ("candidate", "candidate"),
                ("reference", "candidate"),
                ("candidate", "reference"),
            ):
                root = tmp / (first + "-" + second)
                root.mkdir(mode=0o700)
                with serve(tmp / first, root, env) as port:
                    ask(port)
                with serve(tmp / second, root, env) as port:
                    android(adb, port)
                    verify(root)
                print(
                    "PASS",
                    first,
                    "macOS ask -> hard kill ->",
                    second,
                    "Android answer, 1 confirmation, 1 receipt, 1 final",
                    flush=True,
                )


if __name__ == "__main__":
    main()
