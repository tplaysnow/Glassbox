"""Runs the Rust reference and Bloodbox side by side and finds every pixel that differs.

    python -I side.py run --page net-devices --size 1200,780 --shots 0,1,2,60 [--pointer "click:600,200@0.5"] [--env K=V]
    python -I side.py all                         every page at 780x520, 1200x780 and 2200x1200
    python -I side.py motion [name ...]           the animation scripts of motion.json (none named: all of them)
    python -I side.py pages | scripts             what there is

    --scale 1.5      as on a screen scaled to 150 % (several: "1.25;1.5;1.75;2"); --size stays in points
    --port <exe>     Bloodbox's lab program (default: SIDE_PORT, else out\\lab.exe next to PORTING.md)
    --ref <exe>      the reference (default: what reference\build.ps1 built)
    --self           compare the reference with itself: anything but "same" means that it isn't repeatable
    --only ref|port  just run that one and keep its pictures
    --out <folder>   where pictures and reports go (default: .side next to this folder)
    --keep           keep the raw frames as well
    --corners        compare every corner of every triangle too (place, texture, colour): finds what no pixel shows yet.
                     Needs a reference that knows GLASSBOX_LAB_VERTICES
    --log            compare frames.txt too (vertices, indices, draw calls, when the next frame is asked for)
    --jobs N         programs at a time (default 2: raw frames are big and the disk is slow)

A page is a name from PAGES below; `--env` adds or replaces any hook. Both programs get GLASSBOX_LAB (see PORTING.md,
"The lab protocol"), so the same command gives the same frames every time. In a pointer script, hover before you
click far away: a press that also jumps there is a drag to egui, and scrolls the list under it. Exit code: 0 all the same, 1 something
differs, 2 a program didn't do its job.
"""
import argparse, concurrent.futures as cf, json, os, pathlib, shutil, subprocess, sys, threading, time

import numpy as np
from PIL import Image, ImageDraw

