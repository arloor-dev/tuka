#!/usr/bin/env python3
"""Offline, read-only differential replay. No raw traces or stable fingerprints."""

import argparse
import base64
import contextlib
import datetime as dt
import json
import os
import re
import sqlite3
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

from harness_parity import host, oracle


def compile_replayers(directory, revisions):
    oracle.prepare_local()
    env = oracle.environment(directory)
    candidate = oracle.ROOT / "daemon"
    sources = {}
    for revision in revisions:
        root = directory / ("src-" + revision)
        root.mkdir()
        src = oracle.snapshot(root, revision)
        for fixture in (
            "recorded_session_test.go",
            "recorded_wire_test.go",
            "recorded_chain_test.go",
        ):
            test = Path("internal/model/adkbridge") / fixture
            (src / test).write_text(host.reference_test((candidate / test).read_text()))
        sources[revision] = src
    sources["candidate"] = candidate
    for name, tree in sources.items():
        binary = directory / (name + (".exe" if os.name == "nt" else ""))
        subprocess.run(
            [
                "go",
                "test",
                "-gcflags=all=-N -l",
                "-c",
                "-o",
                str(binary),
                "./internal/model/adkbridge",
            ],
            cwd=tree,
            env=env,
            check=True,
        )
        yield binary


def timestamp_ns(value):
    # SQLite truncates fractional seconds to the precision it retained. Use
    # integers so equal endpoints (including excluded events) remain equal.
    whole, digits, zone = re.fullmatch(
        r"(\d{4}-\d\d-\d\d[ T]\d\d:\d\d:\d\d)(?:\.(\d{1,9}))?(Z|[+-]\d\d:\d\d)",
        value,
    ).groups()
    stamp = dt.datetime.fromisoformat(whole + zone.replace("Z", "+00:00"))
    seconds = stamp - dt.datetime.fromisoformat("1970-01-01T00:00:00+00:00")
    return (seconds.days * 86400 + seconds.seconds) * 10**9 + int(
        (digits or "0").ljust(9, "0")
    )


def relative_time(value, start):
    seconds, fraction = divmod(timestamp_ns(value) - start, 10**9)
    shifted = dt.datetime(2000, 1, 1) + dt.timedelta(seconds=seconds)
    return f"{shifted:%Y-%m-%dT%H:%M:%S}.{fraction:09d}Z"


def replay_flags(
    invocations,
    invocation,
    is_user,
    incomplete,
    long_running,
    timestamp,
    start,
    summary,
    usage,
):
    flags = {
        "Invocation": invocations.setdefault(invocation, len(invocations)),
        "User": bool(is_user),
        "Incomplete": bool(incomplete),
        "LongRunning": json.loads(long_running) if long_running else None,
        "Timestamp": relative_time(timestamp, start),
        "Usage": json.loads(usage) if usage else None,
    }
    if summary:
        source = json.loads(summary)
        # Only the saved summary is imported. All identities outside model
        # contents become local ordinals, including holes in the interval.
        flags["Checkpoint"] = {
            "startTimestamp": relative_time(source["startTimestamp"], start),
            "endTimestamp": relative_time(source["endTimestamp"], start),
            "compactedContent": source["compactedContent"],
            "excludedEvents": [
                {
                    "invocationId": f"previous-{invocations.setdefault(hole['invocationId'], len(invocations))}",
                    "timestamp": relative_time(hole["timestamp"], start),
                }
                for hole in (source.get("excludedEvents") or [])
            ],
        }
    return json.dumps(flags).encode()


@contextlib.contextmanager
def snapshot(path):
    # One read transaction for all replayers and both orders. Feed each session
    # separately. Do not expose database paths, real IDs, keys, or app metadata.
    with contextlib.closing(
        sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=3)
    ) as db:
        db.execute("PRAGMA query_only=ON")
        db.execute("PRAGMA temp_store=MEMORY")
        db.execute("BEGIN")
        yield db


