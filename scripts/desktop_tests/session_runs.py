"""Real Rust sidecar and disposable queue fixture. Only the model runs in-process."""
import contextlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import select
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import uuid

ROOT = Path(__file__).resolve().parents[2]


class Model(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b'{"object":"list","data":[{"id":"gpt-5.4","reasoning_efforts":["high","low","medium"]}]}')

    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        prompt = ""
        for message in reversed(payload["input"]):
            if message.get("role") == "user":
                content = message["content"]
                prompt = content if isinstance(content, str) else content[-1].get("text", "")
                break
        title = not payload.get("tools")
        if title and payload.get("reasoning", {}).get("effort") != "low":
            self.send_error(400, "expected minimum advertised reasoning effort")
            return
        opening = next((s for s in ("native-title-first", "native-body-first") if prompt.endswith(s)), None)
        if title:
            prompt = ""  # Do not interpret auxiliary input as a chat fixture command.
        if prompt == "native-quota":
            self.send_response(429)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b'{"error":{"code":"insufficient_quota","message":"fixture"}}')
            return
        if prompt == "native-recover":
            time.sleep(1.5)  # Leave the active retry observable before it settles.
        if prompt in ("hold", "steer-hold"):
            select.select([self.connection], [], [], 600)
            return
        chunks = ["done"]
        if opening:
            if title == (opening == "native-body-first"):
                time.sleep(1.5)
            if title:
                chunks = ["标题先到" if opening == "native-title-first" else "标题后到"]
        elif prompt == "native fixture" and getattr(self.server, "async_client", False):
            if not any(m.get("call_id") == "native-task" and m.get("type") == "function_call_output"
                       for m in payload["input"]):
                command = ("Write-Output 'READY-native'; Start-Sleep 50" if os.name == "nt"
                           else "printf 'READY-native\\n'; sleep 50")
                call = dict(type="function_call", name="shell", call_id="native-task",
                            arguments=json.dumps(dict(command=command, background=True, timeout_seconds=60)))
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps(dict(status="completed", output=[call])).encode())
                return
        elif prompt in ("ask-pair", "ask-stop"):
            ids = ["ux-first", "ux-second"] if prompt == "ask-pair" else ["ux-stop"]
            replies = [m["call_id"] for m in payload["input"]
                       if m.get("type") == "function_call_output" and m.get("call_id") in ids]
            if not replies:
                calls = [dict(type="function_call", name="ask_user", call_id=key,
                              arguments=json.dumps(dict(questions=[dict(
                                  question=key + "?", options=[dict(label="A"), dict(label="B")])])))
                         for key in ids]
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps(dict(status="completed", output=calls)).encode())
                return
            chunks = ["answers:" + ",".join(replies)]
        elif prompt == "stream-fast":
            chunks = ["chunk-1 ", "chunk-2 ", "done"]
        elif "steer:" in prompt:
            chunks = ["steered:" + prompt.rsplit("steer:", 1)[1]]
        item = dict(id="msg_" + uuid.uuid4().hex, role="assistant", type="message", status="completed",
                    content=[dict(type="output_text", text="".join(chunks))])
        result = dict(id="r" + uuid.uuid4().hex, status="completed", output=[item])
        stream = payload.get("stream")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream" if stream else "application/json")
        self.end_headers()
        if not stream:
            self.wfile.write(json.dumps(result).encode())
            return

        def event(name, **fields):
            line = json.dumps(dict(type=name, **fields))
            self.wfile.write(f"event: {name}\ndata: {line}\n\n".encode())
            self.wfile.flush()

        for index, chunk in enumerate(chunks):
            if index:
                time.sleep(.06)  # Same cadence as the streaming fixture.
            event("response.output_text.delta", output_index=0, content_index=0, item_id=item["id"], delta=chunk)
        event("response.completed", response=result)


