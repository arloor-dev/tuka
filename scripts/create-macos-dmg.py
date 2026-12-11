#!/usr/bin/env python3
"""Create a polished macOS DMG installer with a Retina background image and
programmatically generated .DS_Store layout (no Finder GUI / Apple Events needed).
"""

import argparse
import os
import plistlib
import shutil
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

WINDOW_WIDTH = 660
WINDOW_HEIGHT = 420
TITLEBAR_HEIGHT = 28
WINDOW_ORIGIN_X = 220
WINDOW_ORIGIN_Y = 140

ICON_SIZE = 112.0
TEXT_SIZE = 13.0
APP_ICON_POS = (185, 102)
APPS_ICON_POS = (475, 102)

MAC_EPOCH_DELTA = 2082844800  # seconds between 1904-01-01 and 1970-01-01


def run(cmd, *, capture=False, check=True):
    return subprocess.run(
        cmd,
        check=check,
        stdout=subprocess.PIPE if capture else None,
        stderr=subprocess.PIPE if capture else None,
    )


def unix_to_mac_seconds(ts: float) -> int:
    val = int(ts) + MAC_EPOCH_DELTA
    return max(0, min(0xFFFFFFFF, val))


def encode_pascal(data: bytes, max_len: int) -> bytes:
    trimmed = data[:max_len]
    return bytes([len(trimmed)]) + trimmed + b"\x00" * (max_len - len(trimmed))


def build_alias_v2(mount_point: Path, target_rel: str, vol_name: str) -> bytes:
    """Build a standard Carbon Alias v2 record pointing to `mount_point / target_rel`."""
    target_path = mount_point / target_rel
    parent_path = target_path.parent
    st_file = os.stat(target_path)
    st_parent = os.stat(parent_path)
    st_vol = os.stat(mount_point)

    vol_created = unix_to_mac_seconds(getattr(st_vol, "st_birthtime", st_vol.st_mtime))
    file_created = unix_to_mac_seconds(getattr(st_file, "st_birthtime", st_file.st_mtime))

    vol_ascii = vol_name.encode("mac_roman", errors="replace")
    file_name = target_path.name
    file_ascii = file_name.encode("mac_roman", errors="replace")
    parent_name = parent_path.name.encode("mac_roman", errors="replace")

    vol_utf16 = vol_name.encode("utf-16-be")
    file_utf16 = file_name.encode("utf-16-be")

    # Carbon path uses ':' separator, prefixed with volume name.
    carbon_rel = target_rel.replace("/", ":")
    carbon_path = f"{vol_name}:{carbon_rel}".encode("mac_roman", errors="replace")
    posix_rel = ("/" + target_rel.lstrip("/")).encode("utf-8")
    posix_vol = str(mount_point).encode("utf-8")

    def tag(tag_id: int, payload: bytes) -> bytes:
        pad = b"\x00" if (len(payload) % 2) else b""
        return struct.pack(">hH", tag_id, len(payload)) + payload + pad

    tags = bytearray()
    # Tag 0: parent directory name
    tags += tag(0, parent_name)
    # Tag 1: directory IDs from parent up to root (excluding root)
    tags += tag(1, struct.pack(">I", st_parent.st_ino & 0xFFFFFFFF))
    # Tag 2: absolute Carbon path
    tags += tag(2, carbon_path)
    # Tag 14: UTF-16BE filename (uint16 char count + UTF-16BE bytes)
    tags += tag(14, struct.pack(">H", len(file_name)) + file_utf16)
    # Tag 15: UTF-16BE volume name (uint16 char count + UTF-16BE bytes)
    tags += tag(15, struct.pack(">H", len(vol_name)) + vol_utf16)
    # Tag 18: POSIX path relative to volume root
    tags += tag(18, posix_rel)
    # Tag 19: POSIX volume mount path
    tags += tag(19, posix_vol)
    # End marker
    tags += struct.pack(">hH", -1, 0)

    # Fixed 150-byte Alias v2 header (excluding trailing tags).
    total_len = 150 + len(tags)
    header = struct.pack(
        ">IHHH28sI2sHI64sII4s4shhIH10s",
        0,  # app_info (4)
        total_len,  # record length (2)
        2,  # version = 2 (2)
        0,  # kind = 0 (file) (2)
        encode_pascal(vol_ascii, 27),  # vol name pascal (28)
        vol_created,  # vol created (4)
        b"H+",  # fs signature HFS+ (2)
        5,  # disk type = other/ejectable (2)
        st_parent.st_ino & 0xFFFFFFFF,  # parent CNID (4)
        encode_pascal(file_ascii, 63),  # filename pascal (64)
        st_file.st_ino & 0xFFFFFFFF,  # target CNID (4)
        file_created,  # file created (4)
        b"\x00\x00\x00\x00",  # file type (4)
        b"\x00\x00\x00\x00",  # creator (4)
        -1,  # nlvl_from (2)
        -1,  # nlvl_to (2)
        0x00000D02,  # volume attributes (4)
        0,  # volume fs id (2)
        b"\x00" * 10,  # reserved (10)
    )
    assert len(header) == 150, f"unexpected alias header len {len(header)}"
    return header + bytes(tags)