def records(db, order):
    # The session service loads timestamp/id order. Also exercise the
    # insertion order of same-timestamp events as seen before restart.
    suffix = {"restored": "id", "appended": "rowid"}[order]
    rows = db.execute(
        """
        SELECT app_name, user_id, session_id, invocation_id, author='user',
            (partial OR interrupted OR coalesce(error_code,'')<>''
             OR coalesce(error_message,'')<>''), long_running_tool_ids_json, content,
            timestamp, json_extract(actions, '$.compaction'), usage_metadata
        FROM events
        ORDER BY app_name, user_id, session_id, timestamp,
    """
        + suffix
    )
    prev, batch, invocations = None, [], {}
    for (
        app,
        user,
        session,
        invocation,
        is_user,
        incomplete,
        long_running,
        content,
        timestamp,
        summary,
        usage,
    ) in rows:
        identity = (app, user, session)
        if prev != identity:
            if batch:
                yield b"[" + b",".join(batch) + b"]\n"
            prev, batch, invocations = identity, [], {}
            state = db.execute(
                "SELECT json_extract(state,'$.modelProvider') FROM sessions "
                "WHERE app_name=? AND user_id=? AND id=?",
                identity,
            ).fetchone()
            provider = (state[0] if state else None) or ""
            if provider not in (
                "",
                "openai",
                "deepseek",
                "opencode-go",
                "grok",
                "gemini",
            ):
                if isinstance(provider, str) and re.fullmatch(
                    r"responses-[0-9a-f]{32}", provider
                ):
                    provider = "third-party"
                else:
                    raise ValueError("unsupported saved provider type")
            try:
                start = timestamp_ns(timestamp)
            except (TypeError, ValueError, AttributeError, OverflowError):
                raise ValueError("unsupported event timestamp") from None
        # Preserve number precision and the original order of parts. No
        # Python object re-encoding of tool arguments or provider payloads.
        if isinstance(content, str):
            content = content.encode()
        try:
            flags = replay_flags(
                invocations,
                invocation,
                is_user,
                incomplete,
                long_running,
                timestamp,
                start,
                summary,
                usage,
            )
        except (KeyError, TypeError, ValueError, AttributeError, OverflowError):
            raise ValueError("malformed replay metadata") from None
        if not batch:
            flags = flags[:-1] + b',"Provider":' + json.dumps(provider).encode() + b"}"
        batch.append(flags[:-1] + b',"Content":' + (content or b"null") + b"}")
    if batch:
        yield b"[" + b",".join(batch) + b"]\n"


def collect(pipe, result):
    # Drain continuously. Never echo provider/tool diagnostics even on failure.
    for line in pipe:
        match = re.fullmatch(rb"HARNESS_REPLAY (\{.*\}) ([0-9a-f]{64})\s*", line)
        if match:
            result["result"] = match.groups()
        failure = re.search(
            rb"replay check failed at session (\d+), completed (\d+) \(([a-z_]+)\)",
            line,
        )
        if failure:
            result["failure"] = " ".join(v.decode() for v in failure.groups())


