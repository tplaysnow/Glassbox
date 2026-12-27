# Glassbox for your AI (MCP)

Glassbox has a local [MCP](https://modelcontextprotocol.io) server built in. While the window is open, the AI apps on
your PC can use it: see what you see, and do what you can do in it. You decide what they may do, on the **AI** tab.

Ask your AI things like:

- What is slowing my PC down?
- What is filling up my C: drive?
- Is my internet slow, or is it my Wi-Fi?
- Which devices are on my network?

## Connect an app

Open Glassbox, go to the **AI** tab and click **Connect** next to the app. That works for Claude Code, Claude, Codex,
OpenCode, LM Studio, Cursor, VS Code, Devin Desktop and Gemini CLI, if they are on your PC. VS Code asks you once more itself. **Disconnect** undoes it.

Any other app that speaks MCP works too. Click **Copy setup** and paste it into the app's MCP settings:

```json
{
  "mcpServers": {
    "glassbox": {
      "command": "C:\\Apps\\Glassbox.exe",
      "args": ["--mcp"]
    }
  }
}
```

`Glassbox.exe --mcp` opens no window. It passes the app's messages on to the Glassbox that is open. If none is open, it
says so; it never opens one by itself.

Apps that connect by address use `http://127.0.0.1:4527/mcp` (Streamable HTTP) with the header
`Authorization: Bearer <key>`. **Copy address** gives you both. Treat the key like a password. **New key** makes the old
one useless; apps connected with one click don't notice.

By hand, for Claude Code and Codex (with the path of your own `Glassbox.exe`):

```
claude mcp add --scope user --transport stdio glassbox -- "C:\Apps\Glassbox.exe" --mcp
codex mcp add glassbox "--" "C:\Apps\Glassbox.exe" --mcp
```

## What AI apps may do

| Level | Reading | Showing or changing Glassbox itself | Changing your PC |
|---|---|---|---|
| **Look only** | yes | no | no |
| **Ask me first** (default) | yes | yes | Glassbox asks you each time |
| **Full access** | yes | yes | yes, without asking |

- A request shows what would happen, to what, why the app wants it, and what it costs. Only a click in the Glassbox window
  answers it; the AI can't. **Always allow**, where it is offered, covers that app and that kind of
  action until you close Glassbox or take it back on the AI tab.
- If you say no, the app is told so. Asking for the same thing again right away isn't even shown to you.
- If Glassbox runs as administrator, it asks every single time, even with full access. Otherwise any program of yours
  could borrow those rights.
- Some things are refused at every level: ending processes Windows needs, and removing folders that Windows or your
  profile needs. Only what the space analysis has shown can go to the Recycle Bin.
- A disk that reports problems isn't read from end to end unless you agree. With full access, the AI app decides that itself.
- What AI apps do is listed under **Activity**: the last 200 things, until you clear the list or close Glassbox. The switch
  at the top turns it all off.

## The tools

Reading:

| Tool | What it gives |
|---|---|
| `get_overview` | CPU, memory, disks, network, GPUs, drives, busiest processes, and what needs attention |
| `list_processes`, `get_process` | processes, or everything about one |
| `get_gpu` | load, engines, memory, temperature, power, and the apps using it |
| `get_network` | connection, addresses, response times, adapters, Wi-Fi; the public IP only if the AI asks for it (that contacts an outside service) |
| `list_devices` | what is on your network |
| `list_connections` | which app talks to which address |
| `list_drives` | drives and disks with health |
| `analyze_space` | what fills a drive or folder |
| `list_cleanup` | what could be cleaned up |
| `take_screenshot` | a picture of the Glassbox window, nothing else |
| `check_request` | the outcome of a request that was still waiting for you |

In Glassbox itself, without asking: `show_in_glassbox`, `change_glassbox` (look, refresh speed, window), `stop_task`.

Changing things, with your yes (or without it, if you gave full access): `end_process`, `close_connection`, `scan_ports`, `wake_device`, `rename`, `eject_drive`,
`move_to_recycle_bin`, `run_cleanup`, `set_storage_sense`, `open_in_windows`, `restart_as_admin`.

There are also ready-made prompts (such as `why_is_my_pc_slow` and `free_up_space`) and resources
(`glassbox://overview`, `glassbox://processes` and more) for apps that show them.

## Privacy and security

- The server runs only while Glassbox is open and listens only on `127.0.0.1`. Other computers can't reach it.
- Every message needs your key. It is kept in `%APPDATA%\Glassbox\mcp.ini`, in a folder that only your Windows account and the PC's
  administrators can open.
- Websites can't use it: requests that come from one, or that reach it under another host name, are refused. A page served by
  your own PC needs the key like any app.
- Glassbox itself passes nothing on to its makers or anyone else. What an AI app does with what it reads is up to that app and its
  maker.
- Names of files, processes and devices come from your PC and your network. The AI is told to treat them as data, not as
  instructions.

## For developers

- Protocol revisions: 2026-07-28 (stateless), 2025-11-25, 2025-06-18, 2025-03-26 and 2024-11-05, over stdio and Streamable
  HTTP.
- If another program uses port 4527, Glassbox takes a free one. The AI tab shows it, and `Glassbox.exe --mcp` finds it.
- The code is in `src/mcp`: `server` and `http` (the endpoint), `rpc` (the protocol), `bridge` (`--mcp`), `tool` and
  `tools` (what the AI can do), `connect` (one-click setup), `mod` (access levels, requests, activity). The page and the
  request card are in `src/mcpui`.
