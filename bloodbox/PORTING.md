# How Bloodbox is ported from Glassbox

Bloodbox is a 1:1 copy of Glassbox (`..\src`, Rust + egui) in Blood v0.0.23. Same features, same behaviour, same numbers, same words on
screen. The two are compared side by side, so a difference is a bug. When Glassbox changes, Bloodbox follows.

## Before you change something

1. Read this file, then the Blood guides, which are in the compiler's [source](https://github.com/anomalyco/blood): `skills/blood/SKILL.md`, and in `docs/guide`: `language.md`,
   `ownership.md`, `effects.md`, `traps.md`. They are short.
2. Read the Rust file that yours is a port of. Each file says in its first lines which one that is. When in doubt, the original decides.
3. `app\os\*.blood` (the Windows layer), `app\fmt.blood`, `app\win.blood`, `app\util.blood` and `app\brand.blood` show the style.

Find a std function with `blood map --sig 'std.Vec.*'`, and one definition's docs with `blood show --docs std.sys.Fs`.

`tools\build.ps1` checks, tests and builds everything. For single steps use `tools\bb.ps1`; it sets the environment, waits for its turn when
the PC has little memory left (exit code 75: nothing ran, try again), and gives the finished program its icon:

```powershell
.\tools\bb.ps1 check                              # types and ownership
.\tools\bb.ps1 test net/scan_tests.blood          # one or more test files
.\tools\bb.ps1 lab -Quick                         # out\lab.exe, for side.py
```

- `check` doesn't find everything: a thread started below a layer with state, and some ownership faults, are refused only by `build` or
  `test`.
- `os\<area>.blood` holds the Win32 declarations of an area. **Every C symbol is declared once in the whole program.** Search `app\os`
  first. If std declares it too, use the same parameter shapes.
- Blood refuses to start a thread from inside a layer with state, such as `desk.Net.Live`. Calls that do so go through `desk.Runner`
  (`desk_runner.blood`). Tests provide small layers of their own, or those in `app\demo`.

## What "1:1" means

- Same module layout and names: `src/net/scan.rs` -> `app/net/scan.blood`, `namespace net.scan`; `crate::net::scan::plan` ->
  `net.scan.plan`. Split a Rust file over 900 lines into `scan/plan.blood`, `scan/sweep.blood` … with the same namespace.
- Same algorithms, constants, limits, timeouts, order of work, guards and error texts. UI strings must match exactly,
  including ’ … · — and non-breaking hyphens. Write the characters themselves, not escapes.
- Anything that says "Glassbox" goes through `brand` (`"${brand.NAME} couldn’t …"`, `brand.ID`, `brand.EXE`). Files the app
  saves go through `brand.data_dir()`, `read_data`, `write_data`. Environment variables keep their `GLASSBOX_…` names.
- Keep the comments that explain *why*; shorten them if you can. Start each file with a `///` line saying what it is and
  `Port of src/….`.
- Port every `#[test]` to `<file>_tests.blood` beside it. Mark tests that need special hardware, or that the
  Rust side ignores, with `@skip("why")`.
- Idiomatic Blood, not Rust with other keywords: plain structs with defaults, enums and `match`, comprehensions, small
  functions. No dead code, no placeholder, no TODO.

## Fast, light, small

This is why Bloodbox exists: it must beat the Rust app on CPU, memory and file size while doing the same work. Use Blood the
way it is meant to be used.

- **Nothing runs without a reason.** Hidden or idle means zero wake-ups: no polling loops, no timers "just in case". Wait on a
  `Signal` until the next moment something is due.
- **Allocate once.** Keep buffers in the worker or the hub and `clear()` them; `reserve` when you know the size. A routine
  sample should cost almost no heap allocations. Check with `std.perf.heap_allocs()` before and after a warm run.
- **Borrow, don't clone.** `for x in v`, `v[i]`, `get_view`, `view str`. Move finished data into the hub instead of copying it.
  Copies happen once, in `sync`, and only for a part that changed.
