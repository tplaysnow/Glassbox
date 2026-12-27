"""Writes THIRD-PARTY.md and licenses/*.txt: whose work is in Glassbox.exe, and under which terms.

usage, from a PowerShell where cargo works offline (cargo fetch has run once):

    python -I third_party.py <folder with Cargo.toml> <output folder>

It uses only what is already on this PC: `cargo tree` for the crates that are really built for Windows, their folders in
cargo's registry for names and license texts, and the Rust toolchain's own COPYRIGHT-library.html. It stops if a crate has a
license that nobody has looked at yet (CHOSEN), or if a text it needs is missing. Run it again after every change of Cargo.lock
or of the Rust version, and read the difference.
"""
import datetime, glob, html, os, re, subprocess, sys

TARGET = "x86_64-pc-windows-msvc"
APP = "glassbox"

# What each license expression is used under. All of these are compatible with GPL-3.0-only.
CHOSEN = {
    "MIT": "MIT", "ISC": "ISC", "BSL-1.0": "BSL-1.0", "Unicode-3.0": "Unicode-3.0", "Apache-2.0": "Apache-2.0",
    "MIT OR Apache-2.0": "MIT", "Apache-2.0 OR MIT": "MIT", "MIT/Apache-2.0": "MIT",
    "MIT OR Apache-2.0 OR Zlib": "MIT", "MIT OR Zlib OR Apache-2.0": "MIT", "Zlib OR Apache-2.0 OR MIT": "MIT",
    "0BSD OR MIT OR Apache-2.0": "MIT", "Unlicense OR MIT": "MIT", "BSD-2-Clause OR Apache-2.0 OR MIT": "MIT",
    "BSD-3-Clause OR Apache-2.0": "BSD-3-Clause",
    "Apache-2.0 AND MIT": "Apache-2.0 and MIT",
    "(MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0": "MIT",  # the fonts inside have a table of their own
}
ORDER = ["MIT", "Apache-2.0", "Apache-2.0 and MIT", "BSD-3-Clause", "BSL-1.0", "ISC", "Unicode-3.0"]
TITLES = {"MIT": "MIT License", "Apache-2.0": "Apache License 2.0", "BSD-3-Clause": "BSD 3-Clause License",
          "BSL-1.0": "Boost Software License 1.0", "ISC": "ISC License", "Unicode-3.0": "Unicode License v3",
          "Apache-2.0 and MIT": "Apache License 2.0 and MIT License (both apply)"}

# Packages that come without a license file: the notice in their project's repository, looked up by hand.
EGUI = "Copyright (c) 2018-2021 Emil Ernerfeldt <emil.ernerfeldt@gmail.com>"  # LICENSE-MIT of egui 0.33.3
NOTICE = {n: EGUI for n in ("ecolor", "eframe", "egui", "egui-winit", "egui_glow", "emath", "epaint", "epaint_default_fonts")}
NOTICE["profiling"] = "Copyright (c) 2020 Philip Degarmo and other contributors"  # LICENSE-MIT of profiling

# Rust's library lists what it uses on any system. These parts are not for 64-bit Windows with Microsoft's tools.
NOT_ON_WINDOWS = re.compile(r"^(cc|dlmalloc|fortanix-sgx-abi|getopts|hermit-abi|libc|r-efi|r-efi-alloc|rand|rand_core|rand_xorshift|"
                            r"shlex|unicode-width|unwinding|wasi|windows_(?!x86_64_msvc-)\w+)-\d")


def run(*cmd, cwd):
    r = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, encoding="utf-8")
    if r.returncode: sys.exit(r.stderr)
    return r.stdout


def tree(root, edges):
    """{(name, version): license} of everything reached over `edges` for Windows."""
    out = run("cargo", "tree", "--offline", "--locked", "-e", edges, "--target", TARGET, "--prefix", "none", "-f", "{p}|{l}", cwd=root)
    found = {}
    for line in out.splitlines():
        package, lic = line.split("|")
        name, version = package.split(" ")[:2]
        if name != APP: found[name, version[1:]] = lic.replace(" (*)", "")
    return found