HERE = pathlib.Path(__file__).resolve().parent
ROOT = next((p for p in HERE.parents if (p / "PORTING.md").exists()), HERE.parent)
SIZES = ["780,520", "1200,780", "2200,1200"]
PAGES = {
    "processes": {},
    "tree": {"GLASSBOX_VIEW": "tree"},
    "selected": {"GLASSBOX_SELECT": "9832"},
    "settings": {"GLASSBOX_SETTINGS_OPEN": "1"},
    "net-overview": {"GLASSBOX_TAB": "network", "GLASSBOX_NETPAGE": "overview"},
    "net-devices": {"GLASSBOX_TAB": "network", "GLASSBOX_NETPAGE": "devices"},
    "net-device": {"GLASSBOX_TAB": "network", "GLASSBOX_NETPAGE": "devices", "GLASSBOX_DEVSELECT": "192.168.1.12"},
    "net-map": {"GLASSBOX_TAB": "network", "GLASSBOX_NETPAGE": "devices", "GLASSBOX_DEVVIEW": "map"},
    "net-connections": {"GLASSBOX_TAB": "network", "GLASSBOX_NETPAGE": "connections"},
    "net-apps": {"GLASSBOX_TAB": "network", "GLASSBOX_NETPAGE": "connections", "GLASSBOX_CONN_VIEW": "apps"},
    "net-connection": {"GLASSBOX_TAB": "network", "GLASSBOX_NETPAGE": "connections", "GLASSBOX_CONN_SELECT": "attic"},
    "net-interfaces": {"GLASSBOX_TAB": "network", "GLASSBOX_NETPAGE": "interfaces"},
    "net-interfaces-all": {"GLASSBOX_TAB": "network", "GLASSBOX_NETPAGE": "interfaces", "GLASSBOX_NETIF_ALL": "1", "GLASSBOX_NETIF_EXPAND": "Ethernet", "GLASSBOX_NETIF_WIFI": "1"},
    "stor-overview": {"GLASSBOX_TAB": "storage", "GLASSBOX_STORPAGE": "overview"},
    "stor-glyphs": {"GLASSBOX_TAB": "storage", "GLASSBOX_STORPAGE": "overview", "GLASSBOX_GLYPHS": "1"},
    "stor-drive": {"GLASSBOX_TAB": "storage", "GLASSBOX_STORPAGE": "overview", "GLASSBOX_STORSEL": "M"},
    "stor-disks": {"GLASSBOX_TAB": "storage", "GLASSBOX_STORPAGE": "disks"},
    "stor-disk": {"GLASSBOX_TAB": "storage", "GLASSBOX_STORPAGE": "disks", "GLASSBOX_DISKSEL": "3"},
    "stor-space": {"GLASSBOX_TAB": "storage", "GLASSBOX_STORPAGE": "space"},
    "stor-files": {"GLASSBOX_TAB": "storage", "GLASSBOX_STORPAGE": "space", "GLASSBOX_SPACE_VIEW": "files"},
    "stor-types": {"GLASSBOX_TAB": "storage", "GLASSBOX_STORPAGE": "space", "GLASSBOX_SPACE_VIEW": "types"},
    "stor-cleanup": {"GLASSBOX_TAB": "storage", "GLASSBOX_STORPAGE": "cleanup"},
    "stor-cleanup-open": {"GLASSBOX_TAB": "storage", "GLASSBOX_STORPAGE": "cleanup", "GLASSBOX_CLEANUP_EXPAND": "temp,browser-cache", "GLASSBOX_CLEANUP_SELECT": "npm-cache"},
    "gpu-overview": {"GLASSBOX_TAB": "gpu", "GLASSBOX_GPUPAGE": "overview"},
    "gpu-second": {"GLASSBOX_TAB": "gpu", "GLASSBOX_GPUPAGE": "overview", "GLASSBOX_GPUSEL": "1"},
    "gpu-three": {"GLASSBOX_TAB": "gpu", "GLASSBOX_GPUPAGE": "overview", "GLASSBOX_GPU_DEMO": "1", "GLASSBOX_GPU_SCENARIO": "three"},
    "gpu-processes": {"GLASSBOX_TAB": "gpu", "GLASSBOX_GPUPAGE": "processes"},
    "ai": {"GLASSBOX_TAB": "ai", "GLASSBOX_MCP_DEMO": "quiet"},
    "ai-request": {"GLASSBOX_TAB": "ai", "GLASSBOX_MCP_DEMO": "1"},
    "ai-many": {"GLASSBOX_TAB": "ai", "GLASSBOX_MCP_DEMO": "many"},
    "ai-files": {"GLASSBOX_TAB": "processes", "GLASSBOX_MCP_DEMO": "files"},
    "ai-permanent": {"GLASSBOX_TAB": "processes", "GLASSBOX_MCP_DEMO": "permanent"},
}
# States that are rare or gone in a moment. `side.py all --states` shows these as well.
STATES = {
    **{f"{p}-{w}": {**PAGES[p], "GLASSBOX_LAB_DATA": w} for w in ("fresh", "empty", "error") for p in
       ("processes", "net-overview", "net-devices", "net-connections", "net-interfaces", "stor-overview", "stor-disks", "stor-space", "stor-cleanup") if not (p == "processes" and w == "error")},
    **{f"gpu-{w}": {**PAGES["gpu-overview"], "GLASSBOX_GPU_DEMO": "1", "GLASSBOX_GPU_SCENARIO": w} for w in ("one", "long", "error", "reading", "nogpu", "nan", "idle")},
    **{f"gpu-processes-{w}": {**PAGES["gpu-processes"], "GLASSBOX_GPU_DEMO": "1", "GLASSBOX_GPU_SCENARIO": w} for w in ("measuring", "noprocs", "error")},
    **{f"ai-{w}": {**PAGES["ai"], "GLASSBOX_MCP_DEMO": w} for w in ("empty", "off", "starting", "elsewhere", "failed", "look", "full", "admin")},
    "processes-admin": {"GLASSBOX_LAB_DATA": "admin", "GLASSBOX_SELECT": "9832"},
}
ALL = {**PAGES, **STATES}
say_lock = threading.Lock()


def say(*a):
    with say_lock: print(*a, flush=True)


# ------------------------------------------------------------------ running a program

def reference():
    return ROOT / "reference" / "build" / "target" / "lab" / "glassbox.exe"


