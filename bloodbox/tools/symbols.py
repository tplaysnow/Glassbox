"""Writes app/gui/text/symbols.blood: the glyphs of egui's own fallback fonts (Ubuntu Light, Noto Emoji, emoji-icon-font, Hack)
that Windows 11's fonts lack, squeezed to a quarter of what they are in the fonts.

usage: python symbols.py <folder with epaint_default_fonts' .ttf files> <symbols.blood>

Which characters are needed follows from the fonts that Bloodbox looks through (gui/text/fonts.blood) and what C:\\Windows\\Fonts has
of them on the PC that runs this. `drop` in FONTS leaves characters out if the program must get smaller; they show as the box then.
"""
import struct, sys
from pathlib import Path

WINDOWS = Path("C:/Windows/Fonts")
# Name here, file, its author and licence, characters to leave out.
FONTS = [("UBUNTU", "Ubuntu-Light.ttf", "Ubuntu Light (Ubuntu Font Licence 1.0)", ()), ("NOTO", "NotoEmoji-Regular.ttf", "Noto Emoji (SIL Open Font License 1.1)", ()),
         ("ICONS", "emoji-icon-font.ttf", "emoji-icon-font by John Slegers (MIT)", ()), ("HACK", "Hack-Regular.ttf", "Hack (MIT and Bitstream Vera)", ())]
# What the app looks through, in order (gui/text/fonts.blood).
FAMILIES = [["segoeui.ttf", "UBUNTU", "NOTO", "ICONS"], ["seguisb.ttf", "segoeui.ttf", "UBUNTU", "NOTO", "ICONS"], ["CascadiaMono.ttf", "HACK", "UBUNTU", "NOTO", "ICONS"]]
BOX = 0x25FB  # what a missing character shows; always there, and first
# egui never shows these from its own fonts (`ignore_character` in epaint's font.rs): the box comes instead.
IGNORED = {0x534D, 0x5350, 0xE0FF, 0xEFFD, 0xF0FF, 0xF200}
ROW = 64      # bytes in a line of the table


# ------------------------------------------------------------------ TrueType
def u16(b, a): return struct.unpack(">H", b[a:a + 2])[0]
def u32(b, a): return struct.unpack(">I", b[a:a + 4])[0]


