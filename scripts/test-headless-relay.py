#!/usr/bin/env python3
"""Local, isolated Relay V3 interoperability fixture. --desktop additionally runs
live_relay on the native Desktop test host (on macmini use caffeinate -diu).
Runtime processes never inherit account, provider, proxy or daemon credentials.
"""

import argparse
import base64
import json
import os
import secrets
import socket
import subprocess as sp
import sys
import tempfile
import threading
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlencode, urlparse

ROOT = Path(__file__).resolve().parents[1]
NULL = sp.DEVNULL


class Failed(Exception):
    pass


def require(ok, phase):
    if not ok:
        raise Failed(phase)


def run(phase, argv, **kw):
    p = sp.run(argv, check=False, capture_output=True, timeout=kw.pop("timeout", 60), **kw)
    require(not p.returncode, phase)
    return p.stdout


def cargo(phase, cwd, args, target):
    raw = run(phase, ["cargo", *args, "--message-format=json-render-diagnostics"], cwd=cwd, timeout=1800)
    for line in raw.splitlines():
        item = json.loads(line)
        if item.get("executable") and item["target"]["name"] == target:
            return Path(item["executable"])
    raise Failed(phase + " (artifact missing)")


def wait(phase, predicate, process=None, timeout=20):
    until = time.monotonic() + timeout
    while time.monotonic() < until:
        if predicate():
            return
        require(process is None or process.poll() is None, phase + " (process exited)")
        time.sleep(0.075)
    raise Failed(phase + " (timeout)")


def child(stack, args, env):
    p = sp.Popen(args, stdin=NULL, stdout=NULL, stderr=NULL, env=env)

    def close():
        if p.poll() is None:
            p.terminate()
            try:
                p.wait(timeout=5)
            except sp.TimeoutExpired:
                p.kill()
                p.wait()

    stack.callback(close)
    return p


@contextmanager
def model():
    """A barrier-controlled Responses fixture; no provider secrets or network."""
    entered = {k: threading.Event() for k in ("a", "b")}
    release = {k: threading.Event() for k in entered}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            size = int(self.headers.get("Content-Length", 0))
            if self.path != "/v1/responses" or not 0 < size < (4 << 20):
                self.send_error(400)
                return
            req = json.loads(self.rfile.read(size))
            text = "fixture-title"
            if req.get("tools"):
                label = next(
                    (k for k in entered if "fixture-request-" + k in json.dumps(req["input"])), None
                )
                if not label:
                    self.send_error(400)
                    return
                entered[label].set()
                if not release[label].wait(45):
                    self.send_error(504)
                    return
                text = "fixture-answer-" + label
            body = json.dumps(
                {
                    "status": "completed",
                    "output": [
                        {
                            "type": "message",
                            "role": "assistant",
                            "content": [{"type": "output_text", "text": text}],
                        }
                    ],
                }
            ).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            try:
                self.wfile.write(body)
            except OSError:
                pass  # Revoked device A's upstream call was cancelled.

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/v1", entered, release
        finally:
            for gate in release.values():
                gate.set()
            server.shutdown()
            thread.join()