def launch(exe, folder, page, size, shots, pointer, extra, step, log):
    """Runs one program to its last shot. Returns an error text, or None."""
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("GLASSBOX_")}
    env |= {"GLASSBOX_LAB": str(folder), "GLASSBOX_LAB_SHOTS": ",".join(map(str, shots)), "GLASSBOX_SIZE": size}
    env |= ALL.get(page, {})
    if step: env["GLASSBOX_LAB_STEP"] = step
    if log: env["GLASSBOX_LAB_LOG"] = "1"
    if pointer: env["GLASSBOX_POINTER"] = pointer
    env |= extra
    limit = 150 + max(shots) * 0.05  # long, because the PC may be busy
    with open(folder / "out.txt", "wb") as out:
        p = subprocess.Popen([str(exe)], env=env, stdout=out, stderr=out, stdin=subprocess.DEVNULL, cwd=folder, creationflags=0x08000000)
        try:
            code = p.wait(limit)
        except subprocess.TimeoutExpired:
            p.kill()  # ours: started three lines up
            p.wait()
            return f"was still running after {limit:.0f} s and was stopped"
    missing = [n for n in shots if not (folder / f"f{n}.rgba").exists()]
    if code or missing:
        said = (folder / "out.txt").read_text("utf-8", "replace").strip()[-600:]
        return f"exit code {code & 0xFFFFFFFF:#x}" + (f", no picture of frame {missing}" if missing else "") + (f": {said}" if said else "")


def frame(path):
    b = path.read_bytes()
    w, h = (int(x) for x in np.frombuffer(b[:8], "<u4"))
    if len(b) != 8 + w * h * 4: raise ValueError(f"{path.name}: {len(b)} bytes for {w} x {h}")
    return np.frombuffer(b[8:], np.uint8).reshape(h, w, 4)


# ------------------------------------------------------------------ comparing

BLOCK = 8


