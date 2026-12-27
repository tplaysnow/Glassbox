# Security

Glassbox can end processes, delete files and close connections, and it lets AI apps ask for that. So we want to hear about every way
around its rules.

## Report a problem

Please don't open a public issue. Go to the **Security** tab of this repository and choose **Report a vulnerability**: only you and the
maintainers can read it. If you can't find that button, send a maintainer a direct message on [Discord](https://discord.gg/Qc45yUwCeu). Say how it can be repeated, what someone could do with it, and which commit you used.

We'll answer as soon as we can, keep you informed, and name you in the fix if you like. This is a small project without a bounty.

Until version 1 is out, only the newest code is looked after.

## What we rely on

- The AI server listens only on `127.0.0.1` and only while Glassbox is open. Without the key it does nothing but say that Glassbox is open.
  The key is in `%APPDATA%\Glassbox\mcp.ini`, which only your Windows account and administrators can read. Requests from websites are
  refused, even with the key.
- When Glassbox asks you, only a click in its window answers. What the user sees there must be what happens.
- What comes from the network, from other programs or from file names is data: it must never end the app or be taken for a command.
- Cleanup and "Move to Recycle Bin" never follow links out of the folder, and refuse folders that Windows or the user's profile needs.

A hole in one of these is a security problem. Not among them: another program that already runs with your rights. It can do what you can,
with or without Glassbox. It can also read the key, or start `Glassbox.exe --mcp`, which uses it.