def run(db, tmp, binaries, order):
    env = {
        "HOME": str(tmp / "home"),
        "USERPROFILE": str(tmp / "home"),
        "TMPDIR": str(tmp),
        "TUKA_REPLAY_STDIN": "1",
        "GOTRACEBACK": "none",
    }
    if "SYSTEMROOT" in os.environ:
        env["SYSTEMROOT"] = os.environ["SYSTEMROOT"]
    children, threads, results = [], [], []
    try:
        salt = json.dumps(base64.b64encode(os.urandom(32)).decode()).encode() + b"\n"
        for binary in binaries:
            child = subprocess.Popen(
                [
                    str(binary),
                    "-test.run=^TestHarnessRecordedSessions$",
                    "-test.v",
                    "-test.timeout=30m",
                ],
                env=env,
                cwd=tmp,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
            )
            children.append(child)
            results.append({})
            thread = threading.Thread(
                target=collect, args=(child.stdout, results[-1]), daemon=True
            )
            threads.append(thread)
            thread.start()
            child.stdin.write(salt)
        try:
            for batch in records(db, order):
                for child in children:
                    child.stdin.write(batch)
            for child in children:
                child.stdin.write(b"[]\n")
                child.stdin.close()
        except BrokenPipeError:
            for child in children:
                if not child.stdin.closed:
                    with contextlib.suppress(BrokenPipeError):
                        child.stdin.close()
        codes = [child.wait() for child in children]
        for thread in threads:
            thread.join()
        if any(codes) or not all("result" in r for r in results):
            raise ValueError(
                "replayer failed (session ordinal / completed turns / stage): "
                + str([r.get("failure", "no result") for r in results])
            )
        if any(r["result"] != results[0]["result"] for r in results[1:]):
            raise ValueError("projection, request prefix or aggregate mismatch")
        counts = json.loads(results[0]["result"][0])
        if counts["Invocations"] != counts["Runnable"] + sum(
            counts["Excluded"].values()
        ):
            raise ValueError("unaccounted invocations")
        if (
            counts["WireRequests"] != counts["Sessions"]
            or sum(counts["WireProfiles"].values()) != counts["Sessions"]
            or counts["StateBindings"]
            + counts["LegacyBindings"]
            + counts["UnboundProbes"]
            != counts["Sessions"]
        ):
            raise ValueError("missing terminal wire projection")
        if counts["RestoredUsage"] > counts["UsageEvents"]:
            raise ValueError("duplicate usage records")
        if (
            counts["ContinuousSteps"]
            != counts["PrefixExtensions"] + counts["ContinuousSpans"]
            or counts["ContinuousTurns"] > counts["Runnable"]
            or counts["ContinuousSteps"] > counts["Steps"]
            or counts["ContinuousCalls"] > counts["Executed"]
            or not (
                counts["ContinuousFullSessions"]
                <= counts["ContinuousSessions"]
                <= counts["ContinuousSpans"]
            )
        ):
            raise ValueError("inconsistent continuous replay")
        missing = (
            counts["Calls"]
            - counts["Executed"]
            - counts["BoundaryCalls"]
            - counts["FragmentCalls"]
            - counts["Confirmations"]
        )
        if missing < 0 or counts["MatchedAnchors"] > counts["Confirmations"]:
            raise ValueError("duplicate replay accounting")
        if (
            counts["ResumedConfirmations"] + counts["CancelledConfirmations"]
            > counts["MatchedAnchors"]
        ):
            raise ValueError("unmatched confirmation")
        counts["UnexecutedNonControlCalls"] = missing
        counts["UnresolvedConfirmations"] = (
            counts["Confirmations"]
            - counts["ResumedConfirmations"]
            - counts["CancelledConfirmations"]
        )
        return counts
    finally:
        for child in children:
            if child.poll() is None:
                child.kill()
            child.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--db",
        required=True,
        type=Path,
        help="explicit local plaintext SQLite path (mode=ro)",
    )
    parser.add_argument("--reference", choices=oracle.REFERENCES)
    parser.add_argument("--order", choices=["restored", "appended"])
    parser.add_argument(
        "--matrix",
        action="store_true",
        help="compare both frozen versions under both orderings in one snapshot",
    )
    parser.add_argument(
        "--require-complete",
        action="store_true",
        help="also fail for any unaccounted call or unresolvable confirmation",
    )
    args = parser.parse_args()
    if args.matrix and (args.reference or args.order):
        parser.error("--matrix selects both references and both orders")
    revisions = oracle.REFERENCES if args.matrix else (args.reference or oracle.SHA,)
    orders = ("restored", "appended") if args.matrix else (args.order or "restored",)
    oracle.TARGET.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=oracle.TARGET) as directory:
        tmp = Path(directory).resolve()
        try:
            path = args.db.expanduser().resolve(strict=True)
            # Finish all compilation before acquiring the SQLite reader.
            binaries = list(compile_replayers(tmp, revisions))
            with snapshot(path) as db:
                runs = {order: run(db, tmp, binaries, order) for order in orders}
            complete = all(
                not c["UnexecutedNonControlCalls"] and not c["UnresolvedConfirmations"]
                for c in runs.values()
            )
            if args.require_complete and not complete:
                sys.exit(
                    "Incomplete replay coverage. No historical actions were retried."
                )
            if args.matrix:
                # Matching is per order. Ties can change projections across orders.
                result = {
                    "references": revisions,
                    "orders": runs,
                    "matched": True,
                    "same_counts": runs["restored"] == runs["appended"],
                    "calls_accounted_for": complete,
                }
            else:
                result = {
                    "reference": revisions[0],
                    "order": orders[0],
                    "matched": True,
                    "counts": runs[orders[0]],
                }
            print(json.dumps(result, indent=2, sort_keys=True))
        except (OSError, sqlite3.Error, subprocess.CalledProcessError) as e:
            sys.exit(
                "Cannot compile or open the read-only source (" + type(e).__name__ + ")"
            )
        except ValueError as e:
            sys.exit(str(e))


if __name__ == "__main__":
    main()
