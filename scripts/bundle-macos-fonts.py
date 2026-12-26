"""Stage the optional macOS UI font presets and their notices for Tuka.app."""

import hashlib
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path


CACHE = Path(__file__).resolve().parents[1] / "desktop/target/bundle-tools"
WEIGHTS = ("Regular", "Medium", "Bold")


def stage(dest, name, url, digest, members):
    archive = CACHE / f"{name}.zip"
    if not archive.is_file() or hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        with tempfile.TemporaryDirectory(dir=CACHE) as tmp:
            download = Path(tmp) / archive.name
            subprocess.run(["curl", "-fsSL", "--retry", "3", "--connect-timeout", "25",
                            "-o", str(download), url], check=True)
            if hashlib.sha256(download.read_bytes()).hexdigest() != digest:
                raise ValueError(f"Unexpected SHA-256 for {name}; verify the upstream archive")
            download.replace(archive)

    with zipfile.ZipFile(archive) as bundle:
        for source, filename in members.items():
            (dest / filename).write_bytes(bundle.read(source))


if __name__ == "__main__":
    dest = Path(sys.argv[1]) if len(sys.argv) > 1 else CACHE / "fonts"
    CACHE.mkdir(parents=True, exist_ok=True)
    dest.mkdir(parents=True, exist_ok=True)
    stage(dest, "Inter", "https://github.com/rsms/inter/releases/download/v4.1/Inter-4.1.zip",
          "9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e",
          {f"extras/ttf/Inter-{w}.ttf": f"Inter-{w}.ttf" for w in ("Light", *WEIGHTS, "SemiBold")}
          | {"LICENSE.txt": "Inter-LICENSE.txt"})
    sc = "HarmonyOS Sans/HarmonyOS_Sans_SC"
    stage(dest, "HarmonyOS-Sans", "https://developer.huawei.com/images/download/general/HarmonyOS-Sans.zip",
          "fb02c86e358cd9aad8d4dfa957ee502381e7ee2e94499a9133add4324b6ce69a",
          {f"{sc}/HarmonyOS_Sans_SC_{w}.ttf": f"HarmonyOS_SansSC_{w}.ttf" for w in WEIGHTS}
          | {f"{sc}/LICENSE.txt": "HarmonyOS-Sans-LICENSE.txt"})
    cn = "HONOR_Sans_1.0/HONORSansCN"
    stage(dest, "HONOR_Sans_1.0",
          "https://contentplatform-drcn.hihonorcdn.com/developerPlatform/HONOR_Sans_1.0/HONOR_Sans_1.0.zip",
          "534c8d78afce5b382163aed7dd88408d5e417be9c35e664363b3c74d46d18d6d",
          {f"{cn}/HONORSansCN-{w}.ttf": f"HONORSansCN-{w}.ttf" for w in ("Light", *WEIGHTS, "DemiBold")}
          | {f"{cn}/LICENSE.txt": "HONORSansCN-LICENSE.txt"})
    stage(dest, "JetBrainsMono",
          "https://github.com/JetBrains/JetBrainsMono/releases/download/v2.304/JetBrainsMono-2.304.zip",
          "6f6376c6ed2960ea8a963cd7387ec9d76e3f629125bc33d1fdcd7eb7012f7bbf",
          {f"fonts/ttf/JetBrainsMono-{w}.ttf": f"JetBrainsMono-{w}.ttf" for w in WEIGHTS}
          | {"OFL.txt": "JetBrainsMono-OFL.txt"})
