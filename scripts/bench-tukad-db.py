"""Measure offline migration on synthetic SQLite files. Never opens live data."""
import argparse
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time

p = argparse.ArgumentParser(description=__doc__)
p.add_argument("binary", type=Path)
p.add_argument("--mib", nargs="+", type=int, default=[100, 1024, 5120])
opts = p.parse_args()
for size in opts.mib:
    with tempfile.TemporaryDirectory(prefix="tuka-db-benchmark-") as folder:
        root = Path(folder)
        db = root / "sessions/tuka.db"
        db.parent.mkdir()
        conn = sqlite3.connect(db)
        with conn:
            conn.execute("CREATE TABLE events(id INTEGER PRIMARY KEY, content BLOB NOT NULL)")
            conn.executemany("INSERT INTO events VALUES (?,zeroblob(16384))",
                             ((i,) for i in range(size * 64)))
        conn.close()
        key = root / "key"
        cmd = [opts.binary.resolve(), "db"]
        subprocess.run([*cmd, "keygen", "--out", key], check=True)
        for action in ("encrypt", "decrypt"):
            old = db.stat().st_size
            start = time.monotonic()
            subprocess.run([*cmd, action, "--data-dir", root, "--db-key-file", key, "--json"],
                           check=True, stdout=subprocess.DEVNULL)
            elapsed = time.monotonic() - start
            print(f"{size} MiB payload {action}: {elapsed:.2f}s, {old / 2**20 / elapsed:.2f} MiB/s, "
                  f"{old} -> {db.stat().st_size} bytes", flush=True)
        with sqlite3.connect(db) as check:
            assert check.execute("SELECT count(*) FROM events").fetchone()[0] == size * 64
        check.close()