def fixture(tmp, desktop, android, emulator):
    suffix = ".exe" if os.name == "nt" else ""
    relay = tmp / ("relay" + suffix)
    probe = tmp / ("probe" + suffix)
    with ThreadPoolExecutor() as pool:
        builds = [
            pool.submit(
                run,
                "build " + exe.stem,
                ["go", "build", "-o", exe, src],
                cwd=ROOT / "relay",
                timeout=600,
            )
            for exe, src in [
                (relay, "./cmd/tuka-relay"),
                (probe, ROOT / "crates/tukad-rs/tests/fixtures/relay_client.go"),
            ]
        ]
        lib = pool.submit(
            cargo,
            "build Host",
            ROOT / "crates",
            ["test", "--locked", "-p", "tukad-rs", "--lib", "--no-run"],
            "tukad_rs",
        )
        cli = pool.submit(
            cargo,
            "build CLI",
            ROOT / "crates",
            ["build", "--locked", "-p", "tukad-rs", "--bin", "tukad"],
            "tukad",
        )
        if desktop:
            desk = pool.submit(
                cargo,
                "build Desktop",
                ROOT / "desktop",
                ["test", "--locked", "--offline", "--bin", "tuka", "--no-run"],
                "tuka",
            )
        for b in builds:
            b.result()
    lib, cli = lib.result(), cli.result()
    data = tmp / "data"
    data.mkdir(mode=0o700)
    cert, key = tmp / "relay.pem", tmp / "relay.key"
    # Use a separate CA and a non-CA TLS server leaf (webpki rejects CA-as-leaf).
    ca = tmp / "ca.pem"
    run(
        "generate CA",
        [
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=Tuka Test CA",
            "-keyout",
            tmp / "ca.key",
            "-out",
            ca,
            "-addext",
            "basicConstraints=critical,CA:TRUE",
        ],
    )
    run(
        "generate CSR",
        [
            "openssl",
            "req",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-subj",
            "/CN=localhost",
            "-keyout",
            key,
            "-out",
            tmp / "leaf.csr",
        ],
    )
    (tmp / "extensions").write_text(
        "subjectAltName=IP:127.0.0.1\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n"
    )
    run(
        "sign leaf",
        [
            "openssl",
            "x509",
            "-req",
            "-in",
            tmp / "leaf.csr",
            "-CA",
            ca,
            "-CAkey",
            tmp / "ca.key",
            "-CAcreateserial",
            "-days",
            "1",
            "-extfile",
            tmp / "extensions",
            "-out",
            cert,
        ],
    )
    env = {
        k: v
        for k, v in os.environ.items()
        if k.upper() in ("PATH", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT")
    }
    env.update(
        {
            k: str(tmp)
            for k in (
                "HOME",
                "USERPROFILE",
                "TMPDIR",
                "TEMP",
                "TMP",
                "APPDATA",
                "LOCALAPPDATA",
                "XDG_CONFIG_HOME",
            )
        }
    )
    env.update(
        TUKA_DATA_DIR=str(data),
        TUKA_TEST_HOST_DIR=str(data),
        TUKA_DAEMON_TOKEN=secrets.token_hex(32),
        TUKA_TEST_RELAY_CA=str(ca),
        TUKA_TEST_RELAY_MODE="headless",
        NO_PROXY="*",
        SHELL="/bin/sh",
    )
    http = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def cmd(*args, stdin=None):
        return run("local CLI: " + args[0], [cli, *args], input=stdin, env=env)

    def start_host(stack, host_env=env):
        p = child(stack, [lib, "--exact", "tunnel::live_relay_host", "--ignored"], host_env)
        directory = Path(host_env["TUKA_DATA_DIR"])
        discovery = (
            "relay-endpoint.json"
            if host_env["TUKA_TEST_RELAY_MODE"] == "headless"
            else "computer-endpoint.json"
        )
        wait("Host discovery", (directory / discovery).exists, p)
        return p

    def start_relay(stack, auth, addr=None):
        if not addr:
            with socket.socket() as sock:
                sock.bind(("127.0.0.1", 0))
                addr = "127.0.0.1:" + str(sock.getsockname()[1])
        r = child(
            stack,
            [relay],
            dict(
                env,
                TUKA_RELAY_LISTEN=addr,
                TUKA_RELAY_TLS_CERT_FILE=str(cert),
                TUKA_RELAY_TLS_KEY_FILE=str(key),
                TUKA_RELAY_TLS_SERVER_NAME="127.0.0.1",
                **auth,
            ),
        )

        def listening():
            try:
                with socket.create_connection(("127.0.0.1", int(addr.split(":")[1])), 0.1):
                    return True
            except OSError:
                return False

        wait("Relay startup", listening, r)
        return r, addr

    def connected():
        return json.loads(cmd("relay", "status"))["remote"]["tunnel"]["state"] == "connected"

    def pair(name):
        file = tmp / name
        file.write_bytes(cmd("pair", "--ttl", "1m"))
        (tmp / (name + ".nonce")).write_text(secrets.token_hex(32))
        return file

    def device(mode, file, label="Android"):
        # Probe diagnostics may only contain stage, API path and status, never body/URL.
        p = sp.run(
            [probe, mode, file],
            check=False,
            env=dict(env, TUKA_TEST_LABEL=label),
            stdout=NULL,
            stderr=sp.PIPE,
            timeout=60,
        )
        require(not p.returncode, "V3 " + mode + " (" + str(p.returncode) + ")")

    def live_client(target, link):
        raw = run(
            "Desktop live_relay: " + target,
            [desk.result(), "--exact", "relay_transport::tests::live_relay", "--ignored"],
            env=dict(
                env, TUKA_TEST_PAIR=str(link), TUKA_TEST_RELAY_MODE=target, TUKA_DAEMON_BIN=str(cli)
            ),
            timeout=120,
        )
        require(b"1 passed" in raw, "Desktop live_relay did not execute")
        print("PASS: Desktop client via Relay to " + target, flush=True)

    def direct(ep, path, method="GET", body=None, revision=None):
        scheme = "Bearer " if ep.get("mode") == "desktop" else "Tuka-Instance "
        headers = {"Authorization": scheme + ep["token"], "Content-Type": "application/json"}
        if revision:
            headers["If-Match"] = revision
        with http.open(
            urllib.request.Request(
                ep["url"] + "/api/chat/" + path,
                data=json.dumps(body).encode() if body else None,
                headers=headers,
                method=method,
            ),
            timeout=10,
        ) as r:
            return json.load(r)

    with ExitStack() as stack:
        model_url, entered, release = stack.enter_context(model())
        (data / "config.json").write_text(
            json.dumps(
                {
                    "thirdPartyResponses": [
                        {
                            "id": "responses-fixture",
                            "name": "fixture",
                            "baseUrl": model_url,
                            "apiKey": "synthetic",
                            "model": "fixture",
                        }
                    ]
                }
            )
        )
        h = start_host(stack)
        status = json.loads(cmd("relay", "status"))["remote"]
        pin = status["tunnel"]["instanceId"]
        require(status["state"] == "disabled" and len(pin) == 64, "fresh disabled defaults")
        r, addr = start_relay(stack, {"TUKA_RELAY_ALLOWED_IDS": pin})
        cmd("relay", "enable", "--url", "https://" + addr)
        wait("allowlisted registration", connected, h)
        # Register A; a new device nonce using the same link must be rejected.
        a = pair("a")
        device("probe", a, "Desktop")
        a_id = next(iter(json.loads(cmd("relay", "devices"))))
        replay = tmp / "replay"
        replay.write_bytes(a.read_bytes())
        (tmp / "replay.nonce").write_text(secrets.token_hex(32))
        device("denied", replay)
        b = pair("b")
        device("probe", b)
        print("PASS: whitelist registration, HTTP/2 device pairing and replay rejection", flush=True)
        if desktop:
            live_client("headless", pair("desktop"))
        if android:
            gradle = "gradlew.bat" if os.name == "nt" else "./gradlew"
            test = "com.arloor.tuka.core.agent.RelayTransportTest"
            task = "testProdDebugUnitTest"
            build_env = {k: v for k, v in os.environ.items() if k.upper() in {
                "PATH", "JAVA_HOME", "ANDROID_HOME", "ANDROID_SDK_ROOT", "GRADLE_USER_HOME",
                "HOME", "SYSTEMROOT", "WINDIR", "COMSPEC", "USERPROFILE", "TMPDIR", "TMP", "TEMP",
                "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "LANG", "LC_ALL",
            }}
            run(
                "Android liveRelay",
                [gradle, ":app:" + task, "--tests", test + ".liveRelay", "--rerun"],
                cwd=ROOT / "android", timeout=600,
                env=dict(build_env, TUKA_TEST_PAIR=str(pair("android")), TUKA_TEST_RELAY_CA=str(ca)),
            )
            report = ROOT / "android/app/build/test-results" / task / ("TEST-" + test + ".xml")
            require('name="liveRelay"' in report.read_text() and '<skipped' not in report.read_text(),
                    "Android liveRelay did not execute")
            print("PASS: Android JVM client via Relay to headless", flush=True)
        if emulator:
            require(emulator.startswith("emulator-"), "isolated emulator required")
            adb = ["adb", "-s", emulator]
            port = "tcp:" + addr.split(":")[1]
            run("adb reverse", [*adb, "reverse", "--no-rebind", port, port])
            try:
                output = run("Android instrumentation", [
                    *adb, "shell", "am", "instrument", "-w", "-e", "class",
                    "com.arloor.tuka.core.agent.RelayV3Test", "-e", "relayPort", port[4:],
                    "-e", "relayPin", pin, "-e", "relayCA", base64.b64encode(ca.read_bytes()).decode(),
                    "com.arloor.tuka.debug.test/androidx.test.runner.AndroidJUnitRunner",
                ])
                require(b"OK (1 test)" in output, "Android emulator handshake")
                print("PASS: Android emulator HTTP/2, AES-256-GCM and pin mismatch rejection", flush=True)
            finally:
                run("remove adb reverse", [*adb, "reverse", "--remove", port])
        primary = json.loads((data / "computer-endpoint.json").read_bytes())
        settings = direct(primary, "settings")["settings"]
        direct(
            primary,
            "settings",
            "PUT",
            {"remoteAccess": {"enabled": True, "addr": "127.0.0.1:0"}},
            settings["revision"],
        )
        q = parse_qs(urlparse(cmd("lan", "pair").decode().strip()).query)
        lan = {"url": q["url"][0], "token": q["token"][0]}
        streams = [child(stack, [probe, "stream", file], env) for file in (a, b)]
        for f, p in zip(("a", "b"), streams):
            wait("device " + f + " stream", (tmp / (f + ".ready")).exists, p)
        runs = {k: child(stack, [probe, "run-" + k, tmp / k], env) for k in ("a", "b")}
        for k, process in runs.items():
            wait("overlapping model call " + k, entered[k].is_set, process)
            wait("session marker " + k, (tmp / (k + ".session")).exists, process)
        sessions = {k: (tmp / (k + ".session")).read_text() for k in runs}
        require(sessions["a"] != sessions["b"], "session isolation")

        def active(k):
            return direct(primary, "sessions/" + sessions[k] + "/run-state")["active"] is not None

        require(active("a") and active("b"), "overlapping runs")
        cmd("relay", "revoke", a_id)
        wait("revoking A stops its active run", lambda: not active("a"), h)
        require(active("b"), "B was cancelled along with A")
        release["b"].set()
        for k, p in runs.items():
            require(p.wait(timeout=10) == 0, "run result and ordering " + k)
        release["a"].set()
        require(streams[0].wait(timeout=10) == 0, "A stream cancellation")
        device("denied", a)
        device("exercise", b)
        wait("B still receives settings invalidation", (tmp / "b.changed").exists, streams[1])
        require(not (tmp / "a.changed").exists(), "event ownership")
        require(
            direct(primary, "capabilities")["permissions"]["shareLan"] is False
            and direct(lan, "capabilities")["permissions"]["shareLan"] is True,
            "primary and LAN survived revoke",
        )
        print(
            "PASS: overlapping SSE, targeted revocation, settings conflict, media transfer and terminal V2",
            flush=True,
        )
        r.terminate()
        r.wait(timeout=10)
        wait("Relay unplugged", lambda: not connected(), h)
        r, _ = start_relay(stack, {"TUKA_RELAY_ALLOWED_IDS": pin}, addr)
        wait("automatic reconnect", connected, h)
        device("probe", b)
        token = secrets.token_hex(32)
        _, addr2 = start_relay(stack, {"TUKA_RELAY_ACCESS_TOKENS": "fixture=" + token})
        cmd(
            "relay",
            "enable",
            "--url",
            "https://" + addr2,
            "--access-token-stdin",
            stdin=(token + "\n").encode(),
        )
        wait("token registration", connected, h)
        # Only B's address changes. Keep the original pin, pair and device nonce.
        old_link = urlparse(b.read_text().strip())
        fields = parse_qs(old_link.query)
        old_base = urlparse(fields["url"][0])
        require(old_base.netloc == addr, "original relay address")
        fields["url"] = [old_base._replace(netloc=addr2).geturl()]
        b.write_text(old_link._replace(query=urlencode(fields, doseq=True)).geturl())
        device("restart", b)
        require(h.wait(timeout=20) == 0, "clean managed exit")
        require(not (data / "relay-endpoint.json").exists(), "control endpoint cleanup")
        h = start_host(stack)
        wait("registration after relaunch", connected, h)
        device("probe", b)
        current = json.loads((data / "computer-endpoint.json").read_bytes())
        require(
            current["instanceId"] == primary["instanceId"] and current["bootId"] != primary["bootId"],
            "restart identity",
        )
        cmd("lan", "rotate", "--yes")
        device("denied", b)
        require(not json.loads(cmd("relay", "devices")), "rotation cleared grants")
        cmd("relay", "disable")
        print(
            "PASS: reconnect, token registration, managed relaunch, grant persistence and LAN rotation",
            flush=True,
        )
        if desktop:
            # Desktop still uses its original local management API for `pair`,
            # even if a crashed headless process left a stale discovery file.
            profile = tmp / "desktop-data"
            profile.mkdir(mode=0o700)
            (profile / "relay-endpoint.json").write_text("{}")
            target_env = dict(
                env,
                TUKA_TEST_RELAY_MODE="desktop",
                TUKA_DATA_DIR=str(profile),
                TUKA_TEST_HOST_DIR=str(profile),
                TUKA_DAEMON_TOKEN=secrets.token_hex(32),
            )
            target = start_host(stack, target_env)
            ep = json.loads((profile / "computer-endpoint.json").read_bytes())
            tunnel = {"enabled": True, "relayUrl": "https://" + addr2, "accessToken": token}
            direct(ep, "settings", "PUT", {"remoteAccess": {"tunnel": tunnel}})
            wait(
                "Desktop registration",
                lambda: direct(ep, "remote/status")["remote"]["tunnel"]["state"] == "connected",
                target,
            )
            link = tmp / "desktop-target"
            link.write_bytes(run("Desktop CLI pair", [cli, "pair"], env=target_env))
            live_client("desktop", link)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--desktop",
        action="store_true",
        help="also run Desktop live_relay on the authorized native test host",
    )
    parser.add_argument("--android", action="store_true", help="run the Android OkHttp client on the JVM")
    parser.add_argument("--emulator", help="adb serial of an isolated emulator with the debug and test APKs installed")
    args = parser.parse_args()
    os.umask(0o077)
    try:
        with tempfile.TemporaryDirectory(prefix="tuka-live-relay-") as tmp:
            fixture(Path(tmp).resolve(), args.desktop, args.android, args.emulator)
    except Exception as e:  # noqa: BLE001 — redact all errors at the process boundary
        # Never print third-party exceptions which may include response data or argv.
        print("FAIL:", str(e) if isinstance(e, Failed) else type(e).__name__, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
