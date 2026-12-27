# Glassbox

A lightweight task manager with a liquid-glass look. It shows what your PC is doing, what is on your network, what
fills your drives and what your graphics card is up to, and it lets you do something about it.

![The Processes tab: cards for CPU, GPU, memory, disk and network above a list of processes, with details of one beside it](docs/images/processes.webp)

**[Download Glassbox for Windows 11](https://github.com/tplaysnow/Glassbox/releases/latest)**: `Glassbox.exe` is the whole program. It needs no
installation and no administrator rights. It isn't signed, so Windows may warn you the first time: choose "More info" and "Run anyway". Or
[build it yourself](#build-it).

## What it does

- **Processes**: live CPU, GPU, memory, disk and network use, every process as a list or a tree, details, search, and "End task".
- **Network**: your connection and its response times, the devices around you, which app talks to which address, and your adapters.
- **Storage**: drives and their health, what is taking up the space, and a cleanup that shows you first what it would remove.
- **GPU**: load per engine, memory, temperature, power and clocks of every graphics card, and what each app uses.
- **AI**: your own AI apps can use Glassbox while it is open, and you decide what they may do. [How that works](docs/mcp.md).

It runs on little: the Network, Storage and GPU tabs collect only while you look at them or an AI app asks. Only the list of processes and
the load of the PC are read all the time, normally once a second.

| | |
|---|---|
| ![A map of the devices on a home network around the router](docs/images/network.webp) | ![A ring chart of the folders on drive C: beside a list of them by size](docs/images/storage.webp) |
| ![The GPU tab: load, memory, temperature, power, clocks and engines of a graphics card](docs/images/gpu.webp) | ![An AI app asks to end a process; the buttons are Don't allow, Always allow and Allow](docs/images/ai.webp) |

The pictures show the real app with a made-up PC.

## Build it

You need Windows 11, [Rust](https://rustup.rs) 1.88 or newer, and Visual Studio's "Desktop development with C++" (the Build Tools are
enough). In the folder of this repository:

```powershell
cargo build --release
.\target\release\glassbox.exe
```

Some things, such as ending another user's process, work only when it runs as administrator, and Glassbox says so when that matters.
To give your exe to others, build it as [docs/development.md](docs/development.md#building-and-testing) describes.

## What it saves and sends

Glassbox has no telemetry, no account and no update check.

In `%APPDATA%\Glassbox` it saves its look, the devices it found on your networks (hardware address, names, when it first and last saw
them), and the settings and key of its AI server. If you connect an AI app with one click, it adds itself to that app's settings, and
"Disconnect" takes it out again.

It uses the network only for what it shows:

- Opening the **Network** tab looks for devices on your own network. It tries every address, asks the devices it finds for their names, asks
  your DNS server too, and tries a few common ports. **Devices** looks again every three minutes while it is open.
- **Network > Overview** pings your router, your DNS server and `1.1.1.1` to measure response times. **Devices** pings the device you select.
- **Network > Connections** asks your DNS server for the names behind the addresses your apps talk to.
- **Network > Interfaces** looks once for Wi-Fi networks nearby.
- Your public IP address is looked up at `api.ipify.org` or `icanhazip.com`, only when you click "Show" or an AI app asks for it. Glassbox
  doesn't ask you first when an AI app does.

An AI app that asks about your network starts the same things, whatever tab is open.

What an AI app does with what it reads in Glassbox is up to that app.

## macOS and Linux

They are planned, and nothing works there yet. Windows 11 comes first.

## Bloodbox

[`bloodbox`](bloodbox/README.md) is the same app written again in the language Blood, as an experiment: it has to match Glassbox pixel for
pixel. If you want to use or change Glassbox, you don't need it.

## Help out

Faults and ideas are welcome in the issues. [CONTRIBUTING.md](CONTRIBUTING.md) says how to help with code, and
[docs/development.md](docs/development.md) how the program works inside. Please report security problems
[in private](SECURITY.md). You can also talk to us on [Discord](https://discord.gg/Qc45yUwCeu).

## License

Glassbox is free software under the [GNU General Public License, version 3](LICENSE). It comes without any warranty.
[THIRD-PARTY.md](THIRD-PARTY.md) names the work of others that it contains.