class Font:
    def __init__(self, path):
        d = path.read_bytes()
        self.t = {}
        for i in range(u16(d, 4)):
            tag, _, at, size = struct.unpack(">4sIII", d[12 + 16 * i:28 + 16 * i])
            self.t[tag.decode()] = d[at:at + size]
        self.upem = u16(self.t["head"], 18)
        self.chars = self.cmap(self.t["cmap"])

    @staticmethod
    def cmap(t):
        """Character to glyph as ttf-parser finds it: the first Unicode subtable that has it."""
        out = {}
        for i in range(u16(t, 2)):
            platform, encoding, at = struct.unpack(">HHI", t[4 + 8 * i:12 + 8 * i])
            if not (platform == 0 or (platform == 3 and encoding in (1, 10))): continue
            s, here = t[at:], {}
            kind = u16(s, 0)
            if kind == 4:
                n = u16(s, 6) // 2
                for k in range(n):
                    end, start, delta, place = u16(s, 14 + 2 * k), u16(s, 16 + 2 * n + 2 * k), u16(s, 16 + 4 * n + 2 * k), 16 + 6 * n + 2 * k
                    step = u16(s, place)
                    for c in range(start, min(end, 0xFFFE) + 1):
                        if step == 0: g = (c + delta) & 0xFFFF
                        elif step == 0xFFFF: g = 0
                        else:
                            q = place + step + 2 * (c - start)
                            g = u16(s, q) if q + 2 <= len(s) else 0
                            g = (g + delta) & 0xFFFF if g else 0
                        if g: here.setdefault(c, g)
            elif kind == 12:
                for k in range(u32(s, 12)):
                    a, b, g = struct.unpack(">III", s[16 + 12 * k:28 + 12 * k])
                    for c in range(a, b + 1): here[c] = (g + c - a) & 0xFFFF
            elif kind == 6:
                for k in range(u16(s, 8)): here[u16(s, 6) + k] = u16(s, 10 + 2 * k)
            elif kind != 14: raise SystemExit(f"cmap format {kind}")
            for c, g in here.items():
                if g: out.setdefault(c, g)
        return out

    def advance(self, g): return u16(self.t["hmtx"], 4 * min(g, u16(self.t["hhea"], 34) - 1))

    def contours(self, g):
        """Lists of (step x, step y, on the outline); a contour's first step is its place. Composites are put together."""
        long = u16(self.t["head"], 50)
        a, b = struct.unpack(">II", self.t["loca"][4 * g:4 * g + 8]) if long else [2 * v for v in struct.unpack(">HH", self.t["loca"][2 * g:2 * g + 4])]
        d = self.t["glyf"][a:b]
        if not d: return []
        n = struct.unpack(">h", d[:2])[0]
        if n < 0: return self.composite(d)
        ends = [u16(d, 10 + 2 * i) for i in range(n)]
        at = 12 + 2 * n + u16(d, 10 + 2 * n)
        flags = []
        while len(flags) <= ends[-1]:
            f = d[at]; at += 1
            flags.append(f)
            if f & 8:
                flags += [f] * d[at]; at += 1

        def axis(short, same):
            nonlocal at
            out = []
            for f in flags:
                if f & short:
                    out.append(d[at] if f & same else -d[at]); at += 1
                elif f & same: out.append(0)
                else:
                    out.append(struct.unpack(">h", d[at:at + 2])[0]); at += 2
            return out
        steps = list(zip(axis(2, 16), axis(4, 32), [f & 1 for f in flags]))
        # Steps go on from the last point of the contour before; here every contour starts from the glyph's origin.
        out, x, y, first = [], 0, 0, 0
        for e in ends:
            c = steps[first:e + 1]
            out.append([(x + c[0][0], y + c[0][1], c[0][2])] + c[1:])
            x += sum(p[0] for p in c); y += sum(p[1] for p in c)
            first = e + 1
        return out

    def composite(self, d):
        out, at = [], 10
        while True:
            f, g = u16(d, at), u16(d, at + 2)
            assert f & 2 and not f & (8 | 0x40 | 0x80), "a part that is turned, scaled or placed by points"
            if f & 1: dx, dy = struct.unpack(">hh", d[at + 4:at + 8]); at += 8
            else: dx, dy = struct.unpack("bb", d[at + 4:at + 6]); at += 6
            for c in self.contours(g): out.append([(c[0][0] + dx, c[0][1] + dy, c[0][2])] + c[1:])
            if not f & 0x20: return out

    def metrics(self):
        """Ascender, descender and line gap as ttf-parser picks them."""
        os2 = self.t["OS/2"]
        if u16(os2, 0) >= 4 and u16(os2, 62) & 0x80: return struct.unpack(">hhh", os2[68:74])
        a, d, g = struct.unpack(">hhh", self.t["hhea"][4:10])
        assert a and d, "zero hhea metrics need ttf-parser's fallbacks"
        return a, d, g


# ------------------------------------------------------------------ the coder
# Every number becomes yes/no questions; a question is coded in as few bits as it is surprising, going by how the same question
# (its number in a table of odds) went before. An arithmetic coder after lpaq1 by Matt Mahoney, but with one guess per question.
# gui/text/spare.blood reads it: the two must ask the same questions in the same order.
ODDS = 15104
FASTEST = 30


class Coder:
    """Writes if made without `data`, else reads: then the answers passed in are ignored."""
    def __init__(self, data=None):
        self.odds = [(32768, 0)] * ODDS
        self.lo, self.hi, self.data, self.out, self.at = 0, 0xFFFFFFFF, data, bytearray(), 0
        self.x = 0
        if data is not None:
            for _ in range(4): self.x = self.x << 8 | self.next()

    def next(self):
        self.at += 1
        return self.data[self.at - 1] if self.at <= len(self.data) else 0

    def split(self, p, yes):
        mid = self.lo + ((self.hi - self.lo) * p >> 16)
        if self.data is not None: yes = int(self.x <= mid)
        if yes: self.hi = mid
        else: self.lo = mid + 1
        while (self.lo ^ self.hi) >> 24 == 0:
            if self.data is None: self.out.append(self.hi >> 24)
            else: self.x = (self.x << 8 | self.next()) & 0xFFFFFFFF
            self.lo = self.lo << 8 & 0xFFFFFFFF
            self.hi = (self.hi << 8 | 255) & 0xFFFFFFFF
        return yes

    def bit(self, q, yes):
        p, n = self.odds[q]
        yes = self.split(min(max(p, 64), 65472), yes)
        rate = 131072 // (2 * n + 3)
        p = p + ((65535 - p) * rate >> 16) if yes else p - (p * rate >> 16)
        self.odds[q] = (p, min(n + 1, FASTEST))
        return yes

    def raw(self, bits, v):
        """`bits` bits that nothing is known about."""
        out = 0
        for i in reversed(range(bits)): out = out << 1 | self.split(32768, v >> i & 1)
        return out

    def tree(self, q, v):
        """0 to 15."""
        k = 1
        for i in reversed(range(4)): k = k << 1 | self.bit(q + k, v >> i & 1)
        return k - 16

    def count(self, q, v):
        n = self.tree(q, v.bit_length())
        return 0 if n == 0 else 1 << (n - 1) | self.raw(n - 1, v & ~(1 << (n - 1)) if v else 0)

    def number(self, kind, tree, sign, v):
        """A signed number below 2^14: how many bits it has, its sign, the two bits below the top one, the rest as it is."""
        a = abs(v)
        n = self.tree(tree, a.bit_length())
        if n == 0: return 0
        minus = self.bit(sign, int(v < 0))
        got = 1
        for i in range(n - 1):
            b = a >> max(n - 2 - i, 0) & 1
            got = got << 1 | (self.bit(128 + kind * 64 + n * 4 + got, b) if i < 2 else self.split(32768, b))
        return -got if minus else got

    def finish(self): return bytes(self.out) + struct.pack(">I", self.hi)[:2]


