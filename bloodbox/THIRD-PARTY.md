# What Bloodbox is built on

Bloodbox itself is under the GNU General Public License v3.0 (`LICENSE` in the main folder of this repository). It builds on
the work below, whose licenses allow that. **Whoever passes on Bloodbox.exe passes on LICENSE, this file and the folder
`licenses` with it,** and says where the source code of exactly that version is.

Bloodbox draws its window with a port of these Rust libraries: their arithmetic, written again in Blood and cut down to what
the app needs. No Rust code is in the program, but the work is theirs.

| Project | Copyright holders or authors | License | Where it is used |
|---|---|---|---|
| egui, epaint, emath, ecolor, egui_glow, egui-winit, eframe 0.33.3 | 2018-2021 Emil Ernerfeldt, and contributors | MIT or Apache-2.0 | `app/gui` |
| ttf-parser 0.25.1 | 2018 Yevhenii Reizner; also by Laurenz Stampfl, Caleb Maclennan, Khaled Hosny | MIT or Apache-2.0 | `app/gui/text/face.blood`, `outline.blood` |
| ab_glyph 0.2.33, ab_glyph_rasterizer 0.1.10, owned_ttf_parser 0.25.3 | Alex Butler; the rasterizer is inspired by font-rs by Raph Levien | Apache-2.0 | `app/gui/text/outline.blood`, `raster.blood` |
| winit 0.30.13 | Pierre Krieger and the winit contributors | Apache-2.0 | `app/gui/platform` |
| glutin 0.32.3 | Copyright 2022 Kirill Chibisov | Apache-2.0 | `app/gui/platform/context.blood` |
| arboard 3.7.0 | 2022 The Arboard contributors | MIT or Apache-2.0 | `app/gui/platform/clipboard.blood` |
| image 0.25.10 | the image-rs developers | MIT or Apache-2.0 | `app/gui/platform/icon.blood` (resizing the icon) |
| unicode-segmentation 1.14.0 | 2015 The Rust Project Developers; its tables: Unicode, Inc. | MIT or Apache-2.0; the tables Unicode-3.0 (`licenses/Unicode-3.0.txt`) | `app/gui/ui/words.blood` |
| sysinfo 0.38.4 | 2015 Guillaume Gomez | MIT | `app/collector/accounts.blood`, `machine.blood` |
| Rust's standard library | The Rust Project contributors | MIT or Apache-2.0 | `app/mcp/connect/file/disk.blood`, `work/run.blood` |

Inside the program:

| What | Copyright holders or authors | License |
|---|---|---|
| Blood's standard library | 2026 Anomaly | MIT (`licenses/Blood.txt`), with the third-party parts listed in `licenses/Blood-third-party.md` |
| 857 glyphs of Noto Emoji | Copyright 2013 Google Inc. All Rights Reserved. | SIL Open Font License 1.1 (`licenses/OFL-1.1.txt`) |
| 341 glyphs of emoji-icon-font | John Slegers | MIT (`licenses/emoji-icon-font.txt`) |
| 634 glyphs of Hack | Source Foundry Authors, Bitstream | MIT and Bitstream Vera (`licenses/Hack.txt`) |
| 477 glyphs of Ubuntu Light | Copyright 2011 Canonical Ltd. | Ubuntu Font Licence 1.0 (`licenses/UFL-1.0.txt`) |
| makers of network cards (`app/net/oui_data.blood`) | from the public MA-L list of the IEEE Registration Authority | the IEEE claims no copyright in it and doesn't restrict passing it on |

What was changed: everything was translated to Blood, parts the app doesn't use were left out, and each file says which original
it comes from. The glyphs (`app/gui/text/symbols.blood`) are those that Windows' own fonts lack. They are only outlines, packed
in a form of our own by `tools/symbols.py`, without hinting, names or any other part: nothing in the program can be used as one of
these fonts.

`licenses/Apache-2.0.txt` is the Apache License 2.0 that the projects above use.

The MIT License, for the projects above that offer it:

> Copyright (c) 2018-2021 Emil Ernerfeldt (egui and its crates)  
> Copyright (c) 2018 Yevhenii Reizner (ttf-parser)  
> Copyright (c) 2022 The Arboard contributors (arboard)  
> Copyright (c) 2015 The Rust Project Developers (unicode-segmentation)  
> Copyright (c) 2015 Guillaume Gomez (sysinfo)  
> (image and Rust's standard library name no copyright holder)
>
> Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation
> files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy,
> modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software
> is furnished to do so, subject to the following conditions: The above copyright notice and this permission notice shall be
> included in all copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE
> WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
> COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE,
> ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
