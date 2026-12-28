"""Replay-driver and paired soak checks. All data is generated in this test."""

import json
import runpy
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from harness_parity import oracle, platforms

CLI = oracle.ROOT / "scripts/harness-replay.py"
REPLAY = runpy.run_path(str(CLI))


class ReplayTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name) / "isolated session #1.db"
        self.db = sqlite3.connect(self.path, isolation_level=None)
        self.addCleanup(self.db.close)
        self.db.executescript("""
            PRAGMA journal_mode=WAL;
            CREATE TABLE sessions(app_name, user_id, id, state);
            INSERT INTO sessions VALUES('app', 'private-user', 'private-session', '{}');
            CREATE TABLE events(id, app_name, user_id, session_id, invocation_id,
                author, partial, interrupted, error_code, error_message,
                long_running_tool_ids_json, content, timestamp, actions, usage_metadata);
        """)

    def append(self, event, author, part, second=0):
        content = {"role": author, "parts": [part]}
        self.db.execute(
            """INSERT INTO events VALUES(?, 'app', 'private-user', 'private-session',
                'private-run', ?, 0, 0, '', '', NULL, ?, ?, '{}', NULL)""",
            (
                event,
                "agent" if "functionResponse" in part else author,
                json.dumps(content),
                f"2026-01-01T00:00:{second:02d}.100Z",
            ),
        )

    def test_both_orders_share_the_read_only_snapshot(self):
        self.append("b", "user", {"text": "first"})
        self.append("a", "model", {"text": "second"})
        with REPLAY["snapshot"](self.path) as reader:
            with self.assertRaises(sqlite3.OperationalError):
                reader.execute("DELETE FROM sessions")
            (restored,) = REPLAY["records"](reader, "restored")
            self.append("c", "user", {"text": "after snapshot"}, 1)
            (appended,) = REPLAY["records"](reader, "appended")
        self.assertNotIn(b"private-", restored + appended)
        # Provider is session metadata, always on the first row of each stream.
        for raw, expected in (
            (restored, ["second", "first"]),
            (appended, ["first", "second"]),
        ):
            batch = json.loads(raw)
            self.assertEqual(
                [e["Content"]["parts"][0]["text"] for e in batch], expected
            )
            self.assertEqual([e.get("Provider") for e in batch], ["", None])
        self.assertEqual(
            self.db.execute("SELECT count(*) FROM events").fetchone(), (3,)
        )

    def test_matrix_uses_only_synthetic_tools_and_reports_counts(self):
        self.append("a", "user", {"text": "private-input"})
        self.append(
            "b",
            "model",
            {
                "functionCall": {
                    "name": "private_tool",
                    "id": "private-call",
                    "args": {"n": 9007199254740993},
                }
            },
            1,
        )
        self.append(
            "c",
            "user",
            {
                "functionResponse": {
                    "name": "private_tool",
                    "id": "private-call",
                    "response": {"result": "private-output"},
                }
            },
            2,
        )
        self.append("d", "model", {"text": "private-final"}, 3)
        result = subprocess.run(
            [sys.executable, CLI, "--db", self.path, "--matrix", "--require-complete"],
            check=False,
            capture_output=True,
            timeout=300,
        )
        self.assertNotIn(b"private-", result.stdout + result.stderr)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        summary = json.loads(result.stdout)
        self.assertEqual(summary["references"], list(oracle.REFERENCES))
        self.assertTrue(summary["matched"] and summary["calls_accounted_for"])
        self.assertEqual(set(summary["orders"]), {"restored", "appended"})
        self.assertTrue(summary["same_counts"])
        counts = summary["orders"]["restored"]
        self.assertEqual(
            (counts["Runnable"], counts["Steps"], counts["Executed"]), (1, 2, 1)
        )
        self.assertEqual(
            self.db.execute("SELECT count(*) FROM events").fetchone(), (4,)
        )

    def test_missing_receipt_rejects_strict_coverage(self):
        self.append("a", "user", {"text": "one"})
        self.append("b", "model", {"text": "done"}, 1)
        self.append("c", "user", {"text": "two"}, 2)
        self.append(
            "d",
            "model",
            {"functionCall": {"name": "private_tool", "id": "private-pending"}},
            3,
        )
        self.db.execute(
            "UPDATE events SET invocation_id='pending' WHERE id IN ('c','d')"
        )
        result = subprocess.run(
            [sys.executable, CLI, "--db", self.path, "--require-complete"],
            check=False,
            capture_output=True,
            timeout=300,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"Incomplete replay coverage", result.stderr)
        self.assertNotIn(b"private-", result.stdout + result.stderr)
        self.assertFalse(result.stdout)


class SoakTest(unittest.TestCase):
    def test_samples_and_shutdown_are_required_on_each_side(self):
        lines = [
            f"{role} {line}"
            for line in (
                "SAMPLE waves=1 calls=10 rss_kib=99 elapsed_ms=21",
                "SAMPLE waves=30 calls=242 rss_kib=120 elapsed_ms=290034",
                "SAMPLE waves=31 calls=250 rss_kib=105 elapsed_ms=300045",
                "PASS waves=31 turns=125 model_calls=250 encrypted, concurrent sessions, reconnect, isolation, lock, restart, shutdown",
            )
            for role in ("candidate", "reference")
        ]
        result = platforms.soak_summary(lines, 31)
        self.assertEqual(result["reference"]["rss_kib"]["max"], 120)
        for i in range(len(lines)):
            with self.assertRaises(ValueError):
                platforms.soak_summary(lines[:i] + lines[i + 1 :], 31)
            with self.assertRaises(ValueError):
                platforms.soak_summary(lines[:i] + [lines[i]] + lines[i:], 31)
        for field in ("calls=242", "rss_kib=120", "elapsed_ms=290034"):
            bad = lines.copy()
            bad[2] = bad[2].replace(field, field.split("=")[0] + "=0")
            with self.assertRaises(ValueError):
                platforms.soak_summary(bad, 31)
