#!/usr/bin/env python3
"""Build the Rust service for Desktop or headless use. Tests take cargo test args after --."""
import argparse
import base64
import hashlib
import http.client
import json
import mmap
import os
from pathlib import Path
import re
import runpy
import secrets
import threading
import shutil
import subprocess
import sys
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
CRATES = ROOT / "crates"
TARGETS = {
    "darwin-arm64": "aarch64-apple-darwin",
    "darwin-amd64": "x86_64-apple-darwin",
    "windows-amd64": "x86_64-pc-windows-msvc",
    "linux-amd64": "x86_64-unknown-linux-gnu",
    "linux-arm64": "aarch64-unknown-linux-gnu",
}


def windows_perl():
    """Vendored OpenSSL's VC-WIN64A build needs native Perl, not Git's MSYS Perl."""
    if os.environ.get("OPENSSL_SRC_PERL") or os.environ.get("PERL"):
        return
    perl = shutil.which("perl")
    if perl and subprocess.run(
        [perl, "-MLocale::Maketext::Simple", "-e", 'exit($^O eq "MSWin32" ? 0 : 1)'],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    ).returncode == 0:
        return
    # Only extract Perl into the build cache. Never add the archive's
    # C compiler or other tools to PATH, and never install it system-wide.
    cache = CRATES / "target" / "strawberry-5.40.5.1"
    exe = cache / "perl/bin/perl.exe"
    if not exe.is_file():
        if os.getenv("CARGO_NET_OFFLINE") == "true":
            sys.exit("Offline Windows build needs native Perl. Set OPENSSL_SRC_PERL or run prepare online.")
        url = ("https://github.com/StrawberryPerl/Perl-Dist-Strawberry/releases/download/"
               "SP_54051_64bit/strawberry-perl-5.40.5.1-64bit-portable.zip")
        digest = "6619fe7eeef921ccddb4aac3972fb602a0c690a3074205b863ade998d7bc79a6"
        cache.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=cache.parent) as stage:
            archive = Path(stage) / "perl.zip"
            subprocess.run(["curl.exe", "-fsSL", "--retry", "2", url, "-o", archive], check=True)
            checksum = hashlib.sha256()
            with archive.open("rb") as f:
                for chunk in iter(lambda: f.read(1 << 20), b""):
                    checksum.update(chunk)
            if checksum.hexdigest() != digest:
                sys.exit("Strawberry Perl archive checksum mismatch")
            with zipfile.ZipFile(archive) as z:
                z.extractall(stage, (n for n in z.namelist() if n.startswith("perl/")))
            cache.mkdir(exist_ok=True)
            if not exe.is_file():
                os.rename(Path(stage) / "perl", cache / "perl")
    os.environ["OPENSSL_SRC_PERL"] = str(exe)


def output(*args):
    return subprocess.check_output(args, cwd=CRATES, text=True, encoding="utf-8").strip()


def licenses(triple, destination):
    metadata = json.loads(output("cargo", "metadata", "--locked", "--format-version", "1",
                                 "--filter-platform", triple))
    files = {"libsqlite3-sys": ["LICENSE", "sqlcipher/LICENSE"], "rusqlite": ["LICENSE"]}
    if "apple" not in triple:
        files.update({"openssl-src": ["LICENSE-MIT", "openssl/LICENSE.txt"], "openssl-sys": ["LICENSE-MIT"]})
    texts = []
    for package in metadata["packages"]:
        name = package["name"]
        if name not in files:
            continue
        for filename in files.pop(name):
            text = Path(package["manifest_path"]).parent.joinpath(filename).read_text(encoding="utf-8")
            texts.append(f"{name} {package['version']} / {filename}\n{text.rstrip()}\n")
    if files:
        sys.exit("Missing database licenses: " + ", ".join(files))
    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_text("\n".join(texts), encoding="utf-8")


