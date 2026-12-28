#!/usr/bin/env python3
"""Prepare the pinned SQLite driver and build native, independently deployable tukad binaries."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
import zipfile

ROOT = Path(__file__).resolve().parents[1]
GO = ROOT / "daemon"
DRIVER = GO / "third_party/go-sqlite3"
CACHE = DRIVER / "native"
LOCK = Path(__file__).with_name("native-deps.lock.json")
DEPS = json.loads(LOCK.read_text())
TARGETS = {
    "darwin-arm64": ("", ""),
    "windows-amd64": ("x86_64-windows-gnu", "mingw64"),
    "linux-amd64": ("x86_64-linux-gnu.2.17", "linux-x86_64"),
    "linux-arm64": ("aarch64-linux-gnu.2.17", "linux-aarch64"),
}
JOBS = "-j" + str(min(8, os.cpu_count() or 2))


def output(*args, cwd=GO):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def run(*args, cwd=GO, env=None):
    subprocess.run(args, cwd=cwd, env=env, check=True)


def download(name):
    dep = DEPS[name]
    archive = CACHE / (name + ".tar.gz")
    if not archive.exists() or hashlib.sha256(archive.read_bytes()).hexdigest() != dep["sha256"]:
        with urllib.request.urlopen(dep["url"], timeout=120) as response:
            data = response.read()
        if hashlib.sha256(data).hexdigest() != dep["sha256"]:
            sys.exit(f"Invalid {name} archive digest")
        archive.write_bytes(data)
    return archive


def source(name, work):
    dst = CACHE / (name + "-" + DEPS[name]["version"])
    if not dst.is_dir():
        archive = download(name)
        with tempfile.TemporaryDirectory(dir=CACHE) as tmp:
            with tarfile.open(archive) as bundle:
                bundle.extractall(tmp, **({"filter": "data"} if hasattr(tarfile, "data_filter") else {}))
            (Path(tmp) / dst.name).rename(dst)
    if work != CACHE:
        return shutil.copytree(dst, work / dst.name, symlinks=True)
    return dst


def bindings(stamp):
    if (DRIVER / ".prepared").exists() and (DRIVER / ".prepared").read_text() == stamp and (DRIVER/"upstream_sqlite3.go").exists():
        return
    dep = DEPS["driver"]
    module = json.loads(output("go", "mod", "download", "-json",
                               "github.com/mattn/go-sqlite3@" + dep["version"], cwd=CACHE))
    if module["Sum"] != dep["sum"]:
        sys.exit("unexpected go-sqlite3 module checksum")
    src = Path(module["Dir"])
    for path in src.glob("*.go"):
        if path.name.endswith("_test.go") or path.name in ("sqlite3_load_extension.go", "sqlite3_libsqlite3.go", "static_mock.go"):
            continue
        code = path.read_text(encoding="utf8")
        if path.name == "sqlite3_load_extension_omit.go":
            code = code.replace("//go:build sqlite_omit_load_extension", "//go:build cgo")
        if path.name == "sqlite3.go":
            # This hook must precede even PRAGMA synchronous, unlike ConnectHook.
            for before, after in [
                ("type SQLiteDriver struct {", "type SQLiteDriver struct {\n\tCipherKey []byte"),
                ("// Create connection to SQLite", """if err := keyBeforeSQL(db, d.CipherKey); err != nil {
        C.sqlite3_close_v2(db)
        return nil, err
    }
    // Create connection to SQLite""")]:
                if code.count(before) != 1:
                    sys.exit("Review SQLCipher driver patch against new upstream")
                code = code.replace(before, after)
        (DRIVER / ("upstream_" + path.name)).write_text(code, encoding="utf8")
    (DRIVER / ".prepared").write_text(stamp)


def zig_archive(platform):
    version = DEPS["zig"]
    name = f"zig-{platform}-{version}"
    archive = CACHE / (name + (".zip" if platform.endswith("windows") else ".tar.xz"))
    digest = DEPS["zigArchives"][platform]
    if not archive.exists() or hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        url = f"https://ziglang.org/download/{version}/{archive.name}"
        with urllib.request.urlopen(url, timeout=180) as response:
            data = response.read()
        if hashlib.sha256(data).hexdigest() != digest:
            sys.exit("Zig checksum mismatch")
        archive.write_bytes(data)
    return archive, name


