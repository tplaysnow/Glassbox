# Bloodbox

Bloodbox is [Glassbox](../README.md), the liquid-glass task manager for Windows, written again in [Blood](https://blood-lang.org).
It looks, moves and behaves like the Rust original: the same pages, words, numbers and animations, about half the size.

Glassbox stays the original. When the two differ, that is a bug in Bloodbox, unless this page says otherwise.

## What it does

- **Processes**: live cards for CPU, GPU, memory, disk and network; a list or tree of everything that runs, with details, search and "End task".
- **Network**: overview, the devices around you, connections by app, and your network adapters.
- **Storage**: overview, disk health and partitions, what takes up space, and cleanup.
- **GPU**: every graphics card with its engines, memory and sensors, and what each app uses.
- **AI**: your own AI apps can use Bloodbox while it is open, and you decide what they may do. [How it works](../docs/mcp.md).

Bloodbox and Glassbox can run side by side. Bloodbox keeps its own settings in `%APPDATA%\Bloodbox`. Until it has any, it starts with
the look and device names saved by Glassbox, which it only reads.

## Build it

You need Windows 11 (64-bit), Blood 0.0.23, LLVM, and Visual Studio's C++ tools with a Windows SDK. Extract Blood so that
`.blood\toolchain\bin\blood.exe` is there, or set `BLOOD_HOME` to the folder that holds its `bin`. `env.ps1` finds the rest. Everything that
gets built stays in this folder. In the `bloodbox` folder:

```powershell
Set-ExecutionPolicy -Scope Process Bypass   # if PowerShell refuses to run scripts
.\tools\build.ps1            # check, test and build: out\Bloodbox.exe
.\tools\build.ps1 -NoTests   # only check and build
```

`out\Bloodbox.exe` is the whole program. It runs on processors without AVX2, too, and needs nothing that Windows doesn't
bring along. The [releases](https://github.com/tplaysnow/Glassbox/releases/latest) have it ready to run.

## How we know that it is the same

`app.lab.main` is Bloodbox with a made-up PC and a clock that a script controls. `reference\` gives a copy of Glassbox the same
made-up PC and clock. `tools\side.py` runs both and compares every pixel of the frames it picks, for every page at three window sizes and
for scripted pointer and key actions, at any scaling of the screen.

```powershell
python -m pip install numpy pillow
.\reference\build.ps1             # Glassbox with the made-up PC (needs Rust, see ../docs/development.md)
.\tools\bb.ps1 lab                 # Bloodbox with it: out\lab.exe
python -I tools\side.py pages      # what it can compare
python -I tools\side.py all        # every page
python -I tools\side.py motion     # every animation and pointer script
python -I tools\side.py all --scale "1.25;1.5;2"   # as on a screen scaled to 125, 150 and 200 %
.\tools\compare.ps1                # CPU, memory, threads and size of both programs, measured at the same time
```

`compare.ps1` needs only the two finished programs.

## Where things are

| Folder or file | What it holds |
|---|---|
| `app\main.blood`, `app\shell.blood`, `app\shell\` | the start of the program and the window: title bar, tabs, settings, notices |
| `app\gui\` | the toolkit: egui's layout, text, shapes and OpenGL drawing in Blood (`GUI.md` lists its calls) |
| `app\glass.blood`, `app\glass_controls.blood` | the glass look and its controls |
| `app\procui`, `netui`, `storui`, `gpuui`, `mcpui` | the pages |
| `app\collector`, `net`, `storage`, `gpu` | what reads the PC, on threads of their own |
| `app\mcp\` | the server for AI apps, its tools and the questions to the user |
| `app\desk.blood`, `desk_live.blood`, `desk_runner.blood` | what lies between the pages and the PC, so that tests and the lab can put a made-up PC there |
| `app\demo\`, `app\lab.blood` | the made-up PC and the lab; not in the released program |
| `app\os\` | calls to Windows |
| `reference\` | what turns Glassbox into the program that the lab is compared with: `lab\` and `hooks.patch` |
| `tools\` | building, the icon, comparing and measuring |

[PORTING.md](PORTING.md) explains the rules of the port, and what to know before changing something.

## License

Bloodbox is free software under the [GNU General Public License, version 3](../LICENSE), like Glassbox.
[THIRD-PARTY.md](THIRD-PARTY.md) names the work that it builds on.
