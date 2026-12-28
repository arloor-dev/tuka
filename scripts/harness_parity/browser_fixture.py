"""Extra macmini checks for the bundled CLI and a fresh headless Edge profile."""

import argparse
import json
import os
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

from . import host, oracle

CLI_TESTS = [
    "TestCDPRelayAutoRecoversWedgedAgentBrowserAfterTimeout",
    "TestCDPRelayEndToEndWithRealAgentBrowser",
    "TestManagerUsesBundledAgentBrowserWithoutPATH",
    "TestParallelBridge",
    "TestRealAgentBrowserAttachedWebSocketOnlyReuse",
    "TestSubagentIntentTabGroupSwitchingWithRealAgentBrowser",
]


def run(reference):
    edge = Path("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge")
    cli = oracle.ROOT / "desktop/target/bundle-tools/bin/agent-browser"
    if not edge.is_file() or not cli.is_file():
        raise ValueError("requires Edge and the macOS bundle's agent-browser")
    version = subprocess.check_output([cli, "--version"], text=True).strip()
    print(version, flush=True)
    with TemporaryDirectory(prefix="tbr-", dir="/private/tmp") as temp:
        for name in ("reference", "candidate"):
            src, env = host.prepare(Path(temp) / name, name == "candidate", reference)
            env.update(
                PATH=str(cli.parent) + os.pathsep + env["PATH"],
                TUKA_REQUIRE_BUNDLED_AGENT_BROWSER="1",
                TUKA_BROWSER_RELAY_ADDR="127.0.0.1:0",
            )
            oracle.run_tests(src, env, [("browseragent", t) for t in CLI_TESTS])
            print(
                "PASS",
                name,
                len(CLI_TESTS),
                "CLI, mock CDP and extension tests",
                flush=True,
            )
            # Never attach to the desktop profile. The blank copy has no
            # secrets and SSH test sessions cannot unlock a GUI keychain.
            wrapper = src / "fixture-edge"
            wrapper.write_text("""#!/bin/sh
set -eu
profile=no
headless=no
for arg in "$@"; do
    case "$arg" in
        --user-data-dir="$TMPDIR"/tuka-browser-profile-*) profile=yes ;;
        --user-data-dir=*) exit 61 ;;
        --headless=new) headless=yes ;;
    esac
done
test "$profile-$headless" = yes-yes || exit 62
exec "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge" --use-mock-keychain "$@"
""")
            wrapper.chmod(0o700)
            path = src / "internal/api/async_live_control_test.go"
            code = path.read_text()
            needle = "ManagerConfig{UserDataDir: profile, DataDir: t.TempDir()}"
            if code.count(needle) != 1:
                raise ValueError("review Edge fixture isolation")
            path.write_text(
                code.replace(
                    needle,
                    'ManagerConfig{ExecutablePath: os.Getenv("TEST_EDGE"), PreferredBrowser: browseragent.BrowserEdge, UserDataDir: profile, DataDir: t.TempDir()}',
                )
            )
            env.update(TEST_EDGE=str(wrapper), TUKA_ASYNC_LIVE_CONTROL="1")
            test = "TestAsyncLiveControl"
            proc = subprocess.run(
                [
                    "go",
                    "test",
                    "-gcflags=all=-N -l",
                    "-count=1",
                    "-timeout=3m",
                    "-json",
                    "-run",
                    "^TestAsyncLiveControl$/^browser_agent$/^(handover|timeout)$",
                    "./internal/api",
                ],
                env=env,
                cwd=src,
                text=True,
                capture_output=True,
                check=False,
                timeout=220,
            )
            passed = set()
            for line in proc.stdout.splitlines():
                row = json.loads(line)
                if row["Action"] in ("build-fail", "fail", "skip"):
                    raise ValueError(f"{name} browser fixture {row['Action']}")
                if row.get("Test") and row["Action"] == "pass":
                    passed.add(row["Test"])
            if proc.returncode or passed != {
                test,
                test + "/browser_agent/handover",
                test + "/browser_agent/timeout",
            }:
                raise ValueError(f"{name} incomplete fixture")
            print(
                "PASS", name, "headless Edge, browser handover and timeout", flush=True
            )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--reference", choices=oracle.REFERENCES, default=oracle.PAIRED)
    run(p.parse_args().reference)
