"""Makes the pictures in docs/images: real frames of the app with the made-up PC, on a made-up desktop.

    python -I pictures.py [--exe <lab program>] [--out <folder>] [name ...]

Nothing of the PC it runs on is in them. The program is the same that side.py compares with (see side.py for the pages).
"""
import argparse, concurrent.futures as cf, importlib.util, pathlib, struct, sys, tempfile

import numpy as np
from PIL import Image, ImageDraw, ImageFilter

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("side", HERE / "side.py")
side = importlib.util.module_from_spec(spec)
spec.loader.exec_module(side)

# file name: (page, more hooks)
PICTURES = {
    "processes": ("selected", {"GLASSBOX_MCP_DEMO": "quiet"}),
    "network": ("net-map", {"GLASSBOX_MCP_DEMO": "quiet"}),
    "storage": ("stor-space", {"GLASSBOX_MCP_DEMO": "quiet"}),
    "gpu": ("gpu-overview", {"GLASSBOX_MCP_DEMO": "quiet"}),
    "ai": ("ai-request", {}),
}
MARGIN, RADIUS = 56, 9
FRAME = 175  # just before the next refresh: everything has come to rest


def desktop(w, h):
    """A dark desktop with a few soft lights."""
    y, x = np.mgrid[0:h, 0:w].astype(np.float32)
    c = np.zeros((h, w, 3), np.float32) + np.array([13, 15, 30], np.float32)
    for cx, cy, r, rgb in ((0.12, 0.10, 0.55, (38, 92, 190)), (0.88, 0.16, 0.50, (120, 58, 190)), (0.80, 0.95, 0.60, (20, 120, 140)), (0.18, 0.98, 0.50, (150, 56, 110))):
        d = ((x - cx * w) ** 2 + (y - cy * h) ** 2) / (r * w) ** 2
        c += np.exp(-3.2 * d)[..., None] * np.array(rgb, np.float32) * 0.62
    return np.clip(c, 0, 255)


def picture(exe, name, out):
    page, extra = PICTURES[name]
    with tempfile.TemporaryDirectory() as tmp:
        folder = pathlib.Path(tmp) / name
        wrong = side.launch(exe, folder, page, "1200,780", [FRAME], None, extra, None, False)
        if wrong: raise SystemExit(f"{name}: {wrong}")
        raw = (folder / f"f{FRAME}.rgba").read_bytes()
    w, h = struct.unpack("<II", raw[:8])
    app = np.frombuffer(raw, np.uint8, w * h * 4, 8).reshape(h, w, 4).astype(np.float32)
    W, H = w + 2 * MARGIN, h + 2 * MARGIN
    # Round corners like Windows 11 gives every window, drawn four times larger and shrunk.
    m = Image.new("L", (w * 4, h * 4), 0)
    ImageDraw.Draw(m).rounded_rectangle((0, 0, w * 4 - 1, h * 4 - 1), RADIUS * 4, fill=255)
    mask = Image.new("L", (W, H), 0)
    mask.paste(m.resize((w, h), Image.LANCZOS), (MARGIN, MARGIN))
    shadow = Image.new("L", (W, H), 0)
    shadow.paste(mask, (0, 14))
    back = desktop(W, H) * (1 - 0.55 * np.asarray(shadow.filter(ImageFilter.GaussianBlur(22)), np.float32)[..., None] / 255)
    full = np.zeros((H, W, 4), np.float32)
    full[MARGIN:MARGIN + h, MARGIN:MARGIN + w] = app
    k = np.asarray(mask, np.float32)[..., None] / 255
    seen = full[..., :3] + desktop(W, H) * (1 - full[..., 3:] / 255)
    done = np.clip(back * (1 - k) + seen * k + 0.5, 0, 255).astype(np.uint8)
    out.mkdir(parents=True, exist_ok=True)
    Image.fromarray(done).save(out / f"{name}.webp", quality=90, method=6)
    return f"{out / f'{name}.webp'}  {W}x{H}  {(out / f'{name}.webp').stat().st_size:,} bytes"


if __name__ == "__main__":
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("names", nargs="*", metavar="name", help=", ".join(PICTURES))
    a.add_argument("--exe", type=pathlib.Path, default=side.reference())
    a.add_argument("--out", type=pathlib.Path, default=HERE.parent.parent / "docs" / "images")
    o = a.parse_args()
    with cf.ThreadPoolExecutor(2) as pool:
        for line in pool.map(lambda n: picture(o.exe, n, o.out), o.names or PICTURES): print(line)
