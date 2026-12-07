"""Regenerate Tuka icons for desktop, web, and android from desktop/assets/tuka.svg."""
from io import BytesIO
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

from PIL import Image
from resvg_py import svg_to_bytes

REPO_ROOT = Path(__file__).resolve().parents[1]
DESKTOP_ASSETS = REPO_ROOT / "desktop" / "assets"
WEB_PUBLIC = REPO_ROOT / "web" / "public"
ANDROID_RES = REPO_ROOT / "android" / "app" / "src" / "main" / "res"

SVG_PATH = DESKTOP_ASSETS / "tuka.svg"
SVG_SOURCE = SVG_PATH.read_text(encoding="utf-8")

# Circular variant for Android legacy ic_launcher_round.png: full-bleed teal circle
# with the toucan artwork slightly inset so beak and tail stay cleanly inside the circle.
ANDROID_ROUND_SVG = """<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 64 64">
  <title>Tuka</title>
  <circle cx="32" cy="32" r="31" fill="#123f43"/>
  <g transform="translate(32 32) scale(0.84) translate(-32 -32)">
    <path d="M10 51c5-7 7-14 8-23 1-9 6-15 15-15h6v19c0 11-8 19-20 19z" fill="#fff3d6"/>
    <path d="M10 51c7-1 16-5 21-14-8-1-15 3-21 14z" fill="#64d5ba"/>
    <path d="M37 13h6c9 0 15 7 15 17v5c-4-4-8-6-14-6h-9z" fill="#ffac43"/>
    <path d="M49 15c6 3 9 8 9 15v5c-3-3-6-5-10-5 3-5 3-10 1-15z" fill="#ff7245"/>
    <circle cx="29" cy="22" r="3.2" fill="#123f43"/>
  </g>
</svg>
"""


# macOS Big Sur+ HIG icon template: 824x824 continuous squircle centered in a
# 1024x1024 canvas (100px transparent padding per side) with subtle drop shadow.
MACOS_SQUIRCLE_PATH = (
    "M 337 100 H 687 "
    "C 838.6 100 924 185.4 924 337 V 687 "
    "C 924 838.6 838.6 924 687 924 H 337 "
    "C 185.4 924 100 838.6 100 687 V 337 "
    "C 100 185.4 185.4 100 337 100 Z"
)


def build_macos_icon_svg(source: str) -> str:
    """Wrap tuka.svg inside the standard macOS 1024x1024 squircle grid."""
    inner = re.sub(r"^<svg[^>]*>\s*|\s*</svg>\s*$", "", source.strip(), flags=re.DOTALL)
    bg_match = re.search(r'<rect[^>]*fill="([^"]+)"', inner)
    bg_fill = bg_match.group(1) if bg_match else "#123f43"

    # tuka.svg places its tile rect at (1, 1) with size 62x62 inside viewBox 0..64.
    # Map [1, 63] onto [100, 924] (824x824) inside the 1024x1024 macOS canvas.
    scale = 824.0 / 62.0
    offset = 100.0 - scale * 1.0

    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <defs>
    <clipPath id="macos-squircle">
      <path d="{MACOS_SQUIRCLE_PATH}"/>
    </clipPath>
    <filter id="macos-shadow" x="-15%" y="-15%" width="130%" height="135%">
      <feDropShadow dx="0" dy="10" stdDeviation="14" flood-color="#000000" flood-opacity="0.28"/>
    </filter>
  </defs>
  <path d="{MACOS_SQUIRCLE_PATH}" fill="{bg_fill}" filter="url(#macos-shadow)"/>
  <g clip-path="url(#macos-squircle)">
    <rect x="100" y="100" width="824" height="824" fill="{bg_fill}"/>
    <g transform="translate({offset:.4f} {offset:.4f}) scale({scale:.6f})">
      {inner}
    </g>
  </g>
</svg>
"""


MACOS_SVG_SOURCE = build_macos_icon_svg(SVG_SOURCE)


def render(source: str, size: int) -> Image.Image:
    png = svg_to_bytes(svg_string=source, width=size, height=size)
    return Image.open(BytesIO(png)).convert("RGBA")


def save_icns(dest: Path) -> None:
    iconutil = shutil.which("iconutil")
    if iconutil:
        with tempfile.TemporaryDirectory() as tmp:
            iconset = Path(tmp) / "tuka.iconset"
            iconset.mkdir()
            for base, scale in (
                (16, 1),
                (16, 2),
                (32, 1),
                (32, 2),
                (128, 1),
                (128, 2),
                (256, 1),
                (256, 2),
                (512, 1),
                (512, 2),
            ):
                suffix = f"@{scale}x" if scale > 1 else ""
                render(MACOS_SVG_SOURCE, base * scale).save(
                    iconset / f"icon_{base}x{base}{suffix}.png"
                )
            subprocess.run(
                [iconutil, "--convert", "icns", str(iconset), "--output", str(dest)],
                check=True,
            )
        return
    # Avoid replacing an existing macOS iconutil-built .icns on non-macOS hosts.
    if not dest.exists():
        render(MACOS_SVG_SOURCE, 1024).save(dest)


def generate_desktop() -> None:
    logo = render(SVG_SOURCE, 1024)
    save_icns(DESKTOP_ASSETS / "tuka.icns")
    sizes = [(n, n) for n in (16, 20, 24, 32, 40, 48, 64, 128, 256)]
    logo.save(DESKTOP_ASSETS / "tuka.ico", sizes=sizes)
    (DESKTOP_ASSETS / "tray.rgba").write_bytes(render(SVG_SOURCE, 32).tobytes())


def generate_web() -> None:
    if not WEB_PUBLIC.exists():
        return
    shutil.copy2(SVG_PATH, WEB_PUBLIC / "tuka.svg")
    render(SVG_SOURCE, 192).save(WEB_PUBLIC / "logo.png")
    render(SVG_SOURCE, 512).save(WEB_PUBLIC / "share-card-logo-v2.png")
    ico_logo = render(SVG_SOURCE, 256)
    ico_logo.save(
        WEB_PUBLIC / "favicon.ico",
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64)],
    )


def generate_android() -> None:
    if not ANDROID_RES.exists():
        return
    densities = {
        "mipmap-mdpi": 48,
        "mipmap-hdpi": 72,
        "mipmap-xhdpi": 96,
        "mipmap-xxhdpi": 144,
        "mipmap-xxxhdpi": 192,
    }
    for folder, size in densities.items():
        target_dir = ANDROID_RES / folder
        target_dir.mkdir(parents=True, exist_ok=True)
        render(SVG_SOURCE, size).save(target_dir / "ic_launcher.png")
        render(ANDROID_ROUND_SVG, size).save(target_dir / "ic_launcher_round.png")


if __name__ == "__main__":
    generate_desktop()
    generate_web()
    generate_android()
    print("Generated Tuka icons for desktop, web, and android.")
