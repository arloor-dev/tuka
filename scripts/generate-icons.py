"""Regenerate native icons from desktop/assets/tuka.svg with Pillow and resvg-py."""
from io import BytesIO
from pathlib import Path
import shutil
import subprocess
import tempfile
from xml.etree import ElementTree

from PIL import Image
from resvg_py import svg_to_bytes

assets = Path(__file__).resolve().parents[1] / "desktop" / "assets"
svg = (assets / "tuka.svg").read_text(encoding="utf-8")


def render(source, size):
    png = svg_to_bytes(svg_string=source, width=size, height=size)
    return Image.open(BytesIO(png)).convert("RGBA")


def save_icns(dest: Path):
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
                render(svg, base * scale).save(iconset / f"icon_{base}x{base}{suffix}.png")
            subprocess.run(
                [iconutil, "--convert", "icns", str(iconset), "--output", str(dest)],
                check=True,
            )
        return
    render(svg, 1024).save(dest)


logo = render(svg, 1024)
save_icns(assets / "tuka.icns")
sizes = [(n, n) for n in (16, 20, 24, 32, 40, 48, 64, 128, 256)]
logo.save(assets / "tuka.ico", sizes=sizes)
(assets / "tray.rgba").write_bytes(render(svg, 32).tobytes())

# AppKit tints the alpha mask. Leave the eye transparent inside the silhouette.
template = ElementTree.fromstring(svg)
namespace = {"svg": "http://www.w3.org/2000/svg"}
template.remove(template.find("svg:rect", namespace))
eye = template.find("svg:circle", namespace)
template.remove(eye)
mask = render(ElementTree.tostring(template, encoding="unicode"), 22)
for shape in list(template):
    template.remove(shape)
template.append(eye)
eye_alpha = render(ElementTree.tostring(template, encoding="unicode"), 22).getchannel("A")
mask.paste((0, 0, 0, 0), (0, 0), eye_alpha)
(assets / "tray-template.rgba").write_bytes(mask.tobytes())