@contextlib.contextmanager
def daemon(binary, root, token):
    env = {k: v for k, v in os.environ.items() if k.upper() in ("SYSTEMROOT", "WINDIR", "COMSPEC")}
    env.update(HOME=str(root), PATH=os.defpath, TMPDIR=str(root), TMP=str(root), TEMP=str(root),
               USERPROFILE=str(root), APPDATA=str(root), LOCALAPPDATA=str(root),
               TUKA_BROWSER_RELAY_ADDR="127.0.0.1:0")
    args = [binary, "--headless", "--watch-stdin", "--token-stdin", "--data-dir", root / "data",
            "--addr", "127.0.0.1:0"]
    with subprocess.Popen(args, cwd=root, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        try:
            proc.stdin.write((token + "\n").encode())
            proc.stdin.flush()
            ready = json.loads(proc.stdout.readline())
            if not ready["ready"] or not ready["addr"].startswith("127.0.0.1:"):
                raise RuntimeError("session fixture failed to bind loopback")
            yield int(ready["addr"].split(":")[-1])
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
            if proc.returncode:
                raise RuntimeError("session fixture failed to shut down")


@contextlib.contextmanager
def fixture(seed=True, async_client=False):
    binary = ROOT / "crates/target/debug" / ("tukad.exe" if os.name == "nt" else "tukad")
    subprocess.run([sys.executable, ROOT / "scripts/build-tukad.py", "build", "--debug", "--output", binary],
                   cwd=ROOT, check=True)
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
        root = Path(tmp).resolve()
        model.async_client = async_client
        token = secrets.token_hex(32)
        (root / "work").mkdir()
        data = root / "data"
        data.mkdir()
        config = dict(defaultModel="openai", workspaceDir=str(root / "work"),
                      openai=dict(model="gpt-5.4", apiKey="fixture",
                                  baseUrl=f"http://127.0.0.1:{model.server_port}/v1"))
        (data / "config.json").write_text(json.dumps(config))
        # Bootstrap the product schema, then leave a synthetic pre-create receipt
        # exactly at the crash boundary used by the two existing native clients.
        with daemon(binary, root, token):
            pass
        now = int(time.time() * 1000)
        sid, item = "waiting", str(uuid.uuid4())
        with contextlib.closing(sqlite3.connect(data / "sessions/tuka.db")) as db, db:
            db.execute("""INSERT INTO sessions VALUES ('tuka','local','chat','{"title":"fixture"}',
                           datetime('now'),datetime('now'))""")
            if async_client:
                db.execute("""INSERT INTO sessions VALUES ('tuka','local','async-ui','{"title":"async"}',
                               datetime('now'),datetime('now'))""")
            db.execute("""INSERT INTO tuka_run_sessions(app,user,sid,revision,position,updated)
                          VALUES ('tuka','local',?,1,1,?)""", (sid, now))
            db.execute("""INSERT INTO tuka_run_items(app,user,sid,item,position,state,payload,origin,
                          authority,is_new,media_bytes,queued_at)
                          VALUES ('tuka','local',?,?,1,'queued',?,'client','local',1,0,?)""",
                       (sid, item, b'{"message":"recover me"}', now))
            db.execute("""INSERT INTO tuka_run_operations VALUES
                          ('tuka','local','client','before-create',?,?,?,'','accepted',?)""",
                       ("4" * 64, sid, item, now))
        threading.Thread(target=model.serve_forever, daemon=True).start()
        try:
            with daemon(binary, root, token) as port:
                if seed:
                    for text in ("hold", "queued"):
                        with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=10)) as conn:
                            body = dict(operationId=text, issuedAt=int(time.time() * 1000),
                                        sessionId="chat", historyEpoch=0, message=text)
                            conn.request("POST", "/api/chat/submissions", json.dumps(body),
                                         {"Authorization": "Bearer " + token, "Content-Type": "application/json"})
                            if conn.getresponse().status != 202:
                                raise RuntimeError("session seed rejected")
                path = root / "handoff"
                with path.open("x") as file:
                    path.chmod(0o600)
                    json.dump(dict(port=port, token=token), file)
                yield path
        finally:
            model.shutdown()


@contextlib.contextmanager
def tunnel(host, folder, ssh, cases):
    if not {'session-runs', 'async-client'}.intersection(cases):
        yield []
        return
    shared = os.environ.get('TUKA_RUN_HANDOFF')
    with (contextlib.nullcontext(Path(shared)) if shared else
          fixture(seed='session-runs' in cases, async_client='async-client' in cases)) as path:
        if host is None:
            shutil.copy(path, folder / 'handoff')
            try:
                yield []
            finally:
                (folder / 'handoff').unlink(missing_ok=True)
            return
        data = json.loads(path.read_text())
        port = int(data['port'])
        remote_port = port
        with tempfile.TemporaryDirectory() as tmp:
            if host == 'windows':
                # The controller's ephemeral port can fall inside a Windows
                # excluded range. Ask the test host for a local loopback port
                # and change only the desktop copy, never Android's handoff.
                command = ('$s = [Net.Sockets.TcpListener]::new([ipaddress]::Loopback, 0); '
                           '$s.Start(); try { $s.LocalEndpoint.Port } finally { $s.Stop() }')
                remote_port = int(subprocess.check_output(['ssh', *ssh, host, command], timeout=20))
                path = Path(tmp) / 'handoff'
                path.write_text(json.dumps(dict(data, port=remote_port)))
                path.chmod(0o600)
            subprocess.run(['scp', *ssh, '-q', str(path), host + ':' + folder + '/handoff'], check=True, timeout=30)
        if host == 'macmini' and (Path.home() / folder / 'handoff').is_file():
            yield []
            return
        yield ['-oExitOnForwardFailure=yes', '-R', f'127.0.0.1:{remote_port}:127.0.0.1:{port}']