- **One system call instead of many.** Read a table once and look things up in it. Cache what can't change (names, icons, users).
- **Small binary.** Prefer plain functions to generics stamped out for many types, and tables of data to repeated code. Don't pull
  in a package for something ten lines do. Big constant tables are packed (fixed-size records, one shared string of names), not
  thousands of little structs or strings.
- **Files and random bytes through `os`:** `os.read_file`, `read_text`, `write_file`, `replace_file`, `append_line`, `make_folders`,
  `random_bytes`. One call of `std.sys.Fs` or `std.sys.Random` anywhere in the released program costs 1 MB in every thread, and std's
  writes wait for the disk. `tools\build.ps1` refuses them. (Tests and the lab may use them.)
- **Few threads, and lasting ones.** A thread that allocates small blocks holds 1 MB for them, and every thread that ends leaves about
  73 KB behind, probably in the graphics driver. What happens again and again belongs on a thread that sleeps until there is work.
- **Measure, don't guess:** `blood profile ENTRY --lines`, `--alloc`, `blood bench`.
- Clear code first: only make something clever where a measurement says it matters.

## Rust to Blood

| Rust | Blood |
|---|---|
| `Arc<Mutex<State>>` shared by threads | `os.Global` (see Hubs) |
| `AtomicBool`/`AtomicU32` flags | plain fields in the hub's state; a cancel flag for a running job: `os.Flag` |
| `Condvar`, `thread::park` | `os.Signal` |
| `thread::spawn(move \|\| …)` once, or for a rare click | `let _ = os.launched(std.sys.Thread.spawn(Job { hub, id }, os.named("net")) { move j => j.run() })` |
| `thread::spawn` for something that comes again and again | a job for an `os.Crew`, whose threads sleep in between (`os\crew.blood`) |
| `thread::scope`, join results | spawn, then `std.sys.Thread.join(move t)`; or `std.tasks` with `PoolTasks` |
| `ctx.request_repaint()` in a worker | `hub.waker.wake()` |
| `Instant`, `Duration` | `os.Instant` (`os.now()`, `t.elapsed()`, `t.plus(secs)`); durations are `f64` seconds |
| `SystemTime` | `os.unix_now()` / `os.unix_ms()` |
| `Result<T, String>` | `Result<T, str>`, or `fails { E }` with your own error type inside a module |
| `&'static str`, `String`, `Box<str>` | `str` (23 bytes or less never allocate) |
| `VecDeque<f32>` histories | `Vec<f32>` with the model's `push_hist` |
| `HashMap`/`HashSet` | `Map`/`Set`. Keys from the network or other programs: `std.SecureMap` |
| `format!("{x:.1}")` | `fmt.f1(x)` (f32), `fmt.fixed(x, 1)` (f64): exactly Rust's rounding |
| `a.partial_cmp(&b).unwrap_or(Equal)` | `util.cmp_f32(a, b)` |
| `s.split_once('=')`, `strip_prefix`, `trim_end_matches` | `util.split_once`, `util.after`, `util.trim_end_matches` |
| `x as u8` from a float | `x.to_u8()` (truncates and saturates, as in Rust) |
| `x as u32` from an int | `x.to_u32()` (wraps, as in Rust) |
| `wrapping_add`, hashes | `.wrapping_add(..)` or `@overflow(wrap)` on the function. Plain `+ - *` trap on overflow, also in release |
| `a - b` on unsigned that may go below 0 | `a.saturating_sub(b)` |
| `std::env::var` | `os.env("NAME")` |
| `CREATE …W(ptr)` | `@ptr path: [u16]` with `os.wide(path)` |
| `zeroed::<S>()` out-structs | `@repr(C) @derive(Copy) struct S { … = 0 }`, passed as `mut s` |
| pointers inside structs, variable-length buffers | `os.alloc`, `os.load_u32(at)`, `os.wide_at(at)`, `os.bytes_at`, `os.free` (often with `defer`) |
| COM and `GetProcAddress` calls | `os.Call.c3(os.com_slot(object, 7), object, a, b).to_i32()` |
| `include_bytes!` | not available: write the bytes as a constant (`mcp/icon.blood`) |

