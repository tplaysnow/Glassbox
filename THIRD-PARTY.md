# What Glassbox is built on

Glassbox itself is under the GNU General Public License v3.0 ([LICENSE](LICENSE)). It is built with the work of many other people,
listed here. Their licenses let us use it in a GPL program as long as their names and license texts come along. That is what this
file and the folder [licenses](licenses) are for. **Whoever passes on Glassbox.exe passes on LICENSE, this file and that folder with
it,** and says where the source code of exactly that version is.

The source code in this repository contains none of the libraries: cargo downloads them, in the versions that `Cargo.lock` names.
Only the table of network card makers (see Data) is in it.

## Rust libraries in Glassbox.exe

102 crates are compiled into the 64-bit Windows program. Where a project offers several licenses, the heading says which one we use.

### Used under the MIT License

Notices and text: [MIT.txt](licenses/MIT.txt)

| Crate | Version | Copyright holders or authors | License it offers |
|---|---|---|---|
| adler2 | 2.0.1 | Jonas Schievink | 0BSD OR MIT OR Apache-2.0 |
| ahash | 0.8.17 | 2018 Tom Kaitchuck | MIT OR Apache-2.0 |
| arboard | 3.7.0 | 2022 The Arboard contributors | MIT OR Apache-2.0 |
| bitflags | 2.13.2 | 2014 The Rust Project Developers | MIT OR Apache-2.0 |
| bytemuck | 1.25.2 | 2019 Daniel "Lokathor" Gee | Zlib OR Apache-2.0 OR MIT |
| byteorder-lite | 0.1.0 | 2015 Andrew Gallant | Unlicense OR MIT |
| cfg-if | 1.0.5 | 2014 Alex Crichton | MIT OR Apache-2.0 |
| crc32fast | 1.5.6 | 2018 Sam Rijs, Alex Crichton and contributors | MIT OR Apache-2.0 |
| cursor-icon | 1.2.0 | 2023 Kirill Chibisov | MIT OR Apache-2.0 OR Zlib |
| ecolor | 0.33.3 | 2018-2021 Emil Ernerfeldt | MIT OR Apache-2.0 |
| eframe | 0.33.3 | 2018-2021 Emil Ernerfeldt | MIT OR Apache-2.0 |
| egui | 0.33.3 | 2018-2021 Emil Ernerfeldt | MIT OR Apache-2.0 |
| egui-winit | 0.33.3 | 2018-2021 Emil Ernerfeldt | MIT OR Apache-2.0 |
| egui_glow | 0.33.3 | 2018-2021 Emil Ernerfeldt | MIT OR Apache-2.0 |
| emath | 0.33.3 | 2018-2021 Emil Ernerfeldt | MIT OR Apache-2.0 |
| epaint | 0.33.3 | 2018-2021 Emil Ernerfeldt | MIT OR Apache-2.0 |
| epaint_default_fonts | 0.33.3 | 2018-2021 Emil Ernerfeldt | (MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0 |
| fdeflate | 0.3.7 | The image-rs Developers (authors) | MIT OR Apache-2.0 |
| flate2 | 1.1.11 | 2014-2026 Alex Crichton | MIT OR Apache-2.0 |
| form_urlencoded | 1.2.3 | 2013-2016 The rust-url developers | MIT OR Apache-2.0 |
| glow | 0.16.0 | Joshua Groves, Dzmitry Malyshau (authors) | MIT OR Apache-2.0 OR Zlib |
| glutin-winit | 0.5.0 | 2022 Kirill Chibisov | MIT |
| idna | 1.1.0 | 2013-2025 The rust-url developers | MIT OR Apache-2.0 |
| idna_adapter | 1.2.2 | The rust-url developers | Apache-2.0 OR MIT |
| image | 0.25.10 | The image-rs Developers (authors) | MIT OR Apache-2.0 |
| libc | 0.2.191 | The Rust Project Developers | MIT OR Apache-2.0 |
| lock_api | 0.4.14 | 2016 The Rust Project Developers | MIT OR Apache-2.0 |
| log | 0.4.35 | 2014 The Rust Project Developers | MIT OR Apache-2.0 |
| memchr | 2.8.4 | 2015 Andrew Gallant | Unlicense OR MIT |
| memoffset | 0.9.1 | 2017 Gilad Naaman | MIT |
| miniz_oxide | 0.8.9 | 2013-2014 RAD Game Tools and Valve Software; 2010-2014 Rich Geldreich and Tenacious Software LLC; 2017 Frommi; 2017-2024 oyvindln | MIT OR Zlib OR Apache-2.0 |
| miniz_oxide | 0.9.1 | 2013-2014 RAD Game Tools and Valve Software; 2010-2014 Rich Geldreich and Tenacious Software LLC; 2017 Frommi; 2017-2024 oyvindln | MIT OR Zlib OR Apache-2.0 |
| nohash-hasher | 0.2.0 | 2018 Parity Technologies (UK) Ltd | Apache-2.0 OR MIT |
| ntapi | 0.4.3 | MSxDOS (authors) | Apache-2.0 OR MIT |
| num-traits | 0.2.19 | 2014 The Rust Project Developers | MIT OR Apache-2.0 |
| once_cell | 1.21.4 | Aleksey Kladov (authors) | MIT OR Apache-2.0 |
| parking_lot | 0.12.5 | 2016 The Rust Project Developers | MIT OR Apache-2.0 |
| parking_lot_core | 0.9.12 | 2016 The Rust Project Developers | MIT OR Apache-2.0 |
| percent-encoding | 2.3.2 | 2013-2025 The rust-url developers | MIT OR Apache-2.0 |
| pin-project-lite | 0.2.19 | its contributors | Apache-2.0 OR MIT |
| png | 0.18.1 | 2015 nwin | MIT OR Apache-2.0 |
| profiling | 1.0.18 | 2020 Philip Degarmo and other contributors | MIT OR Apache-2.0 |
| raw-window-handle | 0.6.2 | 2019 Osspial | MIT OR Apache-2.0 OR Zlib |
| scopeguard | 1.2.0 | 2016-2019 Ulrik Sverdrup "bluss" and scopeguard developers | MIT OR Apache-2.0 |
| simd-adler32 | 0.3.10 | 2021 Marvin Countryman | MIT |
| smallvec | 1.16.7 | 2018 The Servo Project Developers | MIT OR Apache-2.0 |
| smol_str | 0.2.2 | Aleksey Kladov (authors) | MIT OR Apache-2.0 |
| stable_deref_trait | 1.2.1 | 2017 Robert Grosse | MIT OR Apache-2.0 |
| static_assertions | 1.1.0 | 2017 Nikolai Vazquez | MIT OR Apache-2.0 |
| sysinfo | 0.38.4 | 2015 Guillaume Gomez | MIT |
| tracing | 0.1.45 | 2019 Tokio Contributors | MIT |
| tracing-core | 0.1.37 | 2019 Tokio Contributors | MIT |
| ttf-parser | 0.25.1 | 2018 Yevhenii Reizner | MIT OR Apache-2.0 |
| unicode-segmentation | 1.14.0 | 2015 The Rust Project Developers | MIT OR Apache-2.0 |
| url | 2.5.9 | 2013-2025 The rust-url developers | MIT OR Apache-2.0 |
| utf8_iter | 1.1.0 | Mozilla Foundation | Apache-2.0 OR MIT |
| utf_types | 1.0.0 | Mozilla Foundation | Apache-2.0 OR MIT |
| web-time | 1.1.0 | 2023 dAxpeDDa | MIT OR Apache-2.0 |
| webbrowser | 1.2.8 | 2015-2022 Amod Malviya | MIT OR Apache-2.0 |
| winapi | 0.3.9 | 2015-2018 The winapi-rs Developers | MIT/Apache-2.0 |
| windows | 0.62.2 | Microsoft Corporation | MIT OR Apache-2.0 |
| windows-collections | 0.3.2 | Microsoft Corporation | MIT OR Apache-2.0 |
| windows-core | 0.62.2 | Microsoft Corporation | MIT OR Apache-2.0 |
| windows-future | 0.3.2 | Microsoft Corporation | MIT OR Apache-2.0 |
| windows-link | 0.2.1 | Microsoft Corporation | MIT OR Apache-2.0 |
| windows-numerics | 0.3.1 | Microsoft Corporation | MIT OR Apache-2.0 |
| windows-result | 0.4.1 | Microsoft Corporation | MIT OR Apache-2.0 |
| windows-strings | 0.5.1 | Microsoft Corporation | MIT OR Apache-2.0 |
| windows-sys | 0.52.0 | Microsoft Corporation | MIT OR Apache-2.0 |
| windows-sys | 0.61.2 | Microsoft Corporation | MIT OR Apache-2.0 |
| windows-targets | 0.52.6 | Microsoft Corporation | MIT OR Apache-2.0 |
| windows-threading | 0.2.1 | Microsoft Corporation | MIT OR Apache-2.0 |
| windows_x86_64_msvc | 0.52.6 | Microsoft Corporation | MIT OR Apache-2.0 |
| zerocopy | 0.8.66 | 2023 The Fuchsia Authors | BSD-2-Clause OR Apache-2.0 OR MIT |

### Used under the Apache License 2.0

Notices and text: [Apache-2.0.txt](licenses/Apache-2.0.txt)

| Crate | Version | Copyright holders or authors | License it offers |
|---|---|---|---|
| ab_glyph | 0.2.33 | Alex Butler (authors) | Apache-2.0 |
| ab_glyph_rasterizer | 0.1.10 | Alex Butler (authors) | Apache-2.0 |
| glutin | 0.32.3 | 2022 Kirill Chibisov | Apache-2.0 |
| glutin_egl_sys | 0.7.1 | 2022 Kirill Chibisov | Apache-2.0 |
| glutin_wgl_sys | 0.6.1 | 2022 Kirill Chibisov | Apache-2.0 |
| owned_ttf_parser | 0.25.3 | Alex Butler (authors) | Apache-2.0 |
| winit | 0.30.13 | The winit contributors, Pierre Krieger (authors) | Apache-2.0 |

### Used under the Apache License 2.0 and MIT License (both apply)

Notices and text: [Apache-2.0.txt](licenses/Apache-2.0.txt) and [dpi-libm.txt](licenses/dpi-libm.txt)

| Crate | Version | Copyright holders or authors | License it offers |
|---|---|---|---|
| dpi | 0.1.2 | 2018 Jorge Aparicio; 2005-2020 Rich Felker, et al; 1993,2004 Sun Microsystems; 2003-2011 David Schultz; 2003-2009 Steven G. Kargl; 2003-2009 Bruce D. Evans; 2008 Stephen L. Moshier; 2017-2018 Arm Limited | Apache-2.0 AND MIT |

### Used under the BSD 3-Clause License

Notices and text: [BSD-3-Clause.txt](licenses/BSD-3-Clause.txt)

| Crate | Version | Copyright holders or authors | License it offers |
|---|---|---|---|
| moxcms | 0.8.2 | Radzivon Bartoshyk | BSD-3-Clause OR Apache-2.0 |
| pxfm | 0.2.2 | Radzivon Bartoshyk | BSD-3-Clause OR Apache-2.0 |

### Used under the Boost Software License 1.0

Notices and text: [BSL-1.0.txt](licenses/BSL-1.0.txt)

| Crate | Version | Copyright holders or authors | License it offers |
|---|---|---|---|
| clipboard-win | 5.5.0 | Douman (authors) | BSL-1.0 |
| error-code | 3.4.0 | Douman (authors) | BSL-1.0 |

### Used under the ISC License

Notices and text: [ISC.txt](licenses/ISC.txt)

| Crate | Version | Copyright holders or authors | License it offers |
|---|---|---|---|
| libloading | 0.8.9 | 2015, Simonas Kazlauskas | ISC |

### Used under the Unicode License v3

Notices and text: [Unicode-3.0.txt](licenses/Unicode-3.0.txt)

| Crate | Version | Copyright holders or authors | License it offers |
|---|---|---|---|
| icu_collections | 2.4.0 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| icu_locale_core | 2.4.0 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| icu_normalizer | 2.4.0 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| icu_normalizer_data | 2.4.0 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| icu_properties | 2.4.0 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| icu_properties_data | 2.4.0 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| icu_provider | 2.4.0 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| litemap | 0.8.3 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| potential_utf | 0.1.6 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| tinystr | 0.8.5 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| writeable | 0.6.4 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| yoke | 0.8.4 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| zerofrom | 0.1.8 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| zerotrie | 0.2.5 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |
| zerovec | 0.11.9 | Unicode, Inc.; the ICU4X project | Unicode-3.0 |

`epaint_default_fonts` contains the four fonts below, which have licenses of their own.

## Rust's standard library

Every Rust program contains parts of it. Version 1.88.0, by the Rust project's contributors, under MIT or Apache-2.0. On Windows it can use cfg-if-1.0.0, compiler_builtins-0.1.158, gimli-0.31.1, hashbrown-0.15.3, rustc-demangle-0.1.24, rustc-literal-escaper-0.0.2, windows-sys-0.59.0, windows-targets-0.52.6, windows_x86_64_msvc-0.52.6.

Notices: [Rust-standard-library.txt](licenses/Rust-standard-library.txt)

## Fonts in Glassbox.exe

Glassbox writes with Segoe UI and Cascadia Mono or Consolas, which it reads from Windows and doesn't contain. The fonts below come with
egui and step in for characters that those don't have. They are separate works, packed into the program unchanged, and stay under
their own licenses.

| Font | Copyright | License | Text |
|---|---|---|---|
| Ubuntu Light 0.83 | 2011 Canonical Ltd. | Ubuntu Font Licence 1.0 | [Ubuntu-font-1.0.txt](licenses/Ubuntu-font-1.0.txt) |
| Noto Emoji 1.05 | 2013 Google Inc. | SIL Open Font License 1.1 | [OFL-1.1.txt](licenses/OFL-1.1.txt) |
| Hack Regular 3.003 | 2018 Source Foundry Authors; 2003 Bitstream, Inc. | MIT and Bitstream Vera License | [Hack.txt](licenses/Hack.txt) |
| emoji-icon-font 1.1 | 2014 John Slegers | MIT | [emoji-icon-font.txt](licenses/emoji-icon-font.txt) |

## Data

`src/net/oui_data.rs` says which company made a network card. `tools/oui_gen.py` makes it from the public MA-L list of the IEEE Registration
Authority (<https://standards-oui.ieee.org/oui/oui.csv>, downloaded 2026-12-19), cut down to makers found at home and in offices, with shorter
names. The IEEE claims no copyright in the public list and doesn't restrict passing it on. It asks people to get it from the IEEE itself.

## Not part of Glassbox

Glassbox calls Windows' own libraries, Microsoft's C++ runtime (`VCRUNTIME140.dll`) and, on PCs with an NVIDIA card, `nvml.dll` from its
driver. They are on the PC already or are installed separately. None of them is in Glassbox or may be put next to it in a download: the GPL's exception for
system libraries holds only as long as they don't come with the program.

## Tools used while building

These run on the PC that builds Glassbox. They are not in the program.

autocfg 1.5.2 (Apache-2.0 OR MIT), bytemuck_derive 1.12.1 (Zlib OR Apache-2.0 OR MIT), cfg_aliases 0.2.2 (MIT), displaydoc 0.2.7 (MIT OR Apache-2.0), document-features 0.2.12 (MIT OR Apache-2.0), gl_generator 0.14.0 (Apache-2.0), khronos_api 3.1.0 (Apache-2.0), litrs 1.1.0 (MIT OR Apache-2.0), proc-macro2 1.0.107 (MIT OR Apache-2.0), quote 1.0.47 (MIT OR Apache-2.0), serde_core 1.0.230 (MIT OR Apache-2.0), serde_spanned 1.1.3 (MIT OR Apache-2.0), syn 2.0.119 (MIT OR Apache-2.0), syn 3.0.10 (MIT OR Apache-2.0), synstructure 0.14.0 (MIT), toml 1.2.3+spec-1.1.0 (MIT OR Apache-2.0), toml_datetime 1.1.3+spec-1.1.0 (MIT OR Apache-2.0), toml_parser 1.1.7+spec-1.1.0 (MIT OR Apache-2.0), unicode-ident 1.0.27 ((MIT OR Apache-2.0) AND Unicode-3.0), version_check 0.9.5 (MIT/Apache-2.0), windows-implement 0.60.2 (MIT OR Apache-2.0), windows-interface 0.59.3 (MIT OR Apache-2.0), winnow 1.0.5 (MIT), winresource 0.1.34 (MIT), xml-rs 0.8.29 (MIT), yoke-derive 0.8.4 (Unicode-3.0), zerofrom-derive 0.1.8 (Unicode-3.0), zerovec-derive 0.11.7 (Unicode-3.0).

`gl_generator` writes the few OpenGL and WGL/EGL declarations in the program from the Khronos Group's API registry, which comes with `khronos_api`.

## How this file is made

`tools/third_party.py` writes this file and the folder `licenses` from `Cargo.lock`, the license files in the downloaded crates and the
Rust toolchain's own list. Run it after every change of a dependency or of the Rust version:

```powershell
cargo fetch --locked
python -I tools\third_party.py . .
```

It asks cargo for the crates in the program with `cargo tree --locked -e normal,no-proc-macro --target x86_64-pc-windows-msvc`, and for the tools with
`-e normal,build`. It stops at a license it doesn't know. The notices of egui's crates and of profiling, whose packages contain no license file, were
copied from the projects' repositories.