def windows_native(target, dest):
    # Windows hosts only use WSL for the Unix native build tools. Keep
    # configure, symlinks, and all compiler scratch files on Linux storage.
    linux_zig, name = zig_archive("x86_64-linux")
    work = output("wsl.exe", "-d", "Debian", "--exec", "mktemp", "-d").strip()
    if not re.fullmatch(r"/tmp/tmp[.][a-zA-Z0-9]+", work):
        sys.exit("Unexpected WSL build directory")
    wsl = ["wsl.exe", "-d", "Debian", "--cd", work, "--exec"]
    cache = output("wsl.exe", "-d", "Debian", "--exec", "wslpath", "-a", str(CACHE))
    try:
        run(*wsl, "tar", "-xf", cache + "/" + linux_zig.name)
        for lib in ["openssl", "sqlcipher"]:
            download(lib)
            run(*wsl, "tar", "-xf", f"{cache}/{lib}.tar.gz")
        run(*wsl, "cp", cache+"/../../../../scripts/build-tukad.py", cache+"/../../../../scripts/native-deps.lock.json", ".")
        run(*wsl, "python3", "build-tukad.py", "--wsl-native", target, name)
        for filename in ["sqlite3-binding.h", "sqlite3ext.h"]:
            run(*wsl, "cp", filename, cache+"/../"+filename)
        for filename in ["libcrypto.a","libsqlcipher.a"]:
            run(*wsl, "cp", target+"/"+filename, cache+"/"+target+"/"+filename)
        for lib in ["openssl","sqlcipher"]:
            run(*wsl, "cp", lib+"-"+DEPS[lib]["version"]+"/LICENSE.txt", cache+"/"+lib+"-LICENSE.txt")
    finally:
        run("wsl.exe", "-d", "Debian", "--exec", "python3", "-c",
            "import shutil,sys; shutil.rmtree(sys.argv[1])", work)


def licenses(target):
    files = [("mattn/go-sqlite3 "+DEPS["driver"]["version"], DRIVER/"LICENSE")]
    for lib in (["sqlcipher"] if target.startswith("darwin") else ["sqlcipher","openssl"]):
        path = CACHE / (lib+"-"+DEPS[lib]["version"]) / "LICENSE.txt"
        if os.name == "nt":
            path = CACHE / (lib+"-LICENSE.txt")
        files.append((lib+" "+DEPS[lib]["version"],path))
    (CACHE/target/"database-licenses.txt").write_text(
        "\n".join(title+"\n"+path.read_text(encoding="utf8") for title,path in files),encoding="utf8")


RUST_TARGETS = {
    "darwin-arm64": "aarch64-apple-darwin",
    "windows-amd64": "x86_64-pc-windows-gnu",
    "linux-amd64": "x86_64-unknown-linux-gnu",
    "linux-arm64": "aarch64-unknown-linux-gnu",
}


def build_harness(target):
    # The Go external linker (Zig for cross builds) consumes the staticlib
    # directly. No runtime dylib, extra service or Cargo at app startup.
    crate = ROOT / "crates/tuka-harness"
    triple = RUST_TARGETS[target]
    directory = crate / "target"
    if not shutil.which("cargo") or not shutil.which("rustc"):
        sys.exit("Building tukad requires Cargo and Rust with the 2024 edition")
    libdir = Path(output("rustc", "--print", "target-libdir", "--target", triple, cwd=crate))
    if not any(libdir.glob("libstd-*.rlib")):
        sys.exit(f"Missing Rust standard library for {triple}. Install it with rustup target add {triple}")
    run("cargo", "build", "--locked", "--release", "--target", triple,
        "--target-dir", directory, "-p", "tuka-harness-ffi", cwd=crate)
    archive = directory / triple / "release/libtuka_harness_ffi.a"
    # Go does not track changes to an external .a. Include its hash in a
    # generated package file so a Rust-only edit invalidates the Go cache.
    # The constant MUST be exported. An unused private constant changes
    # the compile action ID but leaves the linker's package content ID intact.
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    stamp = GO / "adkcontextcompact/native" / ("archive_" + target.replace("-", "_") + ".go")
    data = "// Code generated by scripts/build-tukad.py. DO NOT EDIT.\npackage native\n\nconst ArchiveSHA256 = \"" + digest + "\"\n"
    if not stamp.exists() or stamp.read_text() != data:
        with tempfile.TemporaryDirectory(dir=stamp.parent) as temp:
            tmp = Path(temp) / stamp.name
            tmp.write_text(data)
            tmp.replace(stamp)