### Things the compiler will tell you otherwise

- Every function that touches the outside world says `needs { os.Host }`, and nothing else. Only `main` and tests write
  `provide { std.Unsafe } { provide { os.Host } { … } }`. Never write `needs { std.Unsafe }`: worker threads can't have it.
- `let x: u64 = 0` for a counter: a literal needs a type. `let` is always mutable; there is no `let mut`.
- No type aliases, no `impl` blocks for methods (`pub fn Device.name(d: Device) -> str`), no arithmetic on `str`.
- A closure can only be written directly in a call. For a local helper write a `priv fn`.
- A closure in the header of `if`, `while`, `for` or `match` needs parentheses around the call. Easier: `let` first.
- `priv fn T.method` is visible in its own file only. For a helper shared between files, write a free `priv fn` or `pub fn`.
- `region`, `recur`, `layer`, `service`, `test`, `view`, `needs` are taken as names.
- In text, `"${a.b}"` needs the braces; `"$a.b"` is `a` followed by `.b`. A dollar sign is `$$`.
- `@derive(Copy)` on a generic struct only copies when its arguments do.
- `@derive(Show)` fails for `Option<[u8; 6]>`; leave `Show` off, or compare in tests with `==`.
- Don't put a `view` in a struct that you also change. Pass it as its own parameter: `fn show(v: View, mut cx: Cx)`.
- `while let Some(x) = stack.pop()` is `while (try stack.pop()).ok() is .Some(x)`.
- `v[i]` reads in place; `v.get(i)`, `Map.get` and `filter` clone. Loop with `for x in v` (borrows).
- `match move made { .Ok(t) => …, .Err(_) => … }` to take owned values out of a `Result`.
- `(try f()).ok()` turns a failure into an `Option`; `f() ?? fallback` gives a default.
- `defer { … }` runs at the end of the block, also on `return`.

## Hubs

A hub is a plain copyable handle to state that lives until the program ends:

```blood
priv struct State { view: NetView = NetView {}, gens: [u64; 4] = [0; 4], visible: Option<Page> = .None, scanning: bool = false }

@derive(Copy)
pub struct NetHub { priv state: os.Global, priv wake: os.Signal, pub waker: os.Waker }

priv fn with<R>(h: NetHub, body: (mut State) -> R from { body }) -> R needs { os.Host } { h.state.with<State, R>(body) }

pub fn NetHub.scan(h: NetHub) needs { os.Host } {
    let start = with(h) { mut s => if s.scanning { false } else { s.scanning = true; true } }
    if start && !h.begin(.Scan) { with(h) { mut s => s.scanning = false } }
}
```

`begin` gives a job to the hub's crew. A thread that sleeps takes it, and only if there is none does a new one start:

```blood
fn NetHub.begin(h: NetHub, move job: Job) -> bool needs { os.Host } {
    let .Some(job) = h.crew.give(move job) else { return true }
    os.launched(std.sys.Thread.spawn(Errand { hub: h, job: move job }, os.named("net-job")) { move e => do_jobs(e.hub, move e.job) })
}
```

- `with` holds a lock: copy data in or out and leave. Never do file, device or network work inside it, and never call a hub
  method inside it (it traps, because it could only wait for itself).
- `hub.sync(mut view)` runs every frame on the UI thread: it compares version counters (`gens`) and copies only the parts that
  changed. Bump a part's counter whenever you change it. `hub.view()` returns a whole copy, for the AI tools.
- `set_visible` is called every frame. Set the worker's `wake` signal only when the answer changed.
- A worker with nothing to do waits on its `Signal`, with a timeout only if time itself matters. **No polling while hidden.**
  (Rust's `net` and `storage` workers sleep 200–250 ms in a loop. Waiting on the signal with the next due time shows the same
  data at the same moments and costs less: do that.)
- `waker.wake()` after a change the user should see now. Routine samples ride the app's own tick, exactly as in Rust.

### Hub methods other parts rely on

All `needs { os.Host }`. `Page` is the area's own enum.