def boxes(mask, diff):
    """Rectangles around differences that touch (within a few pixels), the one with the most pixels first."""
    h, w = mask.shape
    bh, bw = -(-h // BLOCK), -(-w // BLOCK)
    pad = np.zeros((bh * BLOCK, bw * BLOCK), bool)
    pad[:h, :w] = mask
    on = pad.reshape(bh, BLOCK, bw, BLOCK).any((1, 3))
    label = np.zeros((bh, bw), np.int32)
    found = []
    for y, x in np.argwhere(on):
        if label[y, x]: continue
        n = len(found) + 1
        stack, cells = [(y, x)], []
        label[y, x] = n
        while stack:
            cy, cx = stack.pop()
            cells.append((cy, cx))
            for ny in range(max(cy - 1, 0), min(cy + 2, bh)):
                for nx in range(max(cx - 1, 0), min(cx + 2, bw)):
                    if on[ny, nx] and not label[ny, nx]:
                        label[ny, nx] = n
                        stack.append((ny, nx))
        ys, xs = [c[0] for c in cells], [c[1] for c in cells]
        y0, x0 = int(min(ys)) * BLOCK, int(min(xs)) * BLOCK
        own = np.kron(label[min(ys):max(ys) + 1, min(xs):max(xs) + 1] == n, np.ones((BLOCK, BLOCK), bool))
        part = own & pad[y0:(max(ys) + 1) * BLOCK, x0:(max(xs) + 1) * BLOCK]
        py, px = np.nonzero(part)
        top, left = y0 + int(py.min()), x0 + int(px.min())
        bottom, right = y0 + int(py.max()) + 1, x0 + int(px.max()) + 1
        found.append(dict(x=left, y=top, w=right - left, h=bottom - top, pixels=int(part.sum()), largest=int(diff[y0 + py, x0 + px].max())))
    return sorted(found, key=lambda b: -b["pixels"])


def compare(a, b):
    if a.shape != b.shape: return dict(same=False, size=[list(a.shape[1::-1]), list(b.shape[1::-1])])
    if np.array_equal(a, b): return dict(same=True, any=0.0, over2=0.0, over8=0.0, largest=0, boxes=[])
    d = np.abs(a.astype(np.int16) - b).max(2)
    n = d.size
    share = lambda k: float((d > k).sum()) / n
    return dict(same=False, any=share(0), over2=share(2), over8=share(8), largest=int(d.max()), pixels=int((d > 0).sum()), boxes=boxes(d > 0, d))


def picture(a):
    """A frame as it would look over a dark desktop."""
    a = a.astype(np.float32)
    h, w = a.shape[:2]
    bg = np.stack(np.broadcast_arrays(np.float32(30), np.float32(29), 38 + 14 * np.linspace(0, 1, w, dtype=np.float32)), -1)[None]
    return Image.fromarray((a[..., :3] + bg * (1 - a[..., 3:] / 255)).clip(0, 255).astype(np.uint8))


def side_picture(a, b, r, path):
    """Reference | Bloodbox | the differences, twenty times as strong, with boxes around the largest."""
    pics = [picture(a), picture(b)]
    if a.shape == b.shape:
        d = np.abs(a.astype(np.int16) - b)
        amp = np.maximum(d[..., :3], d[..., 3:]) * 20
        p = Image.fromarray((amp + (np.asarray(picture(a).convert("L"), np.int16)[..., None] // 6)).clip(0, 255).astype(np.uint8))
        draw = ImageDraw.Draw(p)
        for q in r["boxes"][:12]: draw.rectangle([q["x"] - 3, q["y"] - 3, q["x"] + q["w"] + 2, q["y"] + q["h"] + 2], outline=(255, 90, 90))
        pics.append(p)
    w, h = sum(p.width for p in pics) + 8 * (len(pics) - 1), max(p.height for p in pics)
    out = Image.new("RGB", (w, h), (90, 90, 90))
    x = 0
    for p in pics:
        out.paste(p, (x, 0))
        x += p.width + 8
    path.parent.mkdir(parents=True, exist_ok=True)
    out.save(path, compress_level=2)


def logs(a, b):
    """The first frames whose lines of frames.txt differ, and how many do."""
    x, y = ([l.split() for l in (f / "frames.txt").read_text().splitlines()] if (f / "frames.txt").exists() else [] for f in (a, b))
    bad = [i for i, (p, q) in enumerate(zip(x, y)) if p != q]
    return dict(frames=[len(x), len(y)], differ=len(bad), first=[(" ".join(x[i]), " ".join(y[i])) for i in bad[:3]])


CORNER = np.dtype([("at", "<f4", 2), ("uv", "<f4", 2), ("color", "u1", 4)])


def corners(a, b):
    """What differs between the corners of a frame, or None. The reference has places in the font atlas as fractions, Bloodbox in texels."""
    x, y = np.fromfile(a, CORNER), np.fromfile(b, CORNER)
    if len(x) != len(y): return f"{len(x)} and {len(y)} corners"
    at, color = ((x["at"] != y["at"]) & ~(np.isnan(x["at"]) & np.isnan(y["at"]))).any(1), (x["color"] != y["color"]).any(1)
    want, have = x["uv"], np.maximum(y["uv"], 0)
    uv = min((((want * [16384, h] != have) & (want != have)).any(1) for h in (2.0 ** k for k in range(5, 15))), key=lambda m: m.sum())
    bad = at | uv | color
    if not bad.any(): return None
    i = int(np.argmax(bad))
    return f"{int(bad.sum())} of {len(x)} corners: {int(at.sum())} places (by {np.nanmax(np.abs(x['at'] - y['at'])):.2g} at most), {int(uv.sum())} in the texture, {int(color.sum())} colours; the first at {x['at'][i]}"


# ------------------------------------------------------------------ one job: a page at a size, in both programs

class Job:
    def __init__(self, name, page, size, shots, pointer=None, env=None, step=None):
        self.name, self.page, self.size, self.shots, self.pointer, self.env, self.step = name, page, size, sorted(set(shots)), pointer, env or {}, step


def run_job(job, o, pool):
    base = o.out / "raw" / job.name
    sides = [("ref", o.ref), ("port", o.port)]
    if o.only: sides = [s for s in sides if s[0] == o.only]
    log = o.log or "GLASSBOX_LAB_LOG" in job.env
    runs = [(n, pool.submit(launch, exe, base / n, job.page, job.size, job.shots, job.pointer, job.env, job.step, log)) for n, exe in sides]
    failed = {n: f.result() for n, f in runs}
    failed = {n: e for n, e in failed.items() if e}
    r = dict(name=job.name, page=job.page, size=job.size, shots={}, failed=failed)
    if not failed:
        if o.only:
            for n in job.shots:
                p = o.out / job.name / f"{n}.png"
                p.parent.mkdir(parents=True, exist_ok=True)
                picture(frame(base / o.only / f"f{n}.rgba")).save(p, compress_level=2)
        else:
            for n in job.shots:
                a, b = frame(base / "ref" / f"f{n}.rgba"), frame(base / "port" / f"f{n}.rgba")
                c = r["shots"][n] = compare(a, b)
                if o.corners: c["corners"] = corners(base / "ref" / f"f{n}.vtx", base / "port" / f"f{n}.vtx")
                if not c["same"] or o.pictures: side_picture(a, b, c if "boxes" in c else dict(boxes=[]), o.out / job.name / f"{n}.png")
            if log: r["log"] = logs(base / "ref", base / "port")
    if not o.keep: shutil.rmtree(base, ignore_errors=True)
    return r


def describe(r, detail):
    """One line per shot that differs (all of them with `detail`), and how it went overall."""
    if r["failed"]: return "FAILED  " + "; ".join(f"{n}: {e}" for n, e in r["failed"].items())
    if not r["shots"]: return "done"
    bad = {n: c for n, c in r["shots"].items() if not c["same"]}
    lines = []
    for n, c in (r["shots"] if detail else bad).items():
        if c["same"]: lines.append(f"  frame {n}: same")
        elif "size" in c: lines.append(f"  frame {n}: sizes differ, {c['size'][0]} and {c['size'][1]}")
        else:
            lines.append(f"  frame {n}: {c['any']:.4%} of the pixels differ ({c['pixels']}), {c['over2']:.4%} by more than 2, {c['over8']:.4%} by more than 8, at most {c['largest']}; {len(c['boxes'])} places")
            for b in c["boxes"][:8 if detail else 3]: lines.append(f"      {b['x']},{b['y']} {b['w']}x{b['h']}: {b['pixels']} pixels, at most {b['largest']}")
    rough = {n: c["corners"] for n, c in r["shots"].items() if c.get("corners")}
    lines += [f"  frame {n}: {c}" for n, c in list(rough.items())[:4]]
    if "log" in r:
        g = r["log"]
        if g["differ"] or g["frames"][0] != g["frames"][1]:
            lines.append(f"  frames.txt: {g['differ']} of {min(g['frames'])} lines differ ({g['frames'][0]} and {g['frames'][1]} frames)")
            lines += [f"      {a}   |   {b}" for a, b in g["first"]]
        elif detail: lines.append(f"  frames.txt: {g['frames'][0]} frames, same")
    head = ("same" if not rough else f"same pixels, but {len(rough)} of {len(r['shots'])} frames have other corners") if not bad else f"{len(bad)} of {len(r['shots'])} frames differ, worst {max((c.get('any', 1.0) for c in bad.values())):.4%}, at most {max(c.get('largest', 255) for c in bad.values())}"
    return "\n".join([head] + lines)


def run_all(jobs, o):
    scales = o.scale.split(";")
    if scales != ["1"]:
        jobs = [Job(f"{j.name}-{s}" if float(s) != 1 else j.name, j.page, j.size, j.shots, j.pointer, {**j.env, "GLASSBOX_LAB_SCALE": s}, j.step) for s in scales for j in jobs]
    t0 = time.time()
    o.out.mkdir(parents=True, exist_ok=True)
    results = []
    # Programs run in one pool; another one waits for them and compares, so that neither holds the other up.
    with cf.ThreadPoolExecutor(o.jobs) as programs, cf.ThreadPoolExecutor(o.jobs) as compares:
        todo = {compares.submit(run_job, j, o, programs): j for j in jobs}
        for f in cf.as_completed(todo):
            r = f.result()
            results.append(r)
            say(f"{r['name']:<34} {describe(r, len(jobs) == 1)}")
    shutil.rmtree(o.out / "raw", ignore_errors=True) if not o.keep else None
    order = {j.name: i for i, j in enumerate(jobs)}
    results.sort(key=lambda r: order[r["name"]])
    (o.out / "report.json").write_text(json.dumps(results, indent=1), "utf-8")
    failed = [r for r in results if r["failed"]]
    bad = [r for r in results if not r["failed"] and any(not c["same"] for c in r["shots"].values())]
    shots = sum(len(r["shots"]) for r in results)
    if o.only: say(f"\n{len(results)} runs in {time.time() - t0:.1f} s, {len(failed)} failed; nothing was compared. Pictures: {o.out}")
    else: say(f"\n{len(results)} runs, {shots} pairs of frames in {time.time() - t0:.1f} s: {len(results) - len(failed) - len(bad)} the same, {len(bad)} different, {len(failed)} failed. Pictures: {o.out}")
    return 2 if failed else 1 if bad else 0


def times(spec):
    """'0,1,60' or '0-60/5': frames 0, 5, 10 … 60."""
    out = []
    for part in str(spec).split(","):
        a, _, step = part.partition("/")
        a, dash, b = a.partition("-")
        out += range(int(a), int(b) + 1, int(step or 1)) if dash else [int(a)]
    return out


def motions(names):
    all_ = json.loads((HERE / "motion.json").read_text("utf-8"))["scripts"]
    unknown = [n for n in names if n not in all_]
    if unknown: sys.exit(f"no such script: {', '.join(unknown)}. There are: {', '.join(all_)}")
    return {n: all_[n] for n in (names or all_)}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("what", choices=["run", "all", "motion", "pages", "scripts"])
    ap.add_argument("names", nargs="*")
    ap.add_argument("--page", default="processes")
    ap.add_argument("--size", default=None)
    ap.add_argument("--shots", default=None)
    ap.add_argument("--pointer")
    ap.add_argument("--env", action="append", default=[], metavar="K=V")
    ap.add_argument("--step")
    ap.add_argument("--ref", type=pathlib.Path)
    ap.add_argument("--port", type=pathlib.Path)
    ap.add_argument("--self", action="store_true", dest="itself")
    ap.add_argument("--only", choices=["ref", "port"])
    ap.add_argument("--out", type=pathlib.Path, default=HERE.parent / ".side")
    ap.add_argument("--jobs", type=int, default=2)
    ap.add_argument("--scale", default="1")
    ap.add_argument("--states", action="store_true")
    for f in ("keep", "log", "pictures", "corners"): ap.add_argument("--" + f, action="store_true")
    o = ap.parse_args()
    if o.what == "pages": return print("\n".join(f"{n:<26}{' '.join(f'{k}={v}' for k, v in e.items())}" for n, e in ALL.items()))
    if o.what == "scripts": return print("\n".join(f"{n:<26}{s['about']}" for n, s in motions([]).items()))
    o.ref = (o.ref or reference()).resolve()
    o.port = o.ref if o.itself else (o.port or pathlib.Path(os.environ.get("SIDE_PORT") or ROOT / "out" / "lab.exe")).resolve()
    o.out = o.out.resolve()
    for n, exe in (("ref", o.ref), ("port", o.port)):
        if o.only in (None, n) and not exe.exists(): sys.exit(f"{n}: {exe} isn't there")
    env = dict(e.split("=", 1) for e in o.env)
    if o.corners: env["GLASSBOX_LAB_VERTICES"] = "1"
    if o.what == "run":
        if o.page not in ALL: sys.exit(f"no such page: {o.page}. There are: {', '.join(ALL)}")
        size = o.size or "1200,780"
        return run_all([Job(f"{o.page}-{size.replace(',', 'x')}", o.page, size, times(o.shots or "0,1,2,60"), o.pointer, env, o.step)], o)
    if o.what == "all":
        pages = {**PAGES, **(STATES if o.states else {})} if not o.names else {n: ALL[n] for n in o.names}
        sizes = o.size.split(";") if o.size else SIZES
        return run_all([Job(f"{p}-{s.replace(',', 'x')}", p, s, times(o.shots or "0,2,40"), o.pointer, env, o.step) for s in sizes for p in pages], o)
    jobs = [Job(n, s["page"], o.size or s.get("size", "1200,780"), times(o.shots or s["shots"]), s.get("pointer"), {**s.get("env", {}), **env}, o.step or s.get("step")) for n, s in motions(o.names).items()]
    return run_all(jobs, o)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception:  # not to be taken for "something differs"
        import traceback
        traceback.print_exc()
        sys.exit(2)