def inspect_binary(path, triple, portable):
    if "windows" in triple:
        imports = runpy.run_path(str(ROOT / "scripts/bundle-msvc-runtime.py"))["imports"]
        with path.open("rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as pe:
            dlls = list(imports(pe))
        if not dlls or any(re.match(r"(libcrypto|libssl|libsqlcipher|sqlite3|libgcc|libwinpthread|libstdc\+\+)", dll) for dll in dlls):
            sys.exit("Unexpected Windows dependencies: " + str(dlls))
    elif "linux" in triple:
        reader = shutil.which("readelf") or shutil.which("llvm-readelf") or next(iter(Path("/opt/homebrew/opt").glob("llvm*/bin/llvm-readelf")), None)
        if not reader:
            sys.exit("install readelf or llvm-readelf to verify Linux builds")
        info = output(reader, "-V", "-d", path)
        versions = [tuple(map(int, s.split("."))) for s in re.findall(r"GLIBC_([0-9.]+)", info)]
        if not versions or portable and max(versions) > (2, 17) or re.search(r"NEEDED.*lib(ssl|crypto|sqlite|sqlcipher)", info):
            sys.exit("Unexpected ELF dependencies: " + info)
        print("Highest GLIBC symbol:", max(versions))
    else:
        libs = output("otool", "-L", path).splitlines()[1:]
        if not libs or any(not line.strip().startswith(("/usr/lib/", "/System/Library/")) for line in libs):
            sys.exit("Unexpected macOS dependencies: " + str(libs))


def build(triple, debug, portable):
    cmd = ["cargo", "zigbuild" if portable else "build", "--locked", "-p", "tukad-rs",
           "--bin", "tukad", "--message-format=json-render-diagnostics"]
    if portable:
        cmd.extend(["--target", triple + ".2.17"])
    if not debug:
        cmd.append("--release")
    artifact = None
    with subprocess.Popen(cmd, cwd=CRATES, text=True, encoding="utf-8", stdout=subprocess.PIPE) as process:
        for line in process.stdout:
            if not line.startswith("{"):
                print(line, end="")
                continue
            message = json.loads(line)
            if (message.get("reason") == "compiler-artifact" and message["target"]["name"] == "tukad"
                    and message.get("executable")):
                artifact = Path(message["executable"])
        if process.wait():
            sys.exit(process.returncode)
    if not artifact or not artifact.is_file():
        sys.exit("Cargo did not produce tukad")
    return artifact


def verify(exe):
    """Exercise the packaged sidecar's native database, handshake, CLI and EOF exit."""
    exe = exe.resolve(strict=True)
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        data = root / "profile"
        env = {k: v for k, v in os.environ.items() if k.upper() in ("SYSTEMROOT", "WINDIR", "COMSPEC")}
        env.update(HOME=temp, USERPROFILE=temp, APPDATA=temp, LOCALAPPDATA=temp, TMPDIR=temp, TEMP=temp, TMP=temp,
                   PATH=os.defpath, TUKA_BROWSER_RELAY_ADDR="127.0.0.1:0")
        token = secrets.token_hex(32)
        key = {"version": 1, "mode": "encrypted", "databaseId": secrets.token_hex(16),
               "keyProvider": "external", "key": base64.b64encode(os.urandom(32)).decode("ascii")}
        with subprocess.Popen([exe, "--addr", "127.0.0.1:0", "--data-dir", data, "--token-stdin",
                               "--db-key-stdin", "--watch-stdin"], cwd=temp, env=env,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE) as server:
            watchdog = threading.Timer(45, server.kill)
            watchdog.start()
            try:
                server.stdin.write((token + "\n" + json.dumps(key) + "\n").encode())
                server.stdin.flush()
                ready = json.loads(server.stdout.readline())
                if not ready["ready"] or ready["pid"] != server.pid or not ready["addr"].startswith("127.0.0.1:"):
                    sys.exit("Bad bundled daemon handshake")
                conn = http.client.HTTPConnection(ready["addr"], timeout=10)
                try:
                    conn.request("GET", "/api/chat/capabilities", headers={"Authorization": "Bearer " + token})
                    result = conn.getresponse()
                    capabilities = json.load(result)
                    if result.status != 200 or capabilities["mode"] != "desktop" or capabilities["bootId"] != ready["bootId"]:
                        sys.exit("Bad bundled daemon identity")
                finally:
                    conn.close()
                subprocess.run([exe, "computer-use", "status", "--data-dir", data], env=env, cwd=temp,
                               check=True, stdout=subprocess.DEVNULL, timeout=10)
            finally:
                server.stdin.close()
                server.wait()
                watchdog.cancel()
            if server.returncode or (data / "computer-endpoint.json").exists():
                sys.exit("Bundled daemon did not shut down cleanly")
        with (data / "sessions/tuka.db").open("rb") as db:
            head = db.read(16)
            if len(head) != 16 or head == b"SQLite format 3\0":
                sys.exit("Bundled database not encrypted")
        print("Verified bundled tukad", exe)


def main():
    argv = sys.argv[1:]
    extra = []
    if "--" in argv:
        split = argv.index("--")
        argv, extra = argv[:split], argv[split + 1:]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["prepare", "build", "test", "verify"])
    parser.add_argument("--target", choices=TARGETS)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--licenses", type=Path)
    parser.add_argument("--debug", action="store_true")
    args = parser.parse_args(argv)
    if args.action == "verify":
        if not args.output:
            parser.error("verify requires --output <packaged tukad>")
        verify(args.output)
        return
    host = re.search(r"(?m)^host: (\S+)", output("rustc", "-vV")).group(1)
    triple = TARGETS[args.target] if args.target else host
    if args.action != "test" and extra:
        parser.error("only test accepts additional cargo arguments")
    if host == triple == TARGETS["windows-amd64"]:
        windows_perl()
    if args.action == "prepare":
        subprocess.run(["cargo", "fetch", "--locked", "--target", triple], cwd=CRATES, check=True)
        return
    if args.action == "test":
        if host != triple:
            parser.error("run tests on the target host")
        subprocess.run(["cargo", "test", "--locked", *(extra or ["--workspace"])], cwd=CRATES, check=True)
        return
    portable = "linux" in triple and (not args.debug or host != triple)
    if host != triple and not portable:
        parser.error("macOS and Windows bundles require their native Rust host")
    artifact = build(triple, args.debug, portable)
    inspect_binary(artifact, triple, portable)
    if triple == host:
        short = output(artifact, "-V")
        long = output(artifact, "--version")
        if not short.startswith("tukad ") or not long.startswith(short + "\n") or f"target {triple}" not in long:
            sys.exit("Unexpected tukad version output")
        print(long)
    if args.licenses:
        licenses(triple, args.licenses)
    path = args.output or artifact
    if path.resolve() != artifact.resolve():
        path.parent.mkdir(parents=True, exist_ok=True)
        # On Windows Python's private temp directories can be owned only
        # by Administrators. Rename preserves that ACL, preventing a normal
        # Desktop process from executing a build made by an elevated shell.
        # Stage beside the destination so the new file inherits its directory ACL.
        fd, filename = tempfile.mkstemp(prefix=".tukad-", dir=path.parent)
        staged = Path(filename)
        try:
            with os.fdopen(fd, "wb") as dst, artifact.open("rb") as src:
                shutil.copyfileobj(src, dst, 1 << 20)
            shutil.copystat(artifact, staged)
            os.replace(staged, path)
        finally:
            staged.unlink(missing_ok=True)
    print(path)


if __name__ == "__main__":
    main()