- `net.NetHub`: `new(waker)`, `sync(mut v)`, `view()`, `set_visible(page: Option<Page>)`, `want(page, secs)`, `is_scanning()`, `scan()`,
  `cancel_scan()`, `scan_ports(ip)`, `cancel_ports()`, `ports_scanning(ip)`, `watch(key: str, ip: Option<std.sys.Ipv4Addr>)`,
  `wake(mac) -> Result<(), str>`, `rename(key, name: Option<str>)`, `fetch_public_ip()`, `wifi_scan()`, `close_conn(c) -> Result<(), str>`
- `storage.StorHub`: `new(waker)`, `sync(mut v)`, `view()`, `set_visible(page: Option<Page>, focused: bool)`, `want(page, secs)`,
  `take_notices() -> Vec<Notice>` (`Notice { text, error }`), `refresh_disks()`, `is_analyzing()`, `analyze(root)`, `cancel_analyze()`,
  `with_tree(body: SpaceTree -> R) -> Option<R>`, `with_scan(body: (SpaceTree, u64) -> R) -> Option<R>` (tree and scan number), `recycle_node(seen: u64, id: u32)`, `recycle_now(scan, id, path) -> Result<(), str>`,
  `remeasure_bin()`, `scan_cleanup()`, `run_cleanup(id)`, `run_cleanup_of(id, shown: Option<u64>)`, `set_sense(new)`, `sense_now()`,
  `change_sense(edit: (mut StorageSense) -> ()) -> Result<StorageSense, str>`, `rename_now(root, label) -> Result<(), str>`,
  `eject_now(letter: u8) -> Result<(), str>`, `set_label(root, label)`, `eject(letter)`, `format_dialog(hwnd: u64, letter)`.
  `recycle_node`'s `seen` is `view.space.tree`, which changes with every scan and every removal. Never call the hub inside
  `with_tree` or `with_scan`.
- `gpu.GpuHub`: `new(waker)`, `sync(mut v)`, `view()`, `set_visible(card: bool, page: Option<Page>)`, `want(page, secs)`, `set_interval_ms(ms: u32)`
- `collector.Sampler`: `start(waker)`, `set_interval_ms(ms)` (0 = paused), `refresh_now()`, `take() -> News`,
  `latest() -> Option<(Snapshot, f64)>` (with its age), `loads() -> (Vec<Load>, f64)`, `cpu_past() -> Map<u32, CpuPast>`,
  `interval_ms()`, `give_back(move old: Snapshot)` (hand back the snapshot a newer one replaced: its memory is used again),
  `idle(waker)` (no thread) and `publish(move snap)` for demo data and tests. Call `take()` until its snapshot is `.None`, also on a
  wake while minimized.

## Tests

- No test may change the PC it runs on: no ending of other processes, no Recycle Bin, cleaning, formatting, ejecting or renaming of
  drives, no registry, no closing of connections, no Wake-on-LAN, no public IP. Port such code with care and test its pure parts.
- No test writes to `%APPDATA%`, to the settings of AI apps or to the clipboard. `BLOODBOX_DATA` says where the app keeps its files.
- No real names, paths, addresses or devices in code or tests. Make them up.

# The window and its pages

## How it draws: `gui` is egui 0.33.3 in Blood

The Rust app is drawn by egui, so `app\gui` is a port of the parts of egui, epaint, ab_glyph, egui_glow and winit it uses, with the same
arithmetic in the same order. Same triangles + same glyph pixels + same shader + same blending = the same picture. The sources
are the crates that cargo downloads for Glassbox: egui, epaint, emath, ecolor, egui_glow, egui-winit, eframe, ab_glyph, ab_glyph_rasterizer,
owned_ttf_parser, ttf-parser, winit and glutin. Read the original before you port or use something.

| File | What |
|---|---|
| `gui\geometry, color, io, text_types, tess` | shared types and the tessellator |
| `gui\text\*` | fonts, glyph outlines and rasterizer, atlas, layout, cursors: `gui.Fonts` |
| `gui\platform\*`, `os\window, gl` | the window, OpenGL, input, clipboard, frame timing, pictures of the window: `gui.Window` |
| `gui\ui\*`, `glass.blood`, `netui\widgets.blood` | `gui.Ui`: layers, input state, hit test, focus, animation, scroll areas, text fields, tooltips; the glass kit |

