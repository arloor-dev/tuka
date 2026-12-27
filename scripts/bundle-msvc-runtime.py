"""Stage Tuka's pinned x64 runtime and check normal and delay-loaded VC imports."""
import hashlib
import mmap
from pathlib import Path
import re
import shutil
import struct
import sys

RUNTIME = Path(__file__).resolve().parents[1] / "desktop/third_party/msvc-runtime"
DLL = "x86_64/vcruntime140.dll"
VC_DLL = re.compile(r"(?:vcruntime|msvcp|msvcr|concrt|vccorlib|vcomp|vcamp)\d.*\.dll$")


def imports(pe):
    """Read the two import directories of an AMD64 PE32+ image."""
    header, = struct.unpack_from("<I", pe, 0x3C)
    magic, machine, count, optional_size = struct.unpack_from("<4sHH12xH", pe, header)
    opt = header + 24
    if (magic, machine, pe[opt:opt + 2]) != (b"PE\0\0", 0x8664, b"\x0b\x02"):
        raise ValueError("expected a Windows x64 PE32+ image")
    sections = [struct.unpack_from("<III", pe, opt + optional_size + 40 * i + 12)
                for i in range(count)]

    def offset(rva):
        for start, size, raw in sections:
            if start <= rva < start + size:
                return raw + rva - start
        raise ValueError(f"invalid PE address {rva:#x}")

    directories, = struct.unpack_from("<I", pe, opt + 108)
    # IMAGE_IMPORT_DESCRIPTOR.Name and ImgDelayDescr.rvaDLLName.
    for index, stride, name_field in ((1, 20, 12), (13, 32, 4)):
        if index >= directories:
            continue
        rva, size = struct.unpack_from("<II", pe, opt + 112 + 8 * index)
        if not rva:
            continue
        start = offset(rva)
        for pos in range(start, start + size, stride):
            name_rva, = struct.unpack_from("<I", pe, pos + name_field)
            if not name_rva:
                break
            name = offset(name_rva)
            end = pe.find(b"\0", name)
            if end < 0:
                raise ValueError("unterminated DLL name")
            yield pe[name:end].decode("ascii").lower()


def main(bundle):
    source = RUNTIME / DLL
    digest = hashlib.sha256(source.read_bytes()).hexdigest()
    if (RUNTIME / "SHA256SUMS").read_text(encoding="ascii").strip() != f"{digest}  {DLL}":
        sys.exit(f"SHA-256 mismatch: {source}")
    shutil.copyfile(source, bundle / source.name)
    shutil.copyfile(RUNTIME / "LICENSE.txt", bundle / "msvc-runtime-license.txt")

    files = {p.name.lower(): p for p in bundle.iterdir() if p.suffix.lower() in (".exe", ".dll")}
    for image in files.values():
        try:
            with image.open("rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as pe:
                required = {name for name in imports(pe) if VC_DLL.fullmatch(name)}
        except (ValueError, struct.error) as error:
            sys.exit(f"Cannot inspect {image}: {error}")
        missing = required - files.keys()
        if missing:
            sys.exit(f"{image.name}: missing app-local VC runtime: {', '.join(sorted(missing))}")
    print(f"[bundle] Verified {source.name} and VC imports of {len(files)} x64 binaries")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