def encode_ds_record(filename: str, code: bytes, dtype: bytes, value) -> bytes:
    assert len(code) == 4 and len(dtype) == 4
    utf16 = filename.encode("utf-16-be")
    char_count = len(utf16) // 2
    out = bytearray(struct.pack(">I", char_count))
    out += utf16
    out += code
    out += dtype
    if dtype == b"blob":
        out += struct.pack(">I", len(value))
        out += value
    elif dtype == b"long":
        out += struct.pack(">I", value)
    else:
        raise ValueError(f"Unsupported DS_Store record type: {dtype!r}")
    return bytes(out)


def build_ds_store(records: list[tuple[str, bytes, bytes, object]]) -> bytes:
    """Build a valid single-leaf Bud1 .DS_Store file (8196 bytes)."""
    # Finder sorts DS_Store B-tree keys case-insensitively by filename, then by 4-byte code.
    sorted_records = sorted(records, key=lambda r: (r[0].lower(), r[1]))

    # Block 2: B-tree leaf node (4096 bytes at buddy offset 0x1000).
    leaf = bytearray(struct.pack(">II", 0, len(sorted_records)))
    for filename, code, dtype, value in sorted_records:
        leaf += encode_ds_record(filename, code, dtype, value)
    if len(leaf) > 0x1000:
        raise RuntimeError(f".DS_Store leaf node overflow: {len(leaf)} > 4096 bytes")
    leaf += b"\x00" * (0x1000 - len(leaf))

    # Block 1: DSDB superblock (32 bytes at buddy offset 0x20).
    dsdb = struct.pack(
        ">IIIII",
        2,  # root node block id
        0,  # height (0 = root is leaf)
        len(sorted_records),  # record count
        1,  # node count
        0x1000,  # page size
    )
    dsdb += b"\x00" * (32 - len(dsdb))

    # Block 0: Allocator root (2048 bytes at buddy offset 0x800).
    # Layout inside buddy space [0x0000, 0x2000):
    #   0x0000..0x0020 (32B)   : Bud1 header
    #   0x0020..0x0040 (32B)   : Block 1 (DSDB)         -> 0x0020 | 5
    #   0x0040..0x0080 (64B)   : free list [6]
    #   0x0080..0x0100 (128B)  : free list [7]
    #   0x0100..0x0200 (256B)  : free list [8]
    #   0x0200..0x0400 (512B)  : free list [9]
    #   0x0400..0x0800 (1024B) : free list [10]
    #   0x0800..0x1000 (2048B) : Block 0 (Root)         -> 0x0800 | 11
    #   0x1000..0x2000 (4096B) : Block 2 (B-tree leaf)  -> 0x1000 | 12
    root = bytearray()
    root += struct.pack(">II", 3, 0)  # 3 allocated blocks, unknown=0
    offsets = [0x0800 | 11, 0x0020 | 5, 0x1000 | 12] + [0] * (256 - 3)
    root += struct.pack(">256I", *offsets)
    # TOC: 1 entry ("DSDB" -> block 1)
    root += struct.pack(">IB", 1, 4) + b"DSDB" + struct.pack(">I", 1)
    # 32 free lists (order 0..31)
    free_by_order = {
        6: [0x0040],
        7: [0x0080],
        8: [0x0100],
        9: [0x0200],
        10: [0x0400],
    }
    for order in range(32):
        entries = free_by_order.get(order, [])
        root += struct.pack(">I", len(entries))
        for off in entries:
            root += struct.pack(">I", off)
    assert len(root) <= 0x0800
    root += b"\x00" * (0x0800 - len(root))

    # Assemble full file: 4-byte alignment prefix + 0x2000-byte buddy space.
    buf = bytearray(4 + 0x2000)
    struct.pack_into(">I4sIII16s", buf, 0, 1, b"Bud1", 0x0800, 0x0800, 0x0800, b"\x00" * 16)
    buf[4 + 0x0020 : 4 + 0x0040] = dsdb
    buf[4 + 0x0800 : 4 + 0x1000] = root
    buf[4 + 0x1000 : 4 + 0x2000] = leaf
    return bytes(buf)


