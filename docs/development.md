# How Glassbox works inside

For people who want to change it. [CONTRIBUTING.md](../CONTRIBUTING.md) says how to send a change.

## The parts

Glassbox is one program in Rust, drawn with [egui](https://github.com/emilk/egui) (eframe with OpenGL).

| Where in `src` | What |
|---|---|
| `main.rs`, `app.rs` | the start, the window, the Processes tab, and what ties the tabs together |
| `glass.rs` | the look: glass, rims, glow, buttons, sliders, small charts, the accent colours |
| `collector.rs`, `tasks.rs`, `win.rs` | processes and system load; process families and ending them; small Windows helpers |
| `net/`, `storage/`, `gpu/` | what reads and changes the PC, each behind a hub (below) |
| `netui/`, `storui/`, `gpuui/`, `mcpui/` | the pages of those tabs; `netui/widgets.rs` holds what all pages share |
| `mcp/` | the server for AI apps: `tools/` is what they can do, `connect/` sets apps up with one click ([more](mcp.md)) |
| `snap.rs` | pictures of its own window |

### Hubs

`NetHub`, `StorHub` and `GpuHub` own the threads that do the work. They keep the window quick and the PC quiet:

- `app.rs` tells every hub in every frame what is on screen (`set_visible`). While nothing it feeds is on screen, a hub sleeps. A minimized
  window shows nothing.
- Hubs publish finished snapshots (`Arc`), and pages only read them. The window's thread never waits for a disk, the network or Windows.
- A worker asks for a new frame only if something notable changed. Animations come to rest and stop.
- When an AI app asks for data, `want(page, time)` keeps the hub working for a few seconds, whatever tab is shown (`demand.rs`).
- `collector.rs` is not a hub: it reads processes and load all the time, also while the window is minimized.

### Pages

Each page has `toolbar(ui, rect, st, cx)` and `body(ui, rect, st, cx)`. `Cx` carries the snapshot, what the page wants done, and the way to
other pages.

### Doing harm, and not doing it

- The guards are in the backend, so buttons and AI apps go through the same ones: `tasks.rs` for processes, `storage/actions.rs` and
  `storage/cleanup.rs` for files.
- Buttons that destroy something need a second click, and that one counts only after the time of a double-click (`confirm_min`).
- In `mcp/tools`, whatever changes the PC goes through `cx.ask(...)`, which asks the user as their access level says. Never act before it.
- The release build ends on a panic, on any thread. So never `unwrap`, index or slice what comes from outside: the network, files, other
  programs, AI apps.
- Where `mcp/connect` edits another app's settings file, it changes only its own entry, proves that before it writes, and writes all or
  nothing.

## Building and testing

`cargo build --release` and `cargo test --release` are all you need. `env.ps1` is a convenience: dot-source it (`. .\env.ps1`) and
everything that cargo writes stays in this folder.

Use it for every program that you give to others. Without it, the exe contains the name of your Windows account (Rust writes the paths of
source files into its error messages), and it doesn't start on a PC without Microsoft's Visual C++ runtime.

These tests are ignored unless you ask for them with `-- --ignored`:

| Test | What it does |
|---|---|
| `live`, `idle_cost` in `gpu/mod.rs` | read the real graphics cards; run them with `--nocapture` after changing the GPU backend |
| `this_pc_in_memory_only` in `mcp/connect/tests.rs` | reads the settings of the AI apps on this PC and changes them in memory only |
| `identical_round_trip` in `storage/sense.rs` | **writes** this PC's Storage Sense settings back, unchanged |
| `recycles_end_to_end` in `storage/mod.rs` | **moves** files it makes in `GLASSBOX_TEST_DIR` to the Recycle Bin |

`GLASSBOX_TEST_SCRATCH` moves the folder in which tests make their files.

### Pictures

If PowerShell refuses to run scripts, allow them for this window: `Set-ExecutionPolicy -Scope Process Bypass`.

```powershell
.\tools\snap.ps1 -Exe .\target\release\glassbox.exe -Out $env:TEMP\gpu.png -Tab gpu -Size '1000,700' -After 8 -Extra @{ GLASSBOX_GPU_DEMO = '1' }
```

`snap.ps1` starts Glassbox off-screen, lets it take a picture of itself and closes it. Put the size in quotes. Unless a page is in a demo
mode, the picture shows your own PC: keep it to yourself. The pictures in `docs/images` come from `bloodbox/tools/pictures.py` and show a
made-up PC. (It needs Python with numpy and Pillow, and the program that `bloodbox/reference/build.ps1` builds.)

### What it costs

Start Glassbox with `GLASSBOX_FPSLOG` set to a file, wait 20 seconds, then compare its CPU time over at least 30 seconds. At the normal
refresh of one second a window that nobody touches draws about 10 frames in 5 seconds and uses 1 to 2 % of one core. Twice as many frames
mean that something asks for frames it doesn't need. Don't measure with `snap.ps1`: it draws all the time.

## Test hooks

Environment variables, read once at the start.

Test runs use your real `%APPDATA%\Glassbox`: a click on a slider changes your look, and a scan adds devices. Set `APPDATA` to a scratch
folder to keep them apart.

| Variable | What it does |
|---|---|
| `GLASSBOX_OFFSCREEN=x,y` | opens the window at that place, for example `-6000,60`. Off-screen and picture runs serve no AI apps, unless `GLASSBOX_MCP_DIR` is set |
| `GLASSBOX_SIZE=w,h` | the size of the window, at least 780×520 |
| `GLASSBOX_SNAPSHOT=<png>`, `…_AFTER=<seconds>`, `…_EXIT=1` | takes a picture, then ends (what `snap.ps1` uses) |
| `GLASSBOX_TAB=network\|storage\|gpu\|ai` | the tab to start with |
| `GLASSBOX_NETPAGE=overview\|devices\|connections\|interfaces` | the page of the Network tab |
| `GLASSBOX_STORPAGE=overview\|disks\|space\|cleanup` | the page of the Storage tab |
| `GLASSBOX_GPUPAGE=overview\|processes` | the page of the GPU tab |
| `GLASSBOX_POINTER='hover:x,y@secs;click:x,y@secs'` | moves and clicks by itself, in order of time. **The clicks are real** |
| `GLASSBOX_SELECT=<pid or name>`, `GLASSBOX_VIEW=tree`, `GLASSBOX_SETTINGS_OPEN=1` | Processes: a selection, the tree, the appearance panel |
| `GLASSBOX_GPU_DEMO=1` | made-up graphics cards |
| `GLASSBOX_GPU_SCENARIO=one\|three\|long\|error\|reading\|nogpu\|nan\|idle\|measuring\|noprocs` | with the demo: a special state |
| `GLASSBOX_GPU_PIDS=1`, `GLASSBOX_GPUSEL=<index>` | with the demo: PIDs of real apps; with or without it: the card to select |
| `GLASSBOX_CONN_VIEW=apps`, `GLASSBOX_CONN_FILTER=active\|listening\|udp`, `GLASSBOX_CONN_SEARCH`, `GLASSBOX_CONN_SELECT` | Connections |
| `GLASSBOX_DEVVIEW=map`, `GLASSBOX_DEVSELECT`, `GLASSBOX_DEVHOVER`, `GLASSBOX_DEVSEARCH`, `GLASSBOX_DEVRENAME=1` | Devices |
| `GLASSBOX_NETIF_ALL=1`, `GLASSBOX_NETIF_EXPAND=<name or number>`, `GLASSBOX_NETIF_WIFI=1` | Interfaces |
| `GLASSBOX_STORSEL=<letter>`, `GLASSBOX_DISKSEL=<number>`, `GLASSBOX_GLYPHS=1` | Storage: a drive, a disk, all symbols on one page |
| `GLASSBOX_CLEANUP_SELECT=<id>`, `GLASSBOX_CLEANUP_EXPAND=<id,id>` | Cleanup |
| `GLASSBOX_SPACE_ANALYZE=<path>`, `…_DRILL`, `…_SELECT`, `…_HOVER`, `…_VIEW=folders\|files\|types`, `…_PICK=1`, `…_THREADS=<n>` | Space |
| `GLASSBOX_SPACE_CONFIRM=1` | Space: shows "Move to Recycle Bin" ready for its second click. **For pictures only: never click then** |
| `GLASSBOX_MCP_DEMO=<words>` | AI: made-up apps and requests, nothing is served. `1`, `quiet`, `empty`, `many`, `files`, `permanent`, `off`, `starting`, `elsewhere`, `failed`, `look`, `full`, `admin` |
| `GLASSBOX_MCP_DIR=<folder>`, `GLASSBOX_MCP_PORT`, `GLASSBOX_MCP_HOME=<folder>` | AI: really serves in a test, with its own key, port, and folder in which "Connect" looks for apps |
| `GLASSBOX_FPSLOG=<file>`, `GLASSBOX_FRAMELOG=<file>` | frames drawn, every 5 seconds or every second |
| `GLASSBOX_PROFILE=<file>`, `GLASSBOX_DUMP=<file>` | how long collecting takes; every process with user, path and command line, then the busiest ones. **Private: don't post it** |

To test the AI server without touching your own settings, set `GLASSBOX_MCP_PORT` to a free port, and `GLASSBOX_MCP_DIR`,
`GLASSBOX_MCP_HOME` and `APPDATA` to scratch folders, for the window and for `glassbox.exe --mcp`. Without `GLASSBOX_MCP_HOME`, "Connect" in a
normal window changes the settings of your real AI apps.