def read(path):
    raw = open(path, "rb").read()
    try: return raw.decode("utf-8-sig").replace("\r\n", "\n")
    except UnicodeDecodeError: return raw.decode("latin-1").replace("\r\n", "\n")


def words(text): return " ".join(re.sub(r"[^a-z0-9]+", " ", text.lower()).split())


COPYRIGHT = re.compile(r"^\s*(copyright\s+(\(c\)|©|\[?\d|the [A-Z]|[A-Z][a-z])|©)", re.I)
def notices(text): return [l.strip() for l in text.splitlines() if COPYRIGHT.match(l) and not re.search(r"\[yyyy|\{yyyy|copyright (license|notice|owner|holder|and|law)", l, re.I)]


def permission(text):
    """An MIT text without title and copyright lines."""
    i = text.find("Permission is hereby granted")
    if i < 0: sys.exit("not an MIT text:\n" + text[:300])
    return text[i:].strip()


class Crate:
    def __init__(self, registry, name, version, lic):
        self.name, self.version, self.lic = name, version, lic
        if lic not in CHOSEN: sys.exit(f"{name} {version}: look at its license first: {lic}")
        self.use = CHOSEN[lic]
        self.dir = os.path.join(registry, f"{name}-{version}")
        manifest = read(os.path.join(self.dir, "Cargo.toml"))
        m = re.search(r"^authors = \[(.*?)\]", manifest, re.S | re.M)
        self.authors = [re.sub(r"\s*[<(]?[\w.+-]+@[\w.-]+[>)]?", "", a).strip() for a in re.findall(r'"((?:[^"\\]|\\.)*)"', m.group(1))] if m else []
        self.files = {f.lower(): read(os.path.join(self.dir, f)) for f in sorted(os.listdir(self.dir))
                      if re.match(r"(un)?licen[cs]e|copying|copyright|notice", f, re.I) and os.path.isfile(os.path.join(self.dir, f))}

    def text(self, kind):
        """Its own copy of the license `kind`."""
        marks = {"MIT": "permission is hereby granted free of charge to any person obtaining a copy of this software and",
                 "Apache-2.0": "apache license version 2 0 january 2004", "BSD-3-Clause": "neither the name of",
                 "BSL-1.0": "boost software license", "ISC": "permission to use copy modify and or distribute", "Unicode-3.0": "unicode license v3"}
        best = [t for f, t in self.files.items() if marks[kind] in words(t) and "libm" not in f]
        return best[0] if best else None

    def lines(self):
        """The copyright lines that belong to the license it is used under."""
        if self.name in NOTICE: return [NOTICE[self.name]]
        kinds = ["Apache-2.0"] if "Apache" in self.use else [self.use]
        out = []
        for k in kinds: out += notices(self.text(k) or "")
        for f, t in self.files.items():
            if f.startswith("copyright") or not out: out += [l for l in notices(t) if l not in out]
        return list(dict.fromkeys(out))

    def holder(self):
        l = self.lines()
        if self.use == "Unicode-3.0": return "Unicode, Inc.; the ICU4X project"
        if l:
            who = [re.sub(r"\s*<[^>]*@[^>]*>", "", re.sub(r"^(copyright|©|\(c\)|\s|[\[\]])+", "", x, flags=re.I)).rstrip(". ") for x in l]
            who = [re.sub(r"( or|\. All rights reserved)$", "", w) for w in who]
            return "; ".join(w.replace("[", "").replace("]", "") for w in who)
        return ", ".join(self.authors) + " (authors)" if self.authors else "its contributors"


def cell(s): return s.replace("|", "\\|")


def table(crates):
    rows = ["| Crate | Version | Copyright holders or authors | License it offers |", "|---|---|---|---|"]
    return rows + [f"| {c.name} | {c.version} | {cell(c.holder())} | {c.lic} |" for c in crates]


