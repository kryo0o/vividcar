"""Draws the VividCar app icon and writes icon.ico / icon.png / window icon RGBA."""
import math
from pathlib import Path
from PIL import Image, ImageDraw, ImageFilter

ROOT = Path(__file__).resolve().parent.parent
S = 4            # supersampling factor over the 1024 design grid
N = 1024 * S

def lerp(a, b, t):
    return tuple(round(a[i] + (b[i] - a[i]) * t) for i in range(3))

# ---- background: diagonal blue gradient inside a rounded square ----
top = (0x6F, 0xA9, 0xFF)
bot = (0x2A, 0x60, 0xD8)
grad = Image.new("RGB", (N, N))
px = grad.load()
for y in range(N):
    for x in range(N):
        t = (x + y) / (2 * (N - 1))
        # ease so the light corner reads a bit stronger
        t = t ** 1.15
        px[x, y] = lerp(top, bot, t)

mask = Image.new("L", (N, N), 0)
ImageDraw.Draw(mask).rounded_rectangle([0, 0, N - 1, N - 1], radius=232 * S, fill=255)
img = Image.new("RGBA", (N, N), (0, 0, 0, 0))
img.paste(grad, (0, 0), mask)

# soft top-left sheen
sheen = Image.new("RGBA", (N, N), (0, 0, 0, 0))
sd = ImageDraw.Draw(sheen)
sd.ellipse([-260 * S, -420 * S, 760 * S, 420 * S], fill=(255, 255, 255, 38))
sheen = sheen.filter(ImageFilter.GaussianBlur(70 * S))
img = Image.alpha_composite(img, Image.composite(sheen, Image.new("RGBA", (N, N), (0, 0, 0, 0)), mask))

# ---- foreground layer (white artwork), drawn on its own layer for crispness ----
fg = Image.new("RGBA", (N, N), (0, 0, 0, 0))
d = ImageDraw.Draw(fg)
W = (255, 255, 255, 255)

def sc(*v):
    return [x * S for x in v]

# note heads (tilted ellipses)
def note_head(cx, cy, rx, ry, angle):
    layer = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    ld = ImageDraw.Draw(layer)
    ld.ellipse(sc(cx - rx, cy - ry, cx + rx, cy + ry), fill=W)
    layer = layer.rotate(angle, center=(cx * S, cy * S), resample=Image.BICUBIC)
    fg.alpha_composite(layer)

H1 = (352, 706)
H2 = (628, 642)
note_head(*H1, 116, 84, 22)
note_head(*H2, 116, 84, 22)

# stems
STEM_W = 38
d.rounded_rectangle(sc(446, 238, 446 + STEM_W, 712), radius=10 * S, fill=W)
d.rounded_rectangle(sc(722, 172, 722 + STEM_W, 648), radius=10 * S, fill=W)
# beam joining the stem tops
d.polygon([tuple(sc(446, 238)), tuple(sc(760, 172)), tuple(sc(760, 246)), tuple(sc(446, 312))], fill=W)

# audio level bars on the right (immersive sound)
bars = [(824, 150, 0.96), (880, 240, 0.80), (936, 110, 0.58)]
for cx, h, alpha in bars:
    bar = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    bd = ImageDraw.Draw(bar)
    bd.rounded_rectangle(sc(cx - 18, 512 - h / 2, cx + 18, 512 + h / 2), radius=18 * S, fill=(255, 255, 255, round(255 * alpha)))
    fg = Image.alpha_composite(fg, bar)

# keep everything inside the rounded square
fg.putalpha(Image.composite(fg.getchannel("A"), Image.new("L", (N, N), 0), mask))
img = Image.alpha_composite(img, fg)

master = img.resize((1024, 1024), Image.LANCZOS)

# ---- outputs ----
assets = ROOT / "assets"
master.resize((512, 512), Image.LANCZOS).save(assets / "icon.png")
sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
master.resize((256, 256), Image.LANCZOS).save(assets / "icon.ico", format="ICO", sizes=[(s, s) for s in sizes])

gui_assets = ROOT / "crates" / "vividcar-gui" / "assets"
gui_assets.mkdir(parents=True, exist_ok=True)
import shutil
shutil.copyfile(assets / "icon.ico", gui_assets / "icon.ico")
icon128 = master.resize((128, 128), Image.LANCZOS).convert("RGBA")
(gui_assets / "icon_128.rgba").write_bytes(icon128.tobytes())

# previews for inspection
master.resize((256, 256), Image.LANCZOS).save(ROOT / "e2e" / "icon-preview-256.png")
master.resize((32, 32), Image.LANCZOS).resize((128, 128), Image.NEAREST).save(ROOT / "e2e" / "icon-preview-32x4.png")
print("icon written", icon128.size, len(icon128.tobytes()))
