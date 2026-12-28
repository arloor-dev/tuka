"""Offline forward and rollback checks. Test binaries never share a writer."""

import hashlib
import os
import shutil
import sqlite3
import subprocess
import time
from pathlib import Path

from . import oracle
from .host import KERNEL, SDK


def compile_drills(tree, reference):
    src = tree / "daemon"
    fixture = (Path(__file__).parent / "fixtures/storage_test.go").read_text()
    if reference:
        fixture = fixture.replace(KERNEL, SDK)
    (src / "internal/api/harness_storage_test.go").write_text(fixture)
    path = src / "internal/api/questions_restart_test.go"
    code = path.read_text()
    needle = 'tukaruntime.NewPersistentServices(ctx, filepath.Join(dir, "test.db"))'
    if code.count(needle) != 1:
        raise ValueError("review cross-process question fixture")
    path.write_text(code.replace(needle, "openDrillDB(t, ctx, dir)"))
    # Exercise the two sides of the actual question transaction, before a
    # confirmation can be emitted. Do not add process-kill hooks to tukad.
    path = src / "internal/hitl/store.go"
    code = path.read_text()
    needle = "return Record{PendingQuestion: q, Origin: origin, OriginalEvent: anchor, Phase: Collecting, Visible: early}, tx.Commit()"
    if code.count(needle) != 1:
        raise ValueError("review question creation boundary")
    path.write_text(
        code.replace("import (", 'import (\n "os"\n "path/filepath"', 1).replace(
            needle,
            """
    crash:=func(phase string) {
        if os.Getenv("TUKA_DRILL_QUESTION")!=phase{return}
        dir:=os.Getenv("TUKA_DRILL_ROOT")
        if err:=os.WriteFile(filepath.Join(dir,phase+".kill"),[]byte("1"),0600);err!=nil{panic(err)}
        p,err:=os.FindProcess(os.Getpid())
        if err!=nil{panic(err)}
        if err=p.Kill();err!=nil{panic(err)}
        select{}
    }
    crash("before")
    err=tx.Commit()
    if err==nil {crash("after")}
    return Record{PendingQuestion:q,Origin:origin,OriginalEvent:anchor,Phase:Collecting,Visible:early},err""",
        )
    )
    # Build in disposable git archives only. Stop after the actual journal
    # commit, or inject a failed write / corrupted temporary export.
    path = src / "internal/localdb/migrate.go"
    code = path.read_text()
    needle = "return store(journal(path), m)"
    if code.count(needle) != 1:
        raise ValueError("review migration boundary")
    path.write_text(
        code.replace(
            needle,
            """
    if err := store(journal(path), m); err != nil {return err}
    fault:=os.Getenv("TUKA_DRILL_FAULT")
    if fault==phase || ((fault=="disk" || fault=="corrupt") && phase=="checking") {
        if err:=os.WriteFile(filepath.Join(filepath.Dir(path),"fault.injected"),[]byte(phase),0600); err!=nil{return err}
        switch fault {
        case "disk": return syscall.ENOSPC
        case "corrupt": return os.Truncate(path+".migrating", 32)
        }
        process,err:=os.FindProcess(os.Getpid())
        if err!=nil{return err}
        if err=process.Kill(); err!=nil{return err}
        select{}
    }
    return nil""",
        ).replace('"os"', '"os"\n\t"syscall"', 1)
    )
    path = src / "internal/asynctask/recovery_test.go"
    code = path.read_text()
    needle = 'if !child {\n\t\tpath = filepath.Join(t.TempDir(), "crash.db")'
    opened = 'db, err := sql.Open("sqlite3", path+"?_journal_mode=WAL")'
    if code.count(needle) != 1 or code.count(opened) != 1:
        raise ValueError("review asynchronous crash fixture")
    path.write_text(
        code.replace(
            needle,
            'if !child && os.Getenv("TUKA_DRILL_VERIFY") != "" {path=os.Getenv("TUKA_DRILL_VERIFY")} else '
            + needle,
        )
        .replace(
            "import (",
            'import (\n\t"github.com/arloor/tuka/daemon/internal/localdb"',
            1,
        )
        .replace(
            opened,
            """creds,err:=localdb.ReadKeyFile(os.Getenv("TUKA_DRILL_KEY_FILE"))
        if err!=nil{t.Fatal(err)}
        defer clear(creds.Key)
        db,err:=localdb.Open(t.Context(),localdb.Options{Path:path, Key:creds.Key, WAL:true,Existing:!child})""",
        )
    )
    env = oracle.environment(tree)
    for pkg in ("api", "model/adkbridge", "asynctask"):
        out = tree / (Path(pkg).name + ".test" + (".exe" if os.name == "nt" else ""))
        subprocess.run(
            [
                "go",
                "test",
                "-gcflags=all=-N -l",
                "-c",
                "-o",
                str(out),
                "./internal/" + pkg,
            ],
            cwd=src,
            env=env,
            check=True,
        )


