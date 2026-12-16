"""Draws the YARC icon and writes icon.ico, icon.res (linked into the .exe) and icon.rgba (window icon).

Run from the project folder: python assets/make_icon.py
"""
import io
import struct
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

out = Path(__file__).parent
S = 1024


def draw():
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)

    def box(x0, y0, x1, y1, color):
        d.rounded_rectangle([x0, y0, x1, y1], radius=12, fill=color)

    d.rounded_rectangle([0, 0, S - 1, S - 1], radius=36, fill=(17, 19, 26))
    # A small treemap; the big tile is rust orange.
    box(70, 70, 660, 954, (206, 90, 40))
    box(706, 70, 954, 450, (110, 140, 255))
    box(706, 496, 954, 748, (63, 190, 130))
    box(706, 794, 954, 954, (235, 184, 70))
    font = ImageFont.truetype("arialbd.ttf", 720)
    d.text((365, 512), "Y", font=font, fill=(255, 255, 255), anchor="mm")
    return img


master = draw()
sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
images = {n: master.resize((n, n), Image.LANCZOS) for n in sizes}

pngs = {}
for n, im in images.items():
    buf = io.BytesIO()
    im.save(buf, "PNG")
    pngs[n] = buf.getvalue()

# .ico: header, directory, then the PNG data
head = struct.pack("<HHH", 0, 1, len(sizes))
offset = 6 + 16 * len(sizes)
entries, data = b"", b""
for n in sizes:
    entries += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(pngs[n]), offset)
    offset += len(pngs[n])
    data += pngs[n]
(out / "icon.ico").write_bytes(head + entries + data)


# .res: the MSVC linker accepts this directly, so no resource compiler is needed
def resource(kind, ident, payload):
    header = struct.pack("<IIHHHHIHHII", len(payload), 32, 0xFFFF, kind, 0xFFFF, ident, 0, 0x1030, 0x0409, 0, 0)
    return header + payload + b"\0" * (-len(payload) % 4)


res = struct.pack("<IIHHHHIHHII", 0, 32, 0xFFFF, 0, 0xFFFF, 0, 0, 0, 0, 0, 0)
group = head
for i, n in enumerate(sizes, start=1):
    res += resource(3, i, pngs[n])
    group += struct.pack("<BBBBHHIH", n % 256, n % 256, 0, 0, 1, 32, len(pngs[n]), i)
res += resource(14, 1, group)
(out / "icon.res").write_bytes(res)

(out / "icon.rgba").write_bytes(images[256].tobytes())
images[256].save(out / "icon.png")
print("ok")
