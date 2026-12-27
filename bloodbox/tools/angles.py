"""Checks the fixed angles of Bloodbox's shapes: is their sine and cosine, worked out in f64 and rounded, what the Rust app has?

usage: python angles.py [glassbox.exe]

Rust's `f32::sin` calls C's `sinf`, whose last bit is wrong for about one angle in 700. But where LLVM knows the angle, it works the
sine out itself, in f64, and rounds it. So: an angle that isn't known until the app runs needs `os.Crt.sinf`. For a fixed one this says
whether it matters at all. If it does, look whether the f64 value is in the Rust app's release build (give the exe): then LLVM
may have worked it out (or the value belongs to another shape). `side.py --corners` with a page that shows the shape settles it: the
map's ring and the ring of an AI app turned out to have C's value, the other three the f64 one.
"""
import ctypes, math, struct, sys

C = ctypes.WinDLL("ucrtbase")


def c_function(name):
    f = getattr(C, name)
    f.restype, f.argtypes = ctypes.c_float, [ctypes.c_float]
    return f


SIN, COS, ASIN = map(c_function, ("sinf", "cosf", "asinf"))


def f(x): return struct.unpack("<f", struct.pack("<f", x))[0]


# Single precision, one rounding after every step, as the shapes work their angles out.
PI, TAU, HALF, RAD = f(math.pi), f(math.tau), f(math.pi / 2), f(math.pi / 180)
def add(a, b): return f(a + b)
def mul(a, b): return f(a * b)
def div(a, b): return f(a / b)
def turn(n, end=0): return [mul(div(i, n), TAU) for i in range(n + end)]
def degrees(a, b, n): return [mul(add(a, div(mul(add(b, -a), i), n)), RAD) for i in range(n + 1)]
def steps(a, b, most, low, high): return degrees(a, b, min(max(math.ceil(abs(b - a) / most), low), high))


START = add(-HALF, f(ASIN(div(f(2.6), f(4.8)))))
END = add(add(TAU, -HALF), -f(ASIN(div(f(2.6), f(4.8)))))
ANGLES = {
    "glass: corners": [mul(add(add(mul(c, 90), -90), div(mul(90, i), n)), RAD) for n in (4, 7, 10) for c in range(4) for i in range(n + 1)],
    "glass: 56 steps": turn(56), "mcpui: 48 steps": turn(48), "netui map: 96 steps": turn(96), "64 steps": turn(64), "28 steps": turn(28, 1),
    "gpuui: blades": [add(add(div(mul(k, TAU), 3), -f(0.6)), div(i, 4)) for k in range(3) for i in range(5)],
    "netui conns: arcs": [add(0 if i < 11 else PI, add(-0.75, div(mul(1.5, i % 11), 10))) for i in range(22)],
    "netui: hexagon": [mul(add(-90, mul(60, i)), RAD) for i in range(6)],
    "netui: caps": [mul(div(k, 6), HALF) for k in range(7)],
    "netui: lock": [add(PI, mul(div(i, 16), PI)) for i in range(17)],
    "netui: meridian": [add(-HALF, mul(div(i, 16), PI)) for i in range(17)],
    "netui: gear": [add(mul(div(i, 8), TAU), f(b)) for i in range(8) for b in (-.3, -.16, .16, .3)],
    "gpuui: thermometer top": [add(PI, mul(div(i, 10), PI)) for i in range(11)],
    "gpuui: thermometer bulb": [add(START, mul(add(END, -START), div(i, 24))) for i in range(25)],
    "storui: shine": degrees(200, 255, 16), "storui: turned": [mul(d, RAD) for d in (-32, -45)],
    **{f"netui: arc {a} to {b}": steps(a, b, 12, 4, 40) for a, b in ((-132, -48), (-128, -52), (-140, -40), (-136, -44), (180, 360), (-50, 250))},
    **{f"storui: arc {a} to {b}": steps(a, b, 10, 2, 99) for a, b in ((-90, 90), (200, 250))},
}

exe = open(sys.argv[1], "rb").read() if len(sys.argv) > 1 else None
bad = 0
for name, angles in ANGLES.items():
    for i, a in enumerate(angles):
        for what, c, exact in (("sine", SIN, math.sin), ("cosine", COS, math.cos)):
            here, there = f(exact(a)), c(a)
            if here == there: continue
            bad += 1
            found = "" if exe is None else ", and it is in the program" if struct.pack("<f", here) in exe else ", but it isn't in the program: use C's"
            print(f"{name}, angle {i}: C's {what} is {there!r}; in f64 and rounded it is {here!r}{found}")
print(sum(map(len, ANGLES.values())), "angles,", bad, "differ")