def invoke(tree, pkg, test, fields, expect=None):
    binary = tree / (pkg + ".test" + (".exe" if os.name == "nt" else ""))
    env = dict(oracle.environment(tree), **fields)
    proc = subprocess.run(
        [
            str(binary),
            "-test.v",
            "-test.run=^" + test + "$",
            "-test.count=1",
            "-test.timeout=45s",
        ],
        cwd=tree
        / "daemon"
        / "internal"
        / ("model/adkbridge" if pkg == "adkbridge" else pkg),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        timeout=55,
        check=False,
        text=True,
    )
    if isinstance(expect, int):
        if proc.returncode != expect:
            raise ValueError(
                f"unexpected crash status {proc.returncode}, expected {expect}"
            )
        return
    if expect:
        if proc.returncode == 0 or (expect != "kill" and expect not in proc.stdout):
            raise ValueError(f"{test} did not stop at {expect}")
        return
    if (
        proc.returncode
        or ("--- PASS: " + test + " (") not in proc.stdout
        or "--- SKIP" in proc.stdout
    ):
        # Only show diagnostic classes from these synthetic tests, never dump a DB or its key.
        failures = [
            line.split(".go:", 1)[-1][:135]
            for line in proc.stdout.splitlines()
            if ".go:" in line
        ]
        raise ValueError(f"{tree.name}/{test} failed: {failures[:2]}")


def read_events(path):
    db = sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)
    try:
        return db.execute("SELECT * FROM events ORDER BY rowid").fetchall()
    finally:
        db.close()


def check_increment(before, after, extra):
    if len(after) != len(before) + extra or before != after[: len(before)]:
        raise ValueError("missing or rewritten durable increment")


def compat(first, second, dir):
    dir.mkdir()
    path = dir / "history.db"
    prior = []
    for binary, mode, delta in (
        (first, "write", 12),
        (second, "verify_continue", 5),
        (first, "rollback", 4),
    ):
        invoke(
            binary,
            "adkbridge",
            "TestSQLiteBidirectionalFixture",
            {"TUKA_COMPAT_DB": str(path), "TUKA_COMPAT_MODE": mode},
        )
        current = read_events(path)
        check_increment(prior, current, delta)
        if mode == "rollback":
            try:
                check_increment(prior, current[:-1], delta)
            except ValueError:
                pass
            else:
                raise ValueError("lost event was accepted")
        prior = current
    print(
        "MATCH history",
        first.name,
        second.name,
        first.name,
        len(prior),
        "rows and full saved prefixes",
        flush=True,
    )


def facts(binary, root, key, n, expect=None):
    env = {
        "TUKA_DRILL_ROOT": str(root),
        "TUKA_DRILL_WRITE": str(n),
        "TUKA_DRILL_KEY_FILE": key,
    }
    invoke(binary, "api", "TestHarnessStorageFacts", env, expect)


def checkpoint(binary, root, key, phase):
    killed = phase in (
        "ask",
        "accept",
        "input",
        "result",
        "effect",
        "final",
        "claim",
        "cancel",
    )
    env = {
        "TUKA_DRILL_ROOT": str(root),
        "TUKA_DRILL_KEY_FILE": key,
        "TUKA_TEST_QUESTION_PHASE": phase,
        "TUKA_TEST_QUESTION_DIR": str(root),
    }
    invoke(
        binary,
        "api",
        "TestQuestionRecoveryProcessCrashes",
        env,
        "kill" if killed else None,
    )
    if killed and not (root / (phase + ".kill")).is_file():
        raise ValueError("process did not reach crash boundary: " + phase)