def size(v): return min(abs(v).bit_length(), 9)
def sign(v): return (v > 0) - (v < 0)


class Spare:
    """The glyphs of one font, one after the other: written if `coder` writes, else read."""
    def __init__(self, coder):
        self.c, self.known, self.starts, self.last, self.shift, self.width = coder, [], {}, -1, (0, 0), 0

    def glyph(self, advance, contours):
        c = self.c
        if c.bit(9, int(advance == self.width)) == 0: self.width = c.raw(13, advance or 0)
        out, at = [], (0, 0)
        for i in range(c.count(16, len(contours or ()))):
            now = contours[i] if contours else None
            first = i == 0
            old = self.starts.get((now[0][2], *now[1:]), -1) if now else -1
            if c.bit(5, int(old >= 0)):
                old = self.last + 1 if c.bit(6, int(old == self.last + 1)) else c.raw(len(self.known).bit_length(), max(old, 0))
                was = self.known[old]
                move = (now[0][0] - was[0][0], now[0][1] - was[0][1]) if now else (0, 0)
                if c.bit(7 + first, int(move == self.shift)) == 0:
                    self.shift = (c.number(6, 640 + 6 * 16, 54, move[0]), c.number(7, 640 + 7 * 16, 55, move[1]))
                self.last = old
                got = [(was[0][0] + self.shift[0], was[0][1] + self.shift[1], was[0][2])] + was[1:]
            else:
                k = 2 if first else 4
                x = at[0] + c.number(k, 640 + k * 16, 48 + k, now[0][0] - at[0] if now else 0)
                y = at[1] + c.number(k + 1, 640 + k * 16 + 16, 49 + k, now[0][1] - at[1] if now else 0)
                got = self.steps(x, y, now)
            at = got[0][:2]
            self.starts.setdefault((got[0][2], *got[1:]), len(self.known))
            self.known.append(got)
            out.append(got)
        return self.width, out

    def steps(self, x, y, now):
        c = self.c
        n = c.count(32, len(now) if now else 0)
        on = c.bit(4, now[0][2] if now else 0)
        out, before, px, py = [(x, y, on)], 1, 0, 0
        for i in range(1, n):
            x, y, o = now[i] if now else (0, 0, 0)
            o = c.bit(on * 2 + before, o)
            h = o * 4 + on * 2 + before
            x = c.number(0, 1024 + (h * 10 + size(px)) * 16, 768 + (sign(px) + 1) * 8 + h, x)
            y = c.number(1, 2304 + ((h * 10 + size(py)) * 10 + size(x)) * 16, 800 + ((sign(py) + 1) * 3 + sign(px) * sign(x) + 1) * 8 + h, y)
            out.append((x, y, o))
            before, on, px, py = on, o, x, y
        return out


# ------------------------------------------------------------------ the file
def small(v):
    """A signed number in as few bytes as it needs: 7 bits each, the lowest first, the sign in the lowest bit."""
    v, out = v << 1 if v >= 0 else (-v << 1) - 1, b""
    while v > 127: out += bytes([v & 127 | 128]); v >>= 7
    return out + bytes([v])


