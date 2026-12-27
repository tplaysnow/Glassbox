"""Proves that both programs show the same made-up PC: dumps every value from both sides and compares line by line.

    python -I same.py [--ref <exe>]      exit code 0: not one difference
    python -I same.py --marks            prints the marks for demo/dump_tests.blood

Run it after every change to `app/demo` or the reference's `src/lab`.
"""
import os, pathlib, subprocess, sys

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import side

APP = HERE.parent / "app" if (HERE.parent / "app" / "demo").exists() else HERE.parent
OUT = HERE.parent / ".side" / "dump"
WORDS = {"full": "", "fresh": "fresh", "empty": "empty", "error": "error"}


def main():
    ref = pathlib.Path(sys.argv[sys.argv.index("--ref") + 1]) if "--ref" in sys.argv else side.reference()
    (OUT / "ref").mkdir(parents=True, exist_ok=True)
    clean = {k: v for k, v in os.environ.items() if not k.upper().startswith("GLASSBOX_")}
    for name, word in WORDS.items():
        env = clean | {"GLASSBOX_LAB": str(OUT), "GLASSBOX_LAB_DUMP": str(OUT / "ref" / f"{name}.txt"), "GLASSBOX_LAB_DATA": word}
        subprocess.run([str(ref)], env=env, check=True, timeout=60, creationflags=0x08000000)
        (OUT / f"{name}.txt").unlink(missing_ok=True)
    env = clean | {"DEMO_DUMP": OUT.as_posix()}
    ps = f". '{side.ROOT / 'env.ps1'}'; Set-Location '{APP}'; blood test demo/dump_tests.blood; exit $LASTEXITCODE"
    t = subprocess.run(["powershell", "-NoProfile", "-Command", ps], env=env, capture_output=True, text=True, timeout=600)
    if t.returncode: sys.exit("The Blood side didn't write its dump:\n" + (t.stdout + t.stderr)[-3000:])
    bad = 0
    for name in WORDS:
        a, b = ((p / f"{name}.txt").read_text("utf-8").split("\n") for p in (OUT / "ref", OUT))
        wrong = [i for i in range(max(len(a), len(b))) if (a[i] if i < len(a) else None) != (b[i] if i < len(b) else None)]
        cells = sum(l.count("\t") for l in a)
        print(f"{name:<6} {len(a)} lines, {cells} values: {'the same' if not wrong else f'{len(wrong)} lines differ'}")
        for i in wrong[:6]:
            x, y = (l[i].split("\t") if i < len(l) else ["(no line)"] for l in (a, b))
            k = next((j for j in range(max(len(x), len(y))) if (x[j] if j < len(x) else None) != (y[j] if j < len(y) else None)), 0)
            print(f"   line {i + 1} ({x[0][:20]} {x[1][:24] if len(x) > 1 else ''}) value {k}: {x[k] if k < len(x) else '-'}  |  {y[k] if k < len(y) else '-'}")
        bad += len(wrong)
    if "--marks" in sys.argv:
        for name, word in WORDS.items():
            h = 0xCBF29CE484222325
            for c in (OUT / f"{name}.txt").read_bytes(): h = (h ^ c) * 0x100000001B3 & 0xFFFFFFFFFFFFFFFF
            print(f'("{word}", {h:#x})')
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
