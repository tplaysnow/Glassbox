# Helping with Glassbox

Thank you for wanting to help. You don't have to write code: a clear report of a fault is worth a lot.

## Reporting a fault

Open an issue and pick "Something is wrong". Say what you did, what you saw and what you expected, and which Windows version you have.

Pictures of Glassbox can show your user name, your devices, addresses and programs. Look at a picture before you post it, and cover what
you don't want to share. Security problems go [through a private report](SECURITY.md), not into an issue.

## Changing something

For anything bigger than a small fix, open an issue first, so that nobody works for nothing.

1. Build and test as below. There must be no warnings and no failed tests.
2. Look at what you changed, in the smallest window (780×520), the normal one (1200×780) and a large one (2200×1200).
3. Open a pull request that says what changes for the user, with a picture if it can be seen.

```powershell
cargo build --release
cargo test --release
```

A few tests are ignored on purpose, because they need a real graphics card, change a Windows setting or move files to the Recycle Bin.
[docs/development.md](docs/development.md) explains them, how the program is built up, and how to take pictures without showing your own PC.

## What we care about

- **It never gets in the way.** An open window that nobody touches uses about 1 to 2 % of one core. Collect nothing that nobody looks at,
  and ask for a new frame only when something changed.
- **It never harms.** Whatever deletes or ends something asks first, and refuses what Windows needs. AI apps also have to ask before they
  change anything on the PC, unless the user gave them full access.
- **It speaks plainly.** Say what is happening and what the user can do, not which error code came back.
- **It looks like one app.** Use what is in `glass.rs` and `netui/widgets.rs` instead of new colours and shapes.
- **It stays small.** Ask before you add a dependency.
- **Small changes stay small.** Please don't run `cargo fmt` over existing files: the code isn't formatted with it. Follow the style around
  your change.
- **No private data.** Tests, comments and pictures use made-up names and addresses, never those of a real PC.
- **It can move to other systems.** Calls to Windows belong in the backend (`win.rs`, `collector.rs`, `net`, `storage`, `gpu`), not in the
  pages.

## License of your work

Glassbox is under the [GNU General Public License v3.0](LICENSE). By sending a change you agree that it is published under the same
license, and you confirm that you may do so. If you take code or data from elsewhere, say where it is from and under which license.