def crash_matrix(first, second, root, key, dir):
    for when in ("before", "after"):
        case = dir / ("question-" + when)
        shutil.copytree(root, case)
        fields = {"TUKA_DRILL_ROOT": str(case), "TUKA_DRILL_KEY_FILE": key}
        invoke(
            first,
            "api",
            "TestQuestionRecoveryProcessCrashes",
            {
                **fields,
                "TUKA_DRILL_QUESTION": when,
                "TUKA_TEST_QUESTION_PHASE": "ask",
                "TUKA_TEST_QUESTION_DIR": str(case),
            },
            "kill",
        )
        if not (case / (when + ".kill")).is_file():
            raise ValueError("question transaction boundary not reached")
        for binary in (second, first):
            invoke(
                binary,
                "api",
                "TestHarnessQuestionCommit",
                {**fields, "TUKA_DRILL_VERIFY": when},
            )
    for scenario in ("claim", "complete", "effect", "result", "final", "cancel"):
        case = dir / ("question-" + scenario)
        shutil.copytree(root, case)
        for binary, phase in (
            (first, "ask"),
            (second, "accept"),
            (first, scenario),
            (second, "verify-" + scenario),
        ):
            checkpoint(binary, case, key, phase)
    tasks = str(dir / "tasks.db")
    invoke(
        first,
        "asynctask",
        "TestAsyncCrashRecovery",
        {"TUKA_DRILL_KEY_FILE": key, "TUKA_TEST_ASYNC_CHILD_DB": tasks},
        79,
    )
    for binary in (second, first):
        invoke(
            binary,
            "asynctask",
            "TestAsyncCrashRecovery",
            {"TUKA_DRILL_KEY_FILE": key, "TUKA_DRILL_VERIFY": tasks},
        )
    print(
        "MATCH",
        first.name,
        "SQLCipher" if key else "plain",
        "2 question commit boundaries + 6 resume scenarios + 4 interrupted async states read twice",
        flush=True,
    )


def migration(first, second, db, key, dir):
    # Offline conversion is optional. Crash an encrypt or decrypt operation
    # on a separate copy. Never replace a database with its old snapshot.
    for stage in (
        "preparing",
        "exporting",
        "checking",
        "verified",
        "switching",
        "validating",
        "committed",
        "disk",
        "corrupt",
    ):
        copy = dir / ("convert-" + stage)
        shutil.copytree(db, copy)
        credential = key or str(dir / (stage + ".key"))
        fields = {
            "TUKA_DRILL_ROOT": str(copy),
            "TUKA_DRILL_KEY_FILE": credential,
            "TUKA_DRILL_ENCRYPT": "no" if key else "yes",
            "TUKA_DRILL_FAULT": stage,
        }
        invoke(
            second,
            "api",
            "TestHarnessStorageFault",
            fields,
            None if stage in ("disk", "corrupt") else "kill",
        )
        if (copy / "fault.injected").read_text() != (
            "checking" if stage in ("disk", "corrupt") else stage
        ):
            raise ValueError("wrong injection boundary")
        recovered = key if stage != "committed" else ("" if key else credential)
        for binary in (first, second):
            facts(binary, copy, recovered, 4)
    print(
        "MATCH",
        "decrypt" if key else "encrypt",
        second.name,
        "7 journal kills + ENOSPC + truncated export",
        flush=True,
    )


def inventory(root):
    # This fixture is small. Compare every byte, the path and the access mode
    # before allowing the new writer to open it. Never emit the manifest.
    files = {}
    for path in root.rglob("*"):
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            raise ValueError("unexpected backup entry")
        files[path.relative_to(root)] = (
            path.stat().st_mode,
            hashlib.sha256(path.read_bytes()).digest() if path.is_file() else None,
        )
    return files