def rust_library(sysroot):
    page = read(os.path.join(sysroot, "share/doc/rust/COPYRIGHT-library.html"))
    head, _, deps = page.partition("<h2 id=\"out-of-tree-dependencies\">")
    if not deps: head, _, deps = page.partition("Out-of-tree dependencies</h2>")
    if not deps: sys.exit("COPYRIGHT-library.html looks different now")
    plain = lambda t: re.sub(r"\n[ \t]*(\n[ \t]*)+", "\n\n", html.unescape(re.sub(r"<[^>]+>", "", re.sub(r"<(head|style).*?</\1>", "", t, flags=re.S)))).strip()
    parts, used = [], []
    for block in re.split(r"(?=<h3)", deps)[1:]:
        name = re.search(r"([\w-]+-\d[\w.+-]*)", plain(re.search(r"<h3.*?</h3>", block, re.S).group(0))).group(1)
        if NOT_ON_WINDOWS.match(name): continue
        used.append(name)
        # The Apache License is in a file of its own; once is enough.
        block = re.sub(r"<pre[^>]*>(.*?)</pre>", lambda m: "(the text in Apache-2.0.txt)" if "TERMS AND CONDITIONS FOR USE" in m.group(1)
                       and "LLVM" not in m.group(1) and "Permission is hereby" not in m.group(1) else m.group(0), block, flags=re.S)
        parts.append(plain(block))
    return plain(head), parts, used