def prepare(target):
    CACHE.mkdir(exist_ok=True)
    dest = CACHE / target
    dest.mkdir(exist_ok=True)
    triple, openssl_target = TARGETS[target]
    if triple:
        if os.name == "nt" and not shutil.which("zig"):
            archive, name = zig_archive("x86_64-windows")
            if not (CACHE/name/"zig.exe").exists():
                with zipfile.ZipFile(archive) as z:
                    z.extractall(CACHE)
            os.environ["PATH"] = str(CACHE/name)+os.pathsep+os.environ["PATH"]
        if output("zig", "version") != DEPS["zig"]:
            sys.exit("Please install Zig " + DEPS["zig"])
        cc = ["zig", "cc", "-target", triple]
        compiler = output("zig", "version")
    else:
        cc = ["clang", "-mmacosx-version-min=14.0"]
        compiler = output("clang", "--version")
    signature = hashlib.sha256(LOCK.read_bytes() + Path(__file__).read_bytes()).hexdigest()
    bindings(signature)
    stamp = signature + target + compiler
    marker = dest / "ready"
    if marker.exists() and marker.read_text() == stamp and (dest/"libsqlcipher.a").exists() and (DRIVER/"sqlite3-binding.h").exists() and (not triple or (dest/"libcrypto.a").exists()):
        return cc
    if os.name == "nt":
        windows_native(target, dest)
    elif any(c.isspace() for c in str(CACHE)):
        # SQLCipher's configure rejects spaces in the absolute source path.
        # Keep pinned downloads and licenses in the checkout. Only the Unix
        # configure/make commands need a whitespace-free working directory.
        with tempfile.TemporaryDirectory(prefix="tuka-native-", dir="/tmp") as tmp:
            work = Path(tmp)
            native(target, cc, work)
            for name in (["libsqlcipher.a", "libcrypto.a"] if triple else ["libsqlcipher.a"]):
                shutil.copyfile(work / target / name, dest / name)
    else:
        native(target, cc, CACHE)
    marker.write_text(stamp)
    return cc


def native(target, cc, work):
    triple, openssl_target = TARGETS[target]
    dest = work / target
    dest.mkdir(exist_ok=True)
    sql = source("sqlcipher", work)
    if not (sql/"sqlite3.c").exists():
        run("sh", "configure", "--with-tempstore=yes", cwd=sql)
        run("make", JOBS, "sqlite3.c", cwd=sql)
    for filename in ("sqlite3.h", "sqlite3ext.h"):
        shutil.copyfile(sql/filename, DRIVER/filename.replace("sqlite3.h","sqlite3-binding.h"))
    flags = ["-O2", "-DSQLITE_HAS_CODEC", "-DSQLITE_THREADSAFE=1", "-DSQLITE_TEMP_STORE=3",
             "-DSQLITE_EXTRA_INIT=sqlcipher_extra_init", "-DSQLITE_EXTRA_INIT_MUTEXED=sqlcipher_extra_init",
             "-DSQLITE_EXTRA_SHUTDOWN=sqlcipher_extra_shutdown", "-DSQLITE_ENABLE_FTS5",
             "-DSQLITE_ENABLE_RTREE", "-DSQLITE_ENABLE_COLUMN_METADATA", "-DSQLITE_OMIT_LOAD_EXTENSION"]
    if triple:
        ssl = source("openssl", work)
        env = dict(os.environ, CC=" ".join(cc), AR="zig ar", RANLIB="zig ranlib")
        run("perl", "../" + ssl.name + "/Configure", openssl_target, "no-shared", "no-module", "no-dso",
            "no-tests", "no-engine", "no-asm", "no-apps", "no-autoload-config", "no-capieng", "no-legacy",
            cwd=dest, env=env)
        run("make", JOBS, "build_generated", cwd=dest, env=env)
        run("make", JOBS, "libcrypto.a", cwd=dest, env=env)
        flags.extend(["-DSQLCIPHER_CRYPTO_OPENSSL", "-Iinclude", "-I../" + ssl.name + "/include"])
    else:
        flags.extend(["-DSQLCIPHER_CRYPTO_CC", "-Wno-deprecated-declarations"])
    run(*cc, *flags, "-c", "../"+sql.name+"/sqlite3.c", "-o", "sqlite3.o", cwd=dest)
    run(*(["zig", "ar"] if triple else ["ar"]), "rcs", "libsqlcipher.a", "sqlite3.o", cwd=dest)


