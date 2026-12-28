"""Prove that the Rust engine controls actual host requests and tool effects.

Run with PYTHONPATH=scripts python3 -m harness_parity.kernel_check after prepare.
Only the disposable Rust source changes between builds. No test hook or
environment variable is added to the product.
"""

import runpy
import shutil
import subprocess
from collections import Counter
from pathlib import Path
from tempfile import TemporaryDirectory

from . import host, oracle

PROFILES = {
    "responses",
    "oauth",
    "compatible",
    "chat",
    "deepseek",
    "grok",
    "developer",
    "vertex",
}

# Input and tool contents never enter this trace. Each observation is just
# an action name emitted by a private throwaway copy of Engine::advance.
ACTION_TRACE = """
        let kind = match action {
            Action::Generate => "generate",
            Action::Dispatch { .. } => "dispatch",
            Action::Waiting => "waiting",
            Action::Finished => "finished",
            _ => "other",
        };
        eprintln!("HARNESS_V1 engine {}", serde_json::json!(kind));
"""


def main():
    with TemporaryDirectory(prefix="tuka-kernel-") as tmp:
        tree = Path(tmp).resolve() / "candidate"
        go, env = host.prepare(tree, True, oracle.PAIRED)
        for file in ("scripts/build-tukad.py", "scripts/native-deps.lock.json"):
            (tree / file).parent.mkdir(exist_ok=True)
            shutil.copyfile(oracle.ROOT / file, tree / file)
        build = runpy.run_path(str(tree / "scripts/build-tukad.py"))
        target = "-".join(
            subprocess.check_output(
                ["go", "env", "GOHOSTOS", "GOHOSTARCH"], cwd=go, text=True
            ).splitlines()
        )
        crate = tree / "crates/tuka-harness"
        shutil.copytree(
            oracle.CRATE,
            crate,
            dirs_exist_ok=True,
            ignore=shutil.ignore_patterns("target"),
        )
        engine = crate / "src/engine.rs"
        rust = engine.read_text()
        marker = "        Ok(Transition {"
        # Observe the actual HTTP server and tool counters only on the exact
        # Rust refusal. Other errors still fail the original round-trip test.
        fixture = go / "internal/harness/kernel_wire_test.go"
        code = fixture.read_text()
        match = (
            "if err != nil {\n\t\t\t\t\tt.Fatal(err)\n\t\t\t\t}\n\t\t\t\tif e.Partial"
        )
        if code.count(match) != 1 or rust.count(marker) != 1:
            raise ValueError("review kernel refusal probe locations")
        fixture.write_text(
            code.replace(
                match,
                """if err != nil && err.Error() == "tuka-harness: denied" {
                    data, _ := json.Marshal(map[string]any{
                        "profile": kind, "requests": requests.Load(), "tools": executions.Load(), "receipts": len(order),
                    })
                    t.Logf("HARNESS_V1 denied %s", data)
                    return
                }
                """
                + match,
            )
        )
        clean = None
        for point, pattern, expected in (
            ("before", None, None),
            ("first request", "Action::Generate if self.calls == 1", (0, 0, 0)),
            ("dispatch", "Action::Dispatch { .. }", (1, 0, 0)),
            ("follow-up", "Action::Generate if self.calls == 2", (1, 2, 2)),
            ("restored", None, None),
        ):
            change = ""
            if pattern:
                change = (
                    f"let action = if matches!(action, {pattern}) "
                    "{ self.fail(Error::Denied) } else { action };\n"
                )
            engine.write_text(rust.replace(marker, change + marker))
            build["build_harness"](target)
            rows = oracle.run_tests(go, env, [host.WIRE])[host.WIRE]
            if (
                len(rows) != len(PROFILES)
                or {r["profile"] for _, r in rows} != PROFILES
            ):
                raise ValueError("incomplete wire profiles")
            if expected is None:
                if any(kind != "wire" for kind, _ in rows):
                    raise ValueError(f"{point} denied a normal turn")
                if clean is not None and clean != rows:
                    raise ValueError("rollback did not restore the wire requests")
                clean = rows
            else:
                for kind, row in rows:
                    if (
                        kind != "denied"
                        or (row["requests"], row["tools"], row["receipts"]) != expected
                    ):
                        raise ValueError(f"{point} did not stop {row['profile']}")
            print("PASS", point, len(rows), expected or "full round trip", flush=True)

        # Queue and transport tests can pass with an agent returning a
        # prebuilt final event. Require a real engine in each entry point.
        host.install_channel_tests(go, True)
        targets = {
            ("agentapp", "TestSideChatPluginInjectsBoundaryOnceAndKeepsPrefixStable"): {
                "generate",
                "finished",
            },
            ("api", "TestQuestionRecoveryOverHTTP"): {
                "generate",
                "dispatch",
                "waiting",
                "finished",
            },
            ("browseragent", "TestSubagentContextIsolationAndBrowserReuse"): {
                "generate",
                "dispatch",
                "finished",
            },
            ("computeragent", "TestComputerAgentSubagentEndToEnd"): {
                "generate",
                "dispatch",
                "finished",
            },
            ("codingagent", "TestNativeCodingDelegation"): {
                "generate",
                "dispatch",
                "finished",
            },
        }
        channel_tests = {key for checks in host.CHANNELS.values() for key in checks}
        targets.update(
            {key: {"generate", "dispatch", "finished"} for key in channel_tests}
        )
        engine.write_text(rust.replace(marker, ACTION_TRACE + marker))
        build["build_harness"](target)
        observed = oracle.run_tests(go, env, sorted(targets))
        for key, required in targets.items():
            counts = Counter(
                v
                for tag, v in observed.get(key, [])
                if tag == "engine" and v != "other"
            )
            if not required <= counts.keys() or (
                key in channel_tests
                and counts != {"generate": 2, "dispatch": 1, "finished": 1}
            ):
                raise ValueError(
                    f"missing or repeated Rust actions for {key[1]}: {counts}"
                )
            print("PASS", key[1], dict(counts), flush=True)


if __name__ == "__main__":
    main()