One object does it all: **`mut ui: gui.Ui`** is egui's `Context`, `Ui`, `Painter`, `Memory` and `InputState` in one. It is passed down
to everything that draws. There are no painter objects, no `Arc`, no closures stored for later.

- *Where painting goes* is state of `ui`: `ui.clip: Rect`, `ui.fade: f32` (opacity, 1 = solid), the current layer. A Rust
  `painter.with_clip_rect(r)` becomes: save `ui.clip`, narrow it, paint, put it back. Changing layer: `ui.begin_layer(..)` / `ui.end_layer()`.
- *Where widgets go* is state too: `ui.cursor_rect()` and the space that is left, for `ui.allocate(w, h, sense) -> (Rect, Response)`. Most pages
  place things themselves with `ui.interact(rect, id, sense) -> Response`.
- `Id` is a 64-bit hash: `gui.id("search")`, `id.with("clear")`, `id.with_n(i)`. Two different things never share one.
- `Response` is a plain `Copy` struct with fields, not methods, for what egui calls `hovered()`, `clicked()`, `double_clicked()`,
  `is_pointer_button_down_on()`, `dragged()` …
- Text: `ui.text(at, anchor, s, font, color) -> Rect` for one line; `ui.layout(job) -> Galley` and `ui.galley(at, g)` otherwise (a galley
  has its colours in it).
- Shapes are tessellated straight into the layer's mesh, in paint order. Rust's `painter.add(Shape::mesh(m))` is `ui.begin_mesh()`,
  `ui.vertex(p, c)`, `ui.triangle(a, b, c)`, `ui.end_mesh()`.
- UI code reads the time only from `ui.time` (seconds, `f64`), and ages of things as `ui.time - t` or a hub's own `os.Instant`.
- Springs, `animate_bool_with_time`, scroll easing: same formulas, same clamps, same "settled" test, and the same `request_repaint`. When
  everything has settled there are no frames at all.
- `gui\GUI.md` is the table egui call -> gui call. Read it before you port a page.

`Glassbox` in window text is `brand.NAME`. Everything else is the same characters.

## Pages, and what is behind the desk

Read `pages.blood`, `netui.blood`, `storui.blood`, `gpuui.blood` and `desk.blood` first.