def inspect_binary(path, target):
    if target.startswith("windows"):
        dlls = output("go", "run", ROOT / "scripts/tukad-pe-imports.go", path).splitlines()
        if not dlls or any(re.match(r"(libcrypto|libssl|libsqlcipher|sqlite3|libgcc|libwinpthread|libstdc\+\+|vcruntime)", dll, re.I) for dll in dlls):
            sys.exit("Unexpected Windows dependencies: " + str(dlls))
        print("Windows imports:", dlls)
    elif target.startswith("linux"):
        reader = shutil.which("readelf") or shutil.which("llvm-readelf") or next(iter(Path("/opt/homebrew/opt").glob("llvm*/bin/llvm-readelf")), None)
        if not reader:
            sys.exit("install readelf or llvm-readelf to verify Linux builds")
        info = output(reader, "-V", "-d", path)
        versions = [tuple(map(int, s.split("."))) for s in re.findall(r"GLIBC_([0-9.]+)", info)]
        if not versions or max(versions) > (2, 17) or re.search(r"NEEDED.*lib(ssl|crypto|sqlite|sqlcipher)", info):
            sys.exit("Unexpected ELF dependencies: " + info)
        print("Highest GLIBC symbol:", max(versions))
    else:
        libs = output("otool", "-L", path).splitlines()[1:]
        if not libs or any(not line.strip().startswith(("/usr/lib/", "/System/Library/")) for line in libs):
            sys.exit("Unexpected macOS dependencies: " + str(libs))


def main():
    argv = sys.argv[1:]
    if "--" in argv:
        split = argv.index("--")
        own_argv, extra = argv[:split], argv[split + 1:]
    else:
        own_argv, extra = argv, []
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("action", choices=["prepare", "build", "test"])
    p.add_argument("--target", choices=TARGETS, default=output("go","env","GOHOSTOS")+"-"+output("go","env","GOHOSTARCH"))
    p.add_argument("--output", type=Path)
    p.add_argument("--debug", action="store_true")
    if own_argv and own_argv[0] == "test" and not extra:
        args, extra = p.parse_known_args(own_argv)
    else:
        args = p.parse_args(own_argv)
    if args.action != "test" and extra:
        p.error("unexpected arguments: " + " ".join(extra))
    target = args.target
    if target not in TARGETS:
        p.error("unsupported target " + target)
    build_harness(target)
    cc = prepare(target)
    licenses(target)
    osname, arch = target.split("-")
    env = dict(os.environ, GOOS=osname, GOARCH=arch, CGO_ENABLED="1", CC=" ".join(cc))
    if osname == "linux":
        # Zig supplies the unwind runtime statically. Native GCC links its
        # equivalent automatically, with no system libunwind-dev requirement.
        env["CGO_LDFLAGS"] = env.get("CGO_LDFLAGS", "") + " -lunwind"
    if args.action == "test":
        run("go", "test", "-gcflags=all=-N -l", *(extra or ["./..."]), env=env)
    if args.action == "build":
        path = (args.output or CACHE/target/("tukad.exe" if osname=="windows" else "tukad")).resolve()
        flags = [] if args.debug else ["-trimpath", "-ldflags=-linkmode=external -s -w"]
        if osname == "windows" and not args.debug:
            flags[1] += " '-extldflags=-O2 -Wl,--strip-debug'"
        run("go", "build", *flags, "-o", path, "./cmd/tukad", env=env)
        inspect_binary(path, target)


if __name__ == "__main__":
    if len(sys.argv) == 4 and sys.argv[1] == "--wsl-native":
        CACHE = DRIVER = GO = Path.cwd()
        os.environ["PATH"] = str(CACHE / sys.argv[3]) + os.pathsep + os.environ["PATH"]
        native(sys.argv[2], ["zig","cc","-target",TARGETS[sys.argv[2]][0]], CACHE)
    else:
        main()