def runs(chars, numbers):
    """Characters in a row whose glyphs are in a row too: gap to the run before, length, gap between the glyph numbers."""
    out, i, c, g = b"", 0, 0, 0
    while i < len(chars):
        n = 1
        while i + n < len(chars) and chars[i + n] == chars[i] + n and numbers[i + n] == numbers[i] + n: n += 1
        out += small(chars[i] - c) + small(n) + small(numbers[i] - g)
        c, g, i = chars[i] + n, numbers[i] + n, i + n
    return out


def text_of(b):
    """Bytes as a Blood byte string."""
    out = ""
    for v in b: out += chr(v) if 32 < v < 127 and v not in b"\"\\$" else "\\x%02x" % v
    return out


def main(folder, dst):
    have = {n: Font(folder / file) for n, file, _, _ in FONTS}
    need = {n: {BOX} if BOX in f.chars and n in ("NOTO", "HACK") else set() for n, f in have.items()}
    for f in have.values():
        for c in IGNORED: f.chars.pop(c, None)
    fonts = {**{f: Font(WINDOWS / f) for f in {f for family in FAMILIES for f in family if f not in have}}, **have}
    for family in FAMILIES:
        for c in set().union(*(fonts[f].chars for f in family)):
            first = next(f for f in family if c in fonts[f].chars)
            if first in have: need[first].add(c)
    data, table, sums = b"", [], []
    for name, file, about, drop in FONTS:
        f = have[name]
        assert "kern" not in f.t and "gvar" not in f.t
        chars = sorted(need[name] - set(drop), key=lambda c: (c != BOX, c))
        numbers = [f.chars[c] for c in chars]
        glyphs = [(f.advance(g), f.contours(g)) for g in numbers]
        assert all(-4096 <= v < 4096 for _, cs in glyphs for c in cs for v in places(c)), "too far out for 13 bits"
        w = Spare(Coder())
        for g in glyphs: w.glyph(*g)
        body = w.c.finish()
        r = Spare(Coder(body))
        for g in glyphs: assert r.glyph(None, None) == g, "what was written reads differently"
        head = runs(chars, numbers)
        sums.append(checksum(glyphs))
        at = len(data)
        data += head + body
        table.append(f"    // {about}: {len(chars)} characters in {len(head) + len(body)} bytes\n    SpareFont {{ upem: {f.upem}.0, ascent: {f.metrics()[0]}.0, descent: {f.metrics()[1]}.0, line_gap: {f.metrics()[2]}.0, runs: {at}, glyphs: {at + len(head)}, end: {len(data)} }}")
        print(name, len(chars), "characters,", len(head), "+", len(body), "bytes")
    used = len(data)
    data += b"\0" * (-len(data) % ROW)
    lines = ["    b\"" + text_of(data[i:i + ROW]) + "\"," for i in range(0, len(data), ROW)]
    assert dst.name == "symbols.blood", "the second word is the file to write"
    dst.write_text(f'''/// GENERATED by `tools/symbols.py`; don't edit by hand.
///
/// The glyphs of egui's fallback fonts that Windows 11's fonts lack: {used} bytes. `spare.blood` reads them. The box that stands
/// in for a character that no font has is the first glyph of Noto Emoji and of Hack.
namespace gui

priv const SPARE_FONTS: [SpareFont; {len(table)}] = [
{chr(10).join(table)}
]

/// For the test: a checksum of every font's widths and points, and how many glyphs it has.
priv const SPARE_SUMS: [(u32, u32); {len(table)}] = [{", ".join(sums)}]

priv const SPARE_DATA: [[u8; {ROW}]; {len(lines)}] = [
''' + "\n".join(lines) + "\n]\n", encoding="utf-8", newline="\n")


def checksum(glyphs):
    h = 0
    for width, contours in glyphs:
        h = (h ^ width) * 16777619 & 0xFFFFFFFF
        for c in contours:
            x = y = 0
            for i, (dx, dy, on) in enumerate(c):
                x += dx; y += dy
                h = (h ^ (x + 4096 << 15 | y + 4096 << 2 | (i == len(c) - 1) << 1 | on)) * 16777619 & 0xFFFFFFFF
    return f"(0x{h:08X}, {len(glyphs)})"


def places(contour):
    x = y = 0
    for dx, dy, _ in contour:
        x += dx; y += dy
        yield x; yield y


if __name__ == "__main__": main(Path(sys.argv[1]), Path(sys.argv[2]))
