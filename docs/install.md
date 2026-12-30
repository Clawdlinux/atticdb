# Install, update and uninstall

## Install

With Homebrew on macOS and Linux:

```sh
brew install clawdlinux/tap/atticdb
```

Or with the release installer on macOS and Linux:

```sh
curl -fsSL https://github.com/Clawdlinux/atticdb/releases/latest/download/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"   # also add this line to ~/.zshrc or ~/.bashrc
```

The installer puts `atticdb` in `~/.local/bin` and checks the download against the release's `SHA256SUMS`. It never uses sudo or edits your shell files.
A minor release ships on the 1st of each month, and a patch release each Monday when main has changes. The latest is the default.
Set `ATTICDB_VERSION=0.1.0` to pin a release, `ATTICDB_INSTALL_DIR` to install elsewhere, or `ATTICDB_DOWNLOAD_BASE` for a mirror.

On Windows x86_64, download `atticdb-x86_64-pc-windows-msvc.zip` and `SHA256SUMS` from the [latest release](https://github.com/Clawdlinux/atticdb/releases/latest).
Check the zip, then put `atticdb.exe` in a folder on your PATH. In PowerShell:

```powershell
(Get-FileHash .\atticdb-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()   # must match SHA256SUMS
Expand-Archive .\atticdb-x86_64-pc-windows-msvc.zip "$env:LOCALAPPDATA\Programs\atticdb"
$env:PATH += ";$env:LOCALAPPDATA\Programs\atticdb"   # this session only. Add it to your user PATH too
atticdb setup
```

`install.sh` doesn't run on Windows.

From source, with Rust installed:

```sh
cargo install --git https://github.com/Clawdlinux/atticdb atticdb --locked   # puts atticdb in ~/.cargo/bin
```

The downloads badge counts release archive downloads. Our own install tests are left out. A daily workflow updates it.

## Where to run it

macOS, Linux and Windows x86_64. Release binaries cover macOS and Linux on x86_64 and arm64, and Windows on x86_64. The Linux ones are static, so any distro works. Then `atticdb setup` connects it to VS Code, Copilot CLI, Claude Code, Codex, Gemini CLI, Antigravity, Claude Desktop, Cursor and Windsurf.
Claude Desktop runs only on macOS and Windows, so Linux can't connect it.
On Windows, Codex gets only its MCP entry for now ([#142](https://github.com/Clawdlinux/atticdb/issues/142)). On Windows, Claude Code 2.1.139 or later is needed for the hook. Durability there is weaker, as Windows has no directory fsync. [Windows](../crates/atticdb/README.md#windows) lists what differs.

Keep the data directory on a local disk. Every ack waits for a sync, so that disk sets your write latency.
[Where to keep the data directory](../crates/atticdb/README.md#where-to-keep-the-data-directory) lists the disks we tested and the ones to avoid.

## Updating

`atticdb doctor` and `atticdb setup` check for a new release at most once a day. When one is out, they end with:

```
AtticDB 0.4.0 is out (you have 0.3.0). Run: atticdb upgrade
```

The notice never changes their exit code. A failed check prints nothing, and the next try waits 1 h.
The server AtticDB starts for you checks too, in the background, through the same daily cache.
Your agent sees the notice at chat start, in the AtticDB memory block. The hook reads the cache only, so it never waits on the network.
The hook, `atticdb mcp` and the other commands never check.

```sh
atticdb upgrade                   # shows the plan, then asks
atticdb upgrade --yes             # doesn't ask. Needed when stdin is not a terminal
atticdb upgrade --version 0.3.0   # installs this release, even an older one
atticdb upgrade --auto on         # the server installs each new release on its own
atticdb upgrade --auto off        # back to asking
```

Auto-upgrade is off until you turn it on. With it on, the server runs `atticdb upgrade --yes` within a day of a new release.
Its output goes to `upgrade.log` in the home. It runs on macOS and Linux only, and never for a `+dev` build.

It runs the new release's own `install.sh`, which checks the download against `SHA256SUMS`.
The old binary stays beside the new one as `atticdb.prev`.
Then it stops the running server and runs `atticdb doctor` from the new binary, which starts the new server.
It stops the server only after the server proves it serves this home's store. Else it says to stop it by hand.
The plan always warns that a release may change the store format. Then the old binary can't open the store after the first write.
With an older `--version`, the plan warns instead. The older binary may not open a store a newer release wrote.
A home with 16 MiB segments is one: releases before `segment_mib` refuse its config and its segments (D106).

To roll back with the default install dir:

```sh
mv ~/.local/bin/atticdb.prev ~/.local/bin/atticdb
```

Then stop the server as in [Uninstall](#uninstall) step 2. The next AtticDB call starts the old one.
Each upgrade replaces `atticdb.prev`. A failed upgrade keeps the earlier one.

To turn the daily check off, set `ATTICDB_NO_UPDATE_CHECK` to any value but empty or `0`.
Any `CI` variable, even an empty one, turns it off too.
Builds from source, whose version ends in `+dev`, still check but never print the notice.
`atticdb upgrade` ignores the off switches, since you asked. With `--version` it doesn't check at all.

What's sent: 1 `GET` to `https://api.github.com/repos/Clawdlinux/atticdb/releases/latest`, by `curl` with a 3 s limit.
It carries no token, no ID and no data about you. GitHub sees your IP address, as for any download.
curl runs with `-q`, so your `~/.curlrc` doesn't apply.
The answer is cached in the home as `update-check.json`.

If cargo built `atticdb` from source, `upgrade` prints the `cargo install` command to run instead. A release binary you put in `~/.cargo/bin` upgrades as usual. If Homebrew did, it prints `brew upgrade atticdb`.
Neither runs anything. On Windows, `upgrade` prints the manual steps, as in Install above.

## Uninstall

1. Run `atticdb disconnect <app>` for each app you connected: `copilot`, `vscode`, `claude-code`, `codex`, `gemini`, `antigravity`, `claude-desktop`, `cursor` or `windsurf`. It removes only what setup added.
2. Stop the background server. Its pid is in the `LOCK` file in the data folder. The data folder is `~/Library/Application Support/atticdb` on macOS and `~/.local/share/atticdb` on Linux.

   ```sh
   cat ~/Library/Application\ Support/atticdb/data/LOCK   # macOS. Linux: ~/.local/share/atticdb/data/LOCK
   kill <pid>                                             # the number after pid=
   ```

3. Remove the binary and the data folder. The data folder holds all your memory, so this deletes it for good.

   ```sh
   rm ~/.local/bin/atticdb                         # or: cargo uninstall atticdb
   rm -f ~/.local/bin/atticdb.prev ~/.local/bin/atticdb.prev.old   # left by atticdb upgrade
   rm -rf ~/Library/Application\ Support/atticdb   # macOS
   rm -rf ~/.local/share/atticdb                   # Linux
   ```

If you set `ATTICDB_HOME`, that is the data folder. On Linux with `XDG_DATA_HOME` set, it is `$XDG_DATA_HOME/atticdb`. If you set `ATTICDB_INSTALL_DIR`, the binary is there.