def retain(first, second, dir, cipher):
    dir.mkdir()
    root = dir / "seed"
    root.mkdir()
    (root / ".synthetic").write_text("harness-v1")
    key = str(dir / "test.key") if cipher else ""
    start = time.perf_counter()
    facts(first, root, key, 1)
    ready = time.perf_counter()
    crash_matrix(first, second, root, key, dir)
    # All writers have exited. Copy the whole set, not just the main DB.
    stopped = time.perf_counter()
    db = dir / "copy"
    original = inventory(root)
    shutil.copytree(root, db)
    if not original or inventory(db) != original:
        raise ValueError("backup verification failed")
    saved = time.perf_counter()
    if cipher:
        if (db / "test.db").read_bytes().startswith(b"SQLite format 3"):
            raise ValueError("plaintext downgrade")
        facts(second, db, "", 2, "storage preflight denied")
        wrong = dir / "wrong.key"
        with wrong.open("xb") as f:
            os.chmod(wrong, 0o600)
            f.write(os.urandom(32).hex().encode())
        facts(second, db, str(wrong), 2, "storage preflight denied")
    facts(second, db, key, 2)
    switched = time.perf_counter()
    checkpoint(second, db, key, "ask")
    checkpoint(first, db, key, "accept")
    checkpoint(second, db, key, "input")
    checkpoint(first, db, key, "verify-input")
    resumed = time.perf_counter()
    # Restoring just the old snapshot must fail. Retry on the preserved copy.
    facts(first, root, key, 3, "drill_queue_loss")
    facts(first, db, key, 3)
    facts(second, db, key, 4)
    facts(first, db, key, 4)
    reverted = time.perf_counter()
    migration(first, second, db, key, dir)
    converted = time.perf_counter()
    changed = dir / "redirected"
    shutil.copytree(db, changed)
    invoke(
        second,
        "api",
        "TestHarnessStorageFault",
        {
            "TUKA_DRILL_ROOT": str(changed),
            "TUKA_DRILL_KEY_FILE": key,
            "TUKA_DRILL_FAULT": "destination",
        },
    )
    facts(first, changed, key, 4, "drill_delivery_loss")
    damaged = dir / "damaged"
    shutil.copytree(db, damaged)
    with (damaged / "outbox").open("ab") as f:
        f.write(b"3")
    facts(first, damaged, key, 4, "drill_duplicate_effect")
    shutil.copyfile(db / "outbox", damaged / "outbox")
    blob = next(p for p in (damaged / "media" / "blobs").rglob("*") if p.is_file())
    complete = inventory(damaged)
    blob.unlink()
    if inventory(damaged) == complete:
        raise ValueError("backup verification missed deleted media")
    facts(first, damaged, key, 4, "drill_media_loss")
    facts(second, db, key, 4)
    verified = time.perf_counter()
    print(
        "TIMINGS_MS",
        "SQLCipher" if cipher else "plain",
        first.name,
        second.name,
        f"seed={1000 * (ready - start):.1f}",
        f"crash={1000 * (stopped - ready):.1f}",
        f"backup={1000 * (saved - stopped):.1f}",
        f"switch={1000 * (switched - saved):.1f}",
        f"resume={1000 * (resumed - switched):.1f}",
        f"return={1000 * (reverted - resumed):.1f}",
        f"migration={1000 * (converted - reverted):.1f}",
        f"faults={1000 * (verified - converted):.1f}",
        flush=True,
    )
    print(
        "MATCH",
        "SQLCipher" if cipher else "plain",
        first.name,
        second.name,
        first.name,
        "3 turns / 3 queues / 3 tool effects / 3 blobs / 3 deliveries / 1 recovered question",
        flush=True,
    )


def roundtrip(tmp):
    a, b = tmp / "reference", tmp / "candidate"
    for tree in (a, b):
        compile_drills(tree, tree == a)
    for first, second in ((a, b), (b, a)):
        compat(first, second, tmp / ("history-" + first.name))
        for encrypted in (False, True):
            retain(
                first, second, tmp / ("drill-" + first.name + str(encrypted)), encrypted
            )