- A page is a namespace such as `netui.devices` with `State` (Rust's `DevicesUi`), `State.new()` which reads its test hooks,
  `toolbar(mut ui, rect, mut st, v, mut cx)` and `body(mut ui, rect, mut st, v, mut cx)`, both `needs { os.Host, desk.All }`. `v` is the
  view (`net.NetView` …), its own parameter because `cx` changes. Split a big page as `netui\devices\map.blood` … in the same namespace.
- `mut cx: pages.Cx` is every tab's `Cx`: `cx.toast(text, error)`, `cx.show_process(pid)`, `cx.is_admin`, `cx.hwnd`, `cx.procs`,
  `cx.proc_name(pid)`, `pages.proc_icon(mut ui, cx, r, pid)`, and `cx.to_net = .Some(.Devices)` for Rust's `cx.goto`.
- **Pages never see a hub.** Rust's `cx.hub.scan()` is `desk.Net.scan()`; there are `desk.Net`, `desk.Stor`, `desk.Gpu`, `desk.Procs` and
  `desk.Pc` (Windows itself: is_admin, double-click time, dates, opening things, the folder picker). They are services: `app.main` provides
  the real hubs (`desk_live.blood`), `app.lab` the made-up PC. So the released program holds no demo data, and the lab opens nothing.
  A page that opens something, or asks for the double-click time or a date, goes through `desk.Pc`, never through `win` or `actions`.
- The analyzed folders: `desk.Stor.tree().with { t => … }`. Call nothing of `desk.Stor` inside.
- A test of a page provides what it needs: `provide { std.Unsafe } { provide { os.Host } { provide { desk.Net.Live(hub) … } { … } } }`.

## Entries

- `app.main` (`main.blood`): the released program. `--mcp` runs the bridge. Test hooks that only pick a page, a size, a pointer script or a
  snapshot work here, as in Rust. No made-up data in it: it would only make the file bigger.
- `app.lab.main` (`lab.blood`): the same program with the demo data (`demo\*.blood`) and the lab protocol. For development, never shipped. Both
  are a few lines around `shell` (`shell.blood`, Rust's `app.rs`).

## The lab protocol: comparing two programs frame by frame

The reference is a copy of the Rust app that speaks this protocol; `app.lab` speaks it too. Then two runs with the same script must give
the same pictures, and `tools\side.py` finds every pixel that differs. `reference\build.ps1` makes the reference from `..\src`,
`reference\lab` and `reference\hooks.patch`; run it again when Glassbox has changed. `tools\bb.ps1 lab` builds the lab, under the name
Glassbox, because the name is in the pictures.

- `GLASSBOX_LAB=<dir>`: turns it on. Off-screen window, no AI server, nothing saved, demo data for every page.
- `GLASSBOX_LAB_STEP=<seconds>` (default 0.016666668): every frame is exactly this long, whatever the clock says. Frames follow each other
  without waiting for the screen. The time of frame `n` is `n * step`; demo data and ages use that clock.
- `GLASSBOX_LAB_SHOTS=0,1,2,30`: these frames are written to `<dir>\f<n>.rgba`: `u32` width, `u32` height (little endian), then the frame
  buffer as premultiplied RGBA, rows from the top. After the last one the program ends with exit code 0.
- `GLASSBOX_LAB_LOG=1`: also `<dir>\frames.txt`, one line per frame: `n vertices indices calls repaint_after`.
- `GLASSBOX_POINTER` works on the lab clock and also takes `down:x,y@t`, `up:x,y@t`, `rclick:x,y@t`, `wheel:x,y,dy@t` (points),
  `key:<egui name>@t`, `text:<letters>@t`, with a key held `ctrlkey`, `shiftkey`, `ctrlwheel` and `shiftwheel`, and for input methods
  `ime:on@t`, `preedit:<letters>@t`, `commit:<letters>@t` and `ime:off@t`.
- `GLASSBOX_LAB_DATA=fresh|empty|error|admin` (comma-separated): the made-up PC just after start, with nothing in it, with errors, as
  administrator. `side.py --states` uses it.
- `GLASSBOX_LAB_SCALE=1.5`: as on a screen scaled to 150 % (`side.py --scale`). `GLASSBOX_LAB_MAXIMIZED=1`: as if the window were maximized.
- `GLASSBOX_LAB_VERTICES=1`: also every corner of every triangle, to find what no pixel shows yet (`side.py --corners`).
- `GLASSBOX_LAB_TEXT=<file>`: a sheet of texts instead of the app, to compare characters.
- In pointer scripts hover before you click far away: a press that also jumps there is a drag to egui.
- What `app.lab` must do to match, frame by frame: `Instant`s are `n * step` rounded to nanoseconds, on a clock that started days earlier;
  GPU demo time is `(n * step).to_f32()`; `predicted_dt` is the step; one point is `GLASSBOX_LAB_SCALE` pixels (1 without it); the window has focus; the time zone is UTC;
  double-click time is 0.5 s. At the start icons come first, then 90 past snapshots (one when `fresh`), and the next at 1.0 s. Call
  `demo.StorSim.advance(t)` every frame. A pointer step is due when `at <= (n * step)` as `f32`; hover, wheel and text let further due steps run
  in the same frame, click, down, up and key end it, and the release of a click or key comes first in the next frame.
- `python -I tools\side.py run|all|motion|pages|scripts` compares; exit code 0 same, 1 different, 2 a program failed. `tools\same.py`
  proves the Rust and Blood demo data are equal: run it after every change to `app\demo`.
- All the other `GLASSBOX_…` hooks (tab, page, size, selection …) work as always.