def main():
    root, out = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
    texts = os.path.join(out, "licenses")
    os.makedirs(texts, exist_ok=True)
    home = os.environ.get("CARGO_HOME") or os.path.expanduser("~/.cargo")
    registry = glob.glob(os.path.join(home, "registry", "src", "*"))[0]
    everything = tree(root, "normal,build")
    inside = tree(root, "normal,no-proc-macro")
    crates = [Crate(registry, n, v, l) for (n, v), l in sorted(inside.items())]
    tool_list = [(n, v, l) for (n, v), l in sorted(everything.items()) if (n, v) not in inside]
    groups = {k: [c for c in crates if c.use == k] for k in ORDER}
    if sum(map(len, groups.values())) != len(crates): sys.exit("a group is missing in ORDER")

    def save(name, text):
        with open(os.path.join(texts, name), "w", encoding="utf-8", newline="\n") as f: f.write(text.rstrip() + "\n")

    # MIT: every project's own notice, then each wording of the permission once.
    bodies = {}
    for c in groups["MIT"]:
        t = c.text("MIT")
        body = permission(t) if t else None
        if body is None and c.name not in NOTICE and not c.lines(): print("no text of its own:", c.name)
        key = words(body) if body else None
        bodies.setdefault(key, [body, []])[1].append(c)
    usual = max((k for k in bodies if k), key=lambda k: len(bodies[k][1]))
    bodies[usual][1] = sorted(bodies[usual][1] + bodies.pop(None, [None, []])[1], key=lambda c: (c.name, c.version))
    mit = ["The parts of Glassbox.exe that are used under the MIT License: their copyright notices, then the license.", ""]
    for body, users in sorted(bodies.values(), key=lambda b: -len(b[1])):
        mit += ["=" * 100, ""]
        for c in users: mit += [f"{c.name} {c.version}"] + ["    " + l for l in c.lines() or [f"(names no copyright holder; {c.holder()})"]]
        mit += ["", body, ""]
    save("MIT.txt", "\n".join(mit))

    # Apache: the license once, plus the notices.
    apache = [c for c in crates if "Apache" in c.use]
    full = next(t for c in apache if (t := c.text("Apache-2.0")) and "APPENDIX" in t)
    save("Apache-2.0.txt", "The parts of Glassbox.exe that are used under the Apache License 2.0. None of them has a NOTICE file.\n\n" + "\n".join(
        f"{c.name} {c.version}\n    " + "\n    ".join(c.lines() or [f"(names no copyright holder; {c.holder()})"]) for c in apache) + "\n\n" + "=" * 100 + "\n\n" + full.strip("\n"))
    for c in apache:
        if any(f.startswith("notice") for f in c.files): sys.exit(f"{c.name} has a NOTICE file: pass it on")

    for kind, name in (("BSD-3-Clause", "BSD-3-Clause.txt"), ("ISC", "ISC.txt"), ("BSL-1.0", "BSL-1.0.txt"), ("Unicode-3.0", "Unicode-3.0.txt")):
        seen = {}
        for c in groups[kind]:
            t = c.text(kind)
            if t: seen.setdefault(words(t), [t, []])[1].append(c)
        for c in groups[kind]:
            if not c.text(kind): next(iter(seen.values()))[1].append(c)
        save(name, "\n\n".join(", ".join(f"{c.name} {c.version}" for c in sorted(u, key=lambda c: c.name)) + "\n\n" + t.strip("\n") for t, u in seen.values()))

    dpi = next(c for c in crates if c.name == "dpi")
    save("dpi-libm.txt", dpi.files["license-libm-mit"])
    fonts = os.path.join(next(c for c in crates if c.name == "epaint_default_fonts").dir, "fonts")
    save("Ubuntu-font-1.0.txt", "Ubuntu Light, version 0.83\nCopyright 2011 Canonical Ltd. Licensed under the Ubuntu Font Licence 1.0\n"
         "Ubuntu and Canonical are registered trademarks of Canonical Ltd.\n\n" + read(os.path.join(fonts, "UFL.txt")))
    save("OFL-1.1.txt", "Noto Emoji, version 1.05\nCopyright 2013 Google Inc. All Rights Reserved.\nNoto is a trademark of Google Inc.\n\n" + read(os.path.join(fonts, "OFL.txt")))
    save("Hack.txt", read(os.path.join(fonts, "Hack-Regular.txt")))
    save("emoji-icon-font.txt", read(os.path.join(fonts, "emoji-icon-font-mit-license.txt")))

    sysroot = run("rustc", "--print", "sysroot", cwd=root).strip()
    rust = re.search(r"rustc (\S+)", run("rustc", "-V", cwd=root)).group(1)
    head, parts, used = rust_library(sysroot)
    save("Rust-standard-library.txt", f"Taken from COPYRIGHT-library.html of Rust {rust}, without the parts for other systems.\n\n" + head + "\n\n"
         + "Out-of-tree dependencies\n\n" + ("\n\n" + "-" * 100 + "\n\n").join(parts))

    oui = read(os.path.join(root, "src/net/oui_data.rs"))
    oui_date = re.search(r"downloaded (\d{4}-\d\d-\d\d)", oui).group(1)
    md = [
        "# What Glassbox is built on", "",
        "Glassbox itself is under the GNU General Public License v3.0 ([LICENSE](LICENSE)). It is built with the work of many other people,",
        "listed here. Their licenses let us use it in a GPL program as long as their names and license texts come along. That is what this",
        "file and the folder [licenses](licenses) are for. **Whoever passes on Glassbox.exe passes on LICENSE, this file and that folder with",
        "it,** and says where the source code of exactly that version is.", "",
        "The source code in this repository contains none of the libraries: cargo downloads them, in the versions that `Cargo.lock` names.",
        "Only the table of network card makers (see Data) is in it.", "",
        f"## Rust libraries in Glassbox.exe", "",
        f"{len(crates)} crates are compiled into the 64-bit Windows program. Where a project offers several licenses, the heading says which one we use.", "",
    ]
    links = {"MIT": "[MIT.txt](licenses/MIT.txt)", "Apache-2.0": "[Apache-2.0.txt](licenses/Apache-2.0.txt)",
             "Apache-2.0 and MIT": "[Apache-2.0.txt](licenses/Apache-2.0.txt) and [dpi-libm.txt](licenses/dpi-libm.txt)"}
    for k in ORDER:
        if not groups[k]: continue
        md += [f"### Used under the {TITLES[k]}", "", "Notices and text: " + links.get(k, f"[{k}.txt](licenses/{k}.txt)"), ""] + table(groups[k]) + [""]
    md += [
        "`epaint_default_fonts` contains the four fonts below, which have licenses of their own.", "",
        "## Rust's standard library", "",
        f"Every Rust program contains parts of it. Version {rust}, by the Rust project's contributors, under MIT or Apache-2.0. On Windows it can use "
        + ", ".join(u for u in used) + ".", "", "Notices: [Rust-standard-library.txt](licenses/Rust-standard-library.txt)", "",
        "## Fonts in Glassbox.exe", "",
        "Glassbox writes with Segoe UI and Cascadia Mono or Consolas, which it reads from Windows and doesn't contain. The fonts below come with",
        "egui and step in for characters that those don't have. They are separate works, packed into the program unchanged, and stay under",
        "their own licenses.", "",
        "| Font | Copyright | License | Text |", "|---|---|---|---|",
        "| Ubuntu Light 0.83 | 2011 Canonical Ltd. | Ubuntu Font Licence 1.0 | [Ubuntu-font-1.0.txt](licenses/Ubuntu-font-1.0.txt) |",
        "| Noto Emoji 1.05 | 2013 Google Inc. | SIL Open Font License 1.1 | [OFL-1.1.txt](licenses/OFL-1.1.txt) |",
        "| Hack Regular 3.003 | 2018 Source Foundry Authors; 2003 Bitstream, Inc. | MIT and Bitstream Vera License | [Hack.txt](licenses/Hack.txt) |",
        "| emoji-icon-font 1.1 | 2014 John Slegers | MIT | [emoji-icon-font.txt](licenses/emoji-icon-font.txt) |", "",
        "## Data", "",
        f"`src/net/oui_data.rs` says which company made a network card. `tools/oui_gen.py` makes it from the public MA-L list of the IEEE Registration",
        f"Authority (<https://standards-oui.ieee.org/oui/oui.csv>, downloaded {oui_date}), cut down to makers found at home and in offices, with shorter",
        "names. The IEEE claims no copyright in the public list and doesn't restrict passing it on. It asks people to get it from the IEEE itself.", "",
        "## Not part of Glassbox", "",
        "Glassbox calls Windows' own libraries, Microsoft's C++ runtime (`VCRUNTIME140.dll`) and, on PCs with an NVIDIA card, `nvml.dll` from its",
        "driver. They are on the PC already or are installed separately. None of them is in Glassbox or may be put next to it in a download: the GPL's exception for",
        "system libraries holds only as long as they don't come with the program.", "",
        "## Tools used while building", "",
        "These run on the PC that builds Glassbox. They are not in the program.", "",
        ", ".join(f"{n} {v} ({l})" for n, v, l in tool_list) + ".", "",
        "`gl_generator` writes the few OpenGL and WGL/EGL declarations in the program from the Khronos Group's API registry, which comes with `khronos_api`.", "",
        "## How this file is made", "",
        "`tools/third_party.py` writes this file and the folder `licenses` from `Cargo.lock`, the license files in the downloaded crates and the",
        "Rust toolchain's own list. Run it after every change of a dependency or of the Rust version:", "",
        "```powershell", "cargo fetch --locked", "python -I tools\\third_party.py . .", "```", "",
        f"It asks cargo for the crates in the program with `cargo tree --locked -e normal,no-proc-macro --target {TARGET}`, and for the tools with",
        "`-e normal,build`. It stops at a license it doesn't know. The notices of egui's crates and of profiling, whose packages contain no license file, were",
        "copied from the projects' repositories.",
    ]
    with open(os.path.join(out, "THIRD-PARTY.md"), "w", encoding="utf-8", newline="\n") as f: f.write("\n".join(md) + "\n")
    print(f"{len(crates)} crates in the program, {len(tool_list)} tools, Rust {rust}")
    for c in crates:
        if not c.lines(): print("  no copyright line:", c.name, c.version, "|", c.holder())


main()