def build_background_tiff(script_dir: Path, work_dir: Path) -> Path:
    bg_1x = work_dir / "background.png"
    bg_2x = work_dir / "background@2x.png"
    bg_tiff = work_dir / "background.tiff"
    renderer = script_dir / "render-macos-dmg-bg.swift"
    run(["/usr/bin/swift", str(renderer), str(bg_1x), str(bg_2x)])
    run([
        "/usr/bin/tiffutil",
        "-cathidpicheck",
        str(bg_1x),
        str(bg_2x),
        "-out",
        str(bg_tiff),
    ])
    return bg_tiff


def create_dmg(app_path: Path, vol_name: str, output_dmg: Path, script_dir: Path) -> None:
    app_name = app_path.name
    work_dir = Path(tempfile.mkdtemp(prefix="tuka-dmg-build-"))
    mount_point: Path | None = None
    try:
        bg_tiff = build_background_tiff(script_dir, work_dir)

        stage_dir = work_dir / "stage"
        bg_dir = stage_dir / ".background"
        bg_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(bg_tiff, bg_dir / "background.tiff")
        run(["/usr/bin/ditto", str(app_path), str(stage_dir / app_name)])
        os.symlink("/Applications", stage_dir / "Applications")
        # Reserve space inside the HFS+ image so writing .DS_Store never hits ENOSPC.
        (stage_dir / ".DS_Store").write_bytes(b"\x00" * 32768)

        rw_dmg = work_dir / "rw.dmg"
        # HFS+ guarantees universal Finder Alias v2 + custom DMG layout compatibility.
        run([
            "/usr/bin/hdiutil",
            "create",
            "-fs",
            "HFS+",
            "-volname",
            vol_name,
            "-srcfolder",
            str(stage_dir),
            "-ov",
            "-format",
            "UDRW",
            str(rw_dmg),
        ])

        attach = run(
            [
                "/usr/bin/hdiutil",
                "attach",
                "-readwrite",
                "-noverify",
                "-noautoopen",
                "-plist",
                str(rw_dmg),
            ],
            capture=True,
        )
        attach_plist = plistlib.loads(attach.stdout)
        mounts = [
            Path(e["mount-point"])
            for e in attach_plist.get("system-entities", [])
            if "mount-point" in e
        ]
        if not mounts:
            raise RuntimeError("Failed to locate mount point after hdiutil attach")
        mount_point = mounts[0]

        # Hide background folder cleanly.
        mounted_bg_dir = mount_point / ".background"
        run(["/usr/bin/chflags", "hidden", str(mounted_bg_dir)], check=False)
        if shutil.which("SetFile"):
            run(["SetFile", "-a", "V", str(mounted_bg_dir)], check=False)

        alias_bytes = build_alias_v2(mount_point, ".background/background.tiff", vol_name)
        bwsp = plistlib.dumps(
            {
                "ContainerShowSidebar": False,
                "ShowPathbar": False,
                "ShowSidebar": False,
                "ShowStatusBar": False,
                "ShowTabView": False,
                "ShowToolbar": False,
                "SidebarWidth": 0,
                "WindowBounds": (
                    f"{{{{{WINDOW_ORIGIN_X}, {WINDOW_ORIGIN_Y}}}, "
                    f"{{{WINDOW_WIDTH}, {WINDOW_HEIGHT + TITLEBAR_HEIGHT}}}}}"
                ),
            },
            fmt=plistlib.FMT_BINARY,
        )
        icvp = plistlib.dumps(
            {
                "arrangeBy": "none",
                "backgroundColorBlue": 0.97,
                "backgroundColorGreen": 0.96,
                "backgroundColorRed": 0.95,
                "backgroundImageAlias": alias_bytes,
                "backgroundType": 2,
                "gridOffsetX": 0.0,
                "gridOffsetY": 0.0,
                "gridSpacing": 100.0,
                "iconSize": ICON_SIZE,
                "labelOnBottom": True,
                "showIconPreview": True,
                "showItemInfo": False,
                "textSize": TEXT_SIZE,
                "viewOptionsVersion": 1,
            },
            fmt=plistlib.FMT_BINARY,
        )

        records = [
            (".", b"bwsp", b"blob", bwsp),
            (".", b"icvp", b"blob", icvp),
            (".", b"vSrn", b"long", 1),
            (
                app_name,
                b"Iloc",
                b"blob",
                struct.pack(">IIII", APP_ICON_POS[0], APP_ICON_POS[1], 0xFFFFFFFF, 0xFFFF0000),
            ),
            (
                "Applications",
                b"Iloc",
                b"blob",
                struct.pack(">IIII", APPS_ICON_POS[0], APPS_ICON_POS[1], 0xFFFFFFFF, 0xFFFF0000),
            ),
        ]
        ds_store_bytes = build_ds_store(records)
        (mount_point / ".DS_Store").write_bytes(ds_store_bytes)

        # Clean Spotlight / FSEvents clutter before finalizing.
        shutil.rmtree(mount_point / ".fseventsd", ignore_errors=True)
        run(["/usr/sbin/bless", "--folder", str(mount_point)], check=False)
        os.sync()

        # Retry detach briefly in case Spotlight/mds briefly holds the volume.
        detached = False
        for _ in range(5):
            res = run(["/usr/bin/hdiutil", "detach", str(mount_point)], check=False)
            if res.returncode == 0:
                detached = True
                break
            time.sleep(1)
        if not detached:
            run(["/usr/bin/hdiutil", "detach", "-force", str(mount_point)])
        mount_point = None

        output_dmg.parent.mkdir(parents=True, exist_ok=True)
        if output_dmg.exists():
            output_dmg.unlink()
        run([
            "/usr/bin/hdiutil",
            "convert",
            str(rw_dmg),
            "-format",
            "UDZO",
            "-imagekey",
            "zlib-level=9",
            "-ov",
            "-o",
            str(output_dmg),
        ])
    finally:
        if mount_point is not None and mount_point.exists():
            run(["/usr/bin/hdiutil", "detach", "-force", str(mount_point)], check=False)
        shutil.rmtree(work_dir, ignore_errors=True)


def main() -> None:
    parser = argparse.ArgumentParser(description="Create styled macOS DMG installer for Tuka.")
    parser.add_argument("--app", required=True, help="Path to Tuka.app bundle")
    parser.add_argument("--volname", required=True, help="DMG volume name")
    parser.add_argument("--output", required=True, help="Destination .dmg path")
    args = parser.parse_args()

    app_path = Path(args.app).resolve()
    if not app_path.is_dir():
        sys.exit(f"Error: app bundle not found: {app_path}")

    script_dir = Path(__file__).resolve().parent
    create_dmg(app_path, args.volname, Path(args.output).resolve(), script_dir)


if __name__ == "__main__":
    main()
