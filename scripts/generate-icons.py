"""Regenerate native icons from desktop/assets/tuka.svg with Pillow and resvg-py."""
from io import BytesIO
from pathlib import Path
from xml.etree import ElementTree

from PIL import Image
from resvg_py import svg_to_bytes

assets = Path(__file__).resolve().parents[1] / "desktop" / "assets"
svg = (assets / "tuka.svg").read_text(encoding="utf-8")


def render(source, size):
    png = svg_to_bytes(svg_string=source, width=size, height=size)
    return Image.open(BytesIO(png)).convert("RGBA")


logo = render(svg, 1024)
logo.save(assets / "tuka.icns")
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
