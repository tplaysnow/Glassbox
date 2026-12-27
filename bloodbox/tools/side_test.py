"""Proves that side.py sees what it should: python -I side_test.py [--ref <exe>]

The reference against itself has no difference, and against a "port" that moves one row of one frame by one pixel
exactly that row is found, end to end. Plus the comparing itself on small made-up pictures.
"""
import json, pathlib, subprocess, sys, tempfile

import numpy as np

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import side

MOVE = """import os, pathlib, struct
f = pathlib.Path(os.environ["GLASSBOX_LAB"]) / "f2.rgba"
b = bytearray(f.read_bytes())
w, h = struct.unpack("<II", b[:8])
at = 8 + 300 * w * 4
b[at:at + w * 4] = b[at + w * 4 - 4:at + w * 4] + b[at:at + w * 4 - 4]
f.write_bytes(b)
"""


def small():
    a = np.zeros((40, 60, 4), np.uint8)
    b = a.copy()
    assert side.compare(a, b)["same"]
    b[3, 5, 0] = 1           # one pixel by 1
    b[20:22, 30:40, 3] = 9   # twenty pixels by 9, only in alpha
    c = side.compare(a, b)
    assert not c["same"] and c["pixels"] == 21 and c["largest"] == 9
    assert abs(c["any"] - 21 / 2400) < 1e-12 and abs(c["over2"] - 20 / 2400) < 1e-12 and c["over8"] == c["over2"]
    assert [(q["x"], q["y"], q["w"], q["h"], q["pixels"], q["largest"]) for q in c["boxes"]] == [(30, 20, 10, 2, 20, 9), (5, 3, 1, 1, 1, 1)]
    assert "size" in side.compare(a, a[:39])
    assert side.times("0,1,60") == [0, 1, 60] and side.times("0-20/10,33") == [0, 10, 20, 33]
    print("comparing: right")


def whole(ref):
    with tempfile.TemporaryDirectory(dir=HERE.parent) as t:
        t = pathlib.Path(t)
        (t / "move.py").write_text(MOVE)
        (t / "moved.cmd").write_text(f'@"{ref}" || exit /b 1\r\n@"{sys.executable}" -I "{t / "move.py"}"\r\n')
        run = lambda *a: subprocess.run([sys.executable, "-I", str(HERE / "side.py"), "run", "--ref", str(ref), "--out", str(t / "out"), *a], capture_output=True, text=True)
        same = run("--self", "--shots", "0,2,5")
        assert same.returncode == 0, same.stdout + same.stderr
        moved = run("--port", str(t / "moved.cmd"), "--shots", "0,2,5")
        assert moved.returncode == 1, moved.stdout + moved.stderr
        shots = json.loads((t / "out" / "report.json").read_text())[0]["shots"]
        assert shots["0"]["same"] and shots["5"]["same"] and not shots["2"]["same"], moved.stdout + moved.stderr
        assert all(b["y"] == 300 and b["h"] == 1 for b in shots["2"]["boxes"]), shots["2"]
        assert (t / "out" / "processes-1200x780" / "2.png").exists() and not (t / "out" / "processes-1200x780" / "0.png").exists()
        gone = run("--port", str(pathlib.Path(sys.executable)), "--shots", "0")  # a program that isn't the lab at all
        assert gone.returncode == 2 and "no picture of frame" in gone.stdout, gone.stdout + gone.stderr
        print(f"whole runs: right (the moved row: {shots['2']['pixels']} pixels in {len(shots['2']['boxes'])} places, all in row 300)")


small()
whole(pathlib.Path(sys.argv[sys.argv.index("--ref") + 1]) if "--ref" in sys.argv else side.reference())
