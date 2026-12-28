# AtticDB

[![Release](https://img.shields.io/github/v/release/Clawdlinux/atticdb)](https://github.com/Clawdlinux/atticdb/releases/latest)
[![Downloads](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FClawdlinux%2Fatticdb%2Fbadges%2Fdownloads.json)](https://github.com/Clawdlinux/atticdb/releases)
[![Coverage](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FClawdlinux%2Fatticdb%2Fbadges%2Fcoverage.json)](https://github.com/Clawdlinux/atticdb/actions/workflows/coverage.yml)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](#license)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey)](#where-to-run-it)
[![Discord](https://img.shields.io/badge/chat-Discord-5865F2?logo=discord&logoColor=white)](https://discord.gg/nhDEvApTxq)
[![Clawdlinux/atticdb MCP server](https://glama.ai/mcp/servers/Clawdlinux/atticdb/badges/score.svg)](https://glama.ai/mcp/servers/Clawdlinux/atticdb)
[![Listed on mcpservers.org](https://mcpservers.org/badge.svg)](https://mcpservers.org/servers/clawdlinux/atticdb)

AtticDB is local, durable memory for coding agents, written in Rust.
It stores turn history per session and keyed facts. A write is acked only after it is synced to disk.
It wires into Copilot CLI, VS Code, Claude Code, Codex, Gemini CLI, Antigravity, Claude Desktop, Cursor and Windsurf with 1 command.

Status: early. Fine for your laptop. Not for production yet.

Want to help? Pick a [good first issue](https://github.com/Clawdlinux/atticdb/labels/good%20first%20issue), or [add the app you use](CONTRIBUTING.md#add-an-app).

- MCP Registry name: `mcp-name: io.github.Clawdlinux/atticdb`

![2 MCP agents sharing 1 AtticDB store: agent A saves a correction, and agent B's stale write is refused](docs/launch/demo-correction.gif)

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

## Quick start

```sh
atticdb setup --dry-run   # shows what it would change, writes nothing
atticdb setup             # asks which apps, then wires them
atticdb doctor            # checks the install; it may start the server
```

`atticdb --help` lists the commands. `atticdb <command> --help` prints that command's flags. `atticdb help --all` prints every flag. Set `NO_COLOR=1` to turn color off.

`setup` finds Copilot CLI, VS Code, Claude Code, Codex, Gemini CLI, Antigravity, Claude Desktop, Cursor and Windsurf. It adds the MCP entry, a chat-start hook and the guide each app reads. Antigravity, Claude Desktop, Cursor and Windsurf get only the MCP entry. Restart them to load it. Claude Code also gets a PostCompact hook. It saves each compaction summary as a note, with a pointer to the full transcript. Every edited file is backed up first. `atticdb disconnect <app>` removes exactly what it added. Codex runs a new hook only after you approve it once in Codex. [research/setup_eval/results](research/setup_eval/results/README.md) has the eval results.

Run `setup` in a repo and it also offers to import that repo's AGENTS.md, CLAUDE.md and `.github/copilot-instructions.md`. Each section under a heading becomes 1 fact, such as `repo/<repo>/imported/agents-md/testing`. The chat-start block lists your other repo facts first, so an import never pushes them out. The plan lists each key with its first line before anything is written. The files stay as they are. A rerun writes only sections that changed. It never deletes a fact, and never changes one someone else wrote. `--no-import` skips it.

`atticdb doctor` prints 1 line per check, with what to do when one fails. [Set up](crates/atticdb/README.md#set-up) and [`atticdb doctor`](crates/atticdb/README.md#atticdb-doctor) give the details.

A new home reserves about 34 MiB: 2 segment files of 16 MiB and 2 MiB of index files.
A home made before keeps its 64 MiB segments, about 130 MiB. Nothing migrates it.
The config key `segment_mib`, 16 to 1024, sets the segment size of a new store only. Without it, a store gets 64 MiB.
`atticdb doctor` shows the size as `store: <X> MB on disk, <S> MiB segments`. The [crate README](crates/atticdb/README.md) gives the details.

### See it

In about 10 s on macOS and Linux, 1 agent corrects a fact, and another agent's stale write is refused.
The recording at the top of this README is [demo-correction.cast](docs/launch/demo-correction.cast).

```sh
python3 scripts/demo_correction.py
```

## Memory tree

AtticDB saves facts under keys that work like folder paths. Use these top-level folders:

| Key | What goes there | Loaded at chat start |
|---|---|---|
| `user/<topic>` | Your preferences and style | Yes, in every repo |
| `repo/<repo>/<area>/<topic>` | This project's rules and decisions | Yes, in that repo |
| `agent/<agent>/<topic>` | Notes for 1 app only | Not yet |
| `team/<topic>` | A team's shared rules, in a [team tenant](docs/memory-tree.md#team-tenants) | Not yet |
| `atticdb/` | Reserved for AtticDB, such as the pause switches | Don't write here |

`<repo>` is the main folder name of the repo you work in. `<area>` is optional. It helps once a repo has many rules, as in `repo/myrepo/api/retry`.
Your agents save a rule here when you state it in a chat. You can save one yourself:

```sh
atticdb fact set --key user/style --content "Short commit messages."
atticdb fact set --key repo/myrepo/tests/runner --content "Run cargo test before a PR."
```

`atticdb tree` shows how your memory is organized. Each folder gets a fact count and the date of its newest change:

```text
$ atticdb tree
(all keys)  6 facts, newest 2026-11-04
|-- repo/  4 facts, newest 2026-11-04
|   |-- myrepo/  3 facts, newest 2026-11-04
|   `-- web/  1 fact, newest 2026-11-04
`-- user/  2 facts, newest 2026-11-04
    |-- style  2026-11-04
    `-- tone  2026-11-04
Deeper levels show as counts. Pass --depth <n> to see more.
```

With no prefix it shows 2 levels. `atticdb tree repo/myrepo/` shows 1 folder, all levels.
`--depth <n>` sets the levels. `--content` adds each value's first line. `--json` prints 1 JSON line for scripts.
Deleted and forgotten keys never show. [`atticdb tree`](crates/atticdb/README.md#atticdb-tree) has the details.
Studio's Tree screen draws the same tree and marks the folders a chat starts with.
[docs/memory-tree.md](docs/memory-tree.md) says what goes in each folder.

Studio's Graph screen shows facts and their links. Pick a folder or fact to see what connects.
It draws explicit links, whole-key mentions and issues shared in 1 folder. The text list gives keyboard users the same links.

![Studio Graph with seeded facts and links](docs/studio-graph.png)

## See and pause what each app saves

Studio's Apps screen shows what each connected app saved lately, and when. It splits hook writes from MCP tool writes, and names each save's session or fact key.

To stop an app from saving, pause it:

```sh
atticdb pause claude-code   # 1 app, by the name the Apps screen shows, or a name connect takes
atticdb pause               # every app
atticdb resume claude-code
atticdb resume              # the switch for every app. Apps paused on their own stay paused
```

While an app is paused, the server refuses every write from it: MCP tools, shell verbs and hooks. Nothing is saved.
The tool tells the agent capture is paused, and how to resume. The app's chat-start hook loads no memory.
Other apps keep working. The pause holds when studio is closed, and across a server restart.
VS Code and Copilot CLI share 1 chat-start hook, so pausing either one empties it.

A pause matches the agent name an app writes under. Each app picks its own: `connect` sets it in the app's MCP entry, and hosted MCP takes it from the app.
So a pause stops an app's configured channels. It can't stop a program that holds your token and writes under another name on purpose.
Pause every app for that. Use the names the Apps screen shows. For example VS Code on hosted MCP writes as `visual-studio-code`, not `vscode-copilot`.

Studio gets a Pause button per app, and 1 for every app, when you start it with `--allow-forget`.
That is the same flag that turns on forget and fact edits. It doesn't add a separate flag.
Each switch is a fact under `atticdb/pause/`, which no memory tool can write. An agent that runs shell commands could still run `atticdb resume`.
[`atticdb pause`](crates/atticdb/README.md#atticdb-pause-and-atticdb-resume) has the details.

## Forget and export

Content is hidden from normal AtticDB reads. It stays on disk until you run atticdb purge.

A forget hides a session, a fact, a file ref or single records. After it, your agents, search, studio and exports stop showing that content.
It doesn't erase anything. The bytes stay in the data folder until you run `atticdb purge`. See [Purge forgotten records](#purge-forgotten-records).
A forget covers only what was written before it. Notes written later still show.
AtticDB can't undo a forget. No MCP tool forgets, so your agents can't forget through their memory tools.
You forget from the shell or from studio. An agent that runs shell commands could still run `atticdb forget`.
Setup adds no shell allow rule for it, so check the commands your agent asks to run.

### Forget from the shell

```sh
atticdb forget session --agent copilot --session myrepo   # a whole session
atticdb forget key --key repo/myrepo/deploy-rule          # 1 fact
atticdb forget file --path shots/login.png                # 1 file ref. The file may be gone
atticdb forget lsns --lsns 12,15                          # single records, by LSN
```

With no store flags, these use your home, the store `atticdb setup` wired up.
Agents save notes under an agent name, such as `copilot` or `claude-code`, and a session named after the repo.
`atticdb recent --agent copilot --session myrepo` lists that session's turns with their LSNs. Studio shows them too.
Add `--up-to-lsn <n>` to hide only records at or below LSN `n`. Each forget prints 3 lines:

```text
forgot session copilot/myrepo up to lsn 40 (txn 9, lsn 40)
Content is hidden from normal AtticDB reads. It stays on disk until you run atticdb purge.
Names, keys, LSNs, counts and sizes stay visible. See "What a forget leaves visible" in the README.
```

`atticdb forget` doesn't ask "are you sure?". Typing the command is the only friction.
It isn't an approval step either. Anything that holds your token can call `POST /v1/forget`.
`atticdb dump`, `atticdb stats` and `atticdb verify` never print content. Their counts and sizes still include forgotten records.

The store holds at most 100,000 hidden LSNs, set by the engine option `max_forgotten_lsns`.
Past that, `forget lsns` fails with `resource_exhausted`. Session and key forgets don't count toward it.
The server config doesn't set this option. If you embed the engine and lower it below the LSNs already hidden, open fails until you raise it.
`max_facts` works the same way.

### Forget from studio

Studio is read-only unless you start it with `--allow-forget`:

```sh
atticdb studio --allow-forget
```

The Sessions table then gets a box on each row and a "Forget selected (N)" button. It takes up to 100 sessions at a time.
A session page gets "Forget this session", and a fact page gets "Forget this key".
Each asks first, in a dialog with the sentence above and a link to the list below.
Studio hides only what the page showed you. Turns written after the page loaded stay visible.
Studio forgets sessions and fact keys. Use the shell for single records.

### Edit a fact from studio

The same `--allow-forget` flag turns on fact edits. It doesn't add a separate flag.
A fact page then gets an "Edit" button. Save writes a new revision as agent `studio`, the same write `fact_set` makes.
The old value stays in the fact's revisions, with its time.
If an agent changed the fact after the page loaded, studio saves nothing. It shows the new value and keeps your text.
Turns stay read-only. To hide one, forget it.

### Export

```sh
atticdb export ~/atticdb-export
```

It writes your memory as markdown. Facts go in `facts.md`, and each session gets `sessions/<agent>/<session>.md`.
It all comes from 1 point in time. Forgotten turns show as `## #<seq> forgotten`, or `## #<seq> erased` after a purge. Forgotten facts are left out.
The folder must not exist yet. A failed run never leaves a half export there.
The files hold your memory in plain text. A later forget doesn't touch them.
[`atticdb export`](crates/atticdb/README.md#atticdb-export) has the details.

### What a forget leaves visible

A forget hides turn content, meta, role and time, and fact values. These stay observable:
- Names: agents, sessions, fact keys and file-ref paths. `/v1/sessions`, `records` placeholders, studio's tables and list cursors show them.
- Positions: LSNs, seqs and record kinds. Placeholders keep them. Search and list cursors may name a hidden LSN or key.
- Counts: each session's `turns`, session totals, and the `/v1/stats` and `/metrics` fields `facts`, `fact_revisions` and `compressed_turns`. They include forgotten records. `search_index_terms` includes them until the next restart.
- Sizes and times: `atticdb dump` prints every record's payload length and commit time.
- Retry oracles: a retry with a guessed payload and a known retry key confirms the guess. `turn_repeats` counts repeated content.
- RAM: in-memory index tokens stay until the next restart. Hot cache entries stay until evicted. Reads never serve either.
- Bytes: segment files and unsalted retry digests in checkpoints, until `atticdb purge`. Filesystem and SSD remanence, copies, backups and exports already taken.
- `recover --truncate-at` below a forget's LSN drops the forget, and the content shows again. A purged record stays hidden.
- A retry that arrives after its key left the dedup window writes the content again.

### Purge forgotten records

```sh
atticdb purge --dry-run   # what it would erase
atticdb purge             # erase it
```

Purge erases the content of forgotten records from the store's files. Run it after a forget that matters, such as a pasted secret.
It runs with the server stopped. With no flags it purges your home. It asks first, then stops the home's server.
The next tool call starts the server again. `--yes` skips the question.
On Windows purge can't stop the server. It asks nothing. If the server runs, it exits 75: end `atticdb.exe` in Task Manager first.
`--data-dir <dir>` purges another store. If a server holds that store, purge exits 75 and changes nothing.
It rewrites only the segments that hold forgotten records, 1 at a time. Each needs 1 segment free above the free-space floor.
Purge frees no space. A store that is read-only from a full disk stays that way.
A crash or a full disk mid-run loses nothing. Each segment file is whole, old or new. Run `atticdb purge` again to finish.
Until then, `atticdb doctor` says the purge was interrupted, and each server start replays the whole log.

```text
purge: 3 forgotten records in 1 of 2 segments. Needs 16 MiB free.
purged 3 records in 1 segment. Checkpoint rebuilt.
Forgotten content is gone from the store's files. Names, keys, LSNs, times and sizes stay.
Old disk blocks, snapshots and backups may still hold copies. See "What purge erases" in the README.
```

After a purge, placeholders carry `"purged": true`, and studio's pill reads "Erased". `atticdb dump` marks those records `purged`.
`atticdb doctor` says how many forgets wait for a purge. So does `forgets_unpurged` in `atticdb stats`.
The first purge that erases a record raises the store's MANIFEST to version 4. AtticDB 0.4.x and older then refuse to open it.

### What purge erases and what it leaves

Purge erases, from the store's files:
- Turn content, meta and role, plain or compressed.
- Fact content, meta, agent and source refs.
- Retry digests of purged writes, in checkpoints.
- A saved vector index that holds a vector of a purged record. The server embeds again at its next start.

These stay:
- Names, keys, LSNs, seqs, commit times and retry keys.
- Payload lengths: `atticdb dump` still prints the same `bytes=`.
- `Forget` records, with the session names, keys and LSNs they select.
- Text that other records repeat, such as a summary quoting a turn.
- Old disk blocks, filesystem snapshots, SSD remapped blocks, backups and exports.

A retry of a purged write gets its original receipt, whatever its payload. It writes nothing.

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

## Where to run it

macOS, Linux and Windows x86_64. Release binaries cover macOS and Linux on x86_64 and arm64, and Windows on x86_64. The Linux ones are static, so any distro works. Then `atticdb setup` connects it to VS Code, Copilot CLI, Claude Code, Codex, Gemini CLI, Antigravity and Claude Desktop.
Claude Desktop runs only on macOS and Windows, so Linux can't connect it.
On Windows, Codex gets only its MCP entry for now ([#142](https://github.com/Clawdlinux/atticdb/issues/142)). On Windows, Claude Code 2.1.139 or later is needed for the hook. Durability there is weaker, as Windows has no directory fsync. [Windows](crates/atticdb/README.md#windows) lists what differs.

Keep the data directory on a local disk. Every ack waits for a sync, so that disk sets your write latency.
[Where to keep the data directory](crates/atticdb/README.md#where-to-keep-the-data-directory) lists the disks we tested and the ones to avoid.

## Hosted

`atticdb serve` also answers MCP at `POST /mcp`. Agents on any machine can share 1 store with a URL and a token.
Nothing gets installed where the agent runs. [docs/hosting.md](docs/hosting.md) stands one up on 1 VM behind Caddy.
Whoever runs the server gives you `<host>` and `<token>`. The token picks your tenant.

- The hosted server lists 7 tools. `file_ref` and `file_get` are local only, since they read files on the machine that runs them.
- Remote agents get no chat-start block. That hook runs a local binary. The instructions tell the agent to call `fact_list` with prefix `user/` and with `repo/<repo>/` instead.
- The server can't see your repo. So the agent passes `session` on `memory_append` and `memory_recent`. It's the main folder name of the repo you work in.
- Notes name the app that wrote them. The name comes from the app's MCP `clientInfo.name`.
- The entries below are named `atticdb-hosted`, so they don't replace the local `atticdb` entry from `atticdb setup`. Keep 1 of the 2 in each app, or the model sees 2 memories.
- Keep `<token>` out of repos and shared config files.
- A team can share 1 tenant, with a scoped token per member. It reads the whole tenant. It writes only `user/<member>/`, `repo/`, `team/` and `kb/`. A sandbox can get a token for 1 session and 1 key prefix. Reads outside a token's scope come back filtered, and writes get 403 `out_of_scope`. See [Scoped tokens](crates/atticdb/README.md#scoped-tokens).

Copilot CLI, in `~/.copilot/mcp-config.json`. Docs: [Adding MCP servers for Copilot CLI](https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-mcp-servers).

```json
{
  "mcpServers": {
    "atticdb-hosted": {
      "type": "http",
      "url": "https://<host>/mcp",
      "headers": {"Authorization": "Bearer <token>"},
      "tools": ["*"]
    }
  }
}
```

Or from a terminal:

```sh
copilot mcp add --transport http --header "Authorization: Bearer <token>" atticdb-hosted https://<host>/mcp
```

VS Code 1.144 and later also reads `~/.copilot/mcp-config.json`. So with the Copilot CLI entry above, VS Code already has `atticdb-hosted`.
Don't add the `mcp.json` entry too. VS Code would list 2 servers, each with its own `/mcp` session.
2 sessions don't share what they last read. So their `fact_set` calls can conflict for no reason (D101, D107).

Use this VS Code entry only without Copilot CLI, or on a build older than 1.144. It goes in `mcp.json`.
Run **MCP: Open User Configuration** to open it. VS Code asks for the token once and keeps it in its secret store. Docs: [MCP configuration reference](https://code.visualstudio.com/docs/agents/reference/mcp-configuration).

```json
{
  "inputs": [
    {"type": "promptString", "id": "atticdb-token", "description": "AtticDB token", "password": true}
  ],
  "servers": {
    "atticdb-hosted": {
      "type": "http",
      "url": "https://<host>/mcp",
      "headers": {"Authorization": "Bearer ${input:atticdb-token}"}
    }
  }
}
```

Claude Code. `--scope user` makes it apply in every project.

```sh
# Docs: https://code.claude.com/docs/en/mcp
claude mcp add --transport http --scope user atticdb-hosted https://<host>/mcp \
  --header "Authorization: Bearer <token>"
```

Codex, in `~/.codex/config.toml`. Codex reads the token from the variable you name. Set it in the shell that starts Codex.
Don't use `ATTICDB_TOKEN`: the local `atticdb` commands read that one.

```toml
# Docs: https://developers.openai.com/codex/mcp
[mcp_servers.atticdb-hosted]
url = "https://<host>/mcp"
bearer_token_env_var = "ATTICDB_HOSTED_TOKEN"
```

Gemini CLI, in `~/.gemini/settings.json`. `httpUrl` picks Streamable HTTP. Docs: [MCP servers with Gemini CLI](https://geminicli.com/docs/tools/mcp-server/).

```json
{
  "mcpServers": {
    "atticdb-hosted": {
      "httpUrl": "https://<host>/mcp",
      "headers": {"Authorization": "Bearer <token>"}
    }
  }
}
```

Claude's web, Desktop and mobile Connectors need OAuth. The hosted server has bearer tokens only for now ([0010](docs/design/0010-hosted-mcp-endpoint.md)).
[Hosted MCP](crates/atticdb/README.md#hosted-mcp-post-mcp) has the protocol details.

## Tell us what you need

AtticDB does a few things on purpose. We add features when people ask for them.

- Missing an app, a command or an API? [Open a feature request](https://github.com/Clawdlinux/atticdb/issues/new?template=feature.yml). Say what you're trying to do, not just the feature.
- Something broke? [Open a bug](https://github.com/Clawdlinux/atticdb/issues/new?template=bug.yml) with the `atticdb doctor` output.
- Someone asked already? Add a thumbs-up to that issue. We count those. Issues labeled `waiting-for-users` are ideas we parked until enough people want them.
- Want to talk it through first? Join us on [Discord](https://discord.gg/nhDEvApTxq).

## Memory comparison

AtticDB runs locally and keeps explicit fact revisions. Its ranked search uses words. An opt-in build adds [hybrid search](crates/atticdb/README.md#hybrid-search) with a local model.

| Tool | How it retrieves memory | Where it runs |
|---|---|---|
| AtticDB | Ranked word search and keyed fact lookup. Opt-in hybrid word and vector search | Local binary or self-hosted MCP |
| [Mem0](https://docs.mem0.ai/open-source/overview) | Embeddings with configurable retrieval components | Library or self-hosted server |
| [Walrus Memory](https://docs.wal.app/walrus-memory/sdk/overview) | Embedding-based recall | Relayer-backed, even with client-side embeddings |
| [MemPalace](https://github.com/MemPalace/mempalace) | Verbatim conversation text with semantic search, scoped by project and topic | Local Python package, ChromaDB by default |

These are documented differences, not measured rankings. We have not benchmarked Walrus Memory or MemPalace. Mem0 OSS is in the current truth, retry, delete and lost-update tests below, not a general recall ranking.

MemPalace mines past chats and finds what was said. AtticDB keeps what was decided: agents save rules and decisions as keyed facts with history, and the next agent gets them at chat start, in any connected app.

### Why not a file in git?

A CLAUDE.md or AGENTS.md in the repo is a fine place for rules that rarely change. Keep it. `atticdb setup` can import it.
AtticDB covers what a committed file doesn't:
- Agents write mid-session without a commit or a merge.
- 2 agents editing 1 rule get a conflict, not a silent overwrite.
- Your own rules under `user/` follow you across every repo, and stay out of the team's repo.
- Each fact keeps its revisions, so you can see when a rule changed and who changed it.

**Current truth:** A decision has 1 to 4 revisions, and chat repeats the old values. We checked whether search puts the current value first.
450 questions on synthetic data, page size 10. "Before" is hybrid search before facts first ([D131](docs/design/0002-decision-log.md)).

| Current value first | Hybrid, before | Hybrid, now | Hybrid, `kind=fact` | Embeddings only | SQLite FTS5 BM25 | Mem0 OSS 2.2.1, infer=False (no LLM update step) |
|---|---:|---:|---:|---:|---:|---:|
| All 450 questions | 56.9% | 68.9% | 98.0% | 27.8% | 24.0% | 34.9% |
| "what is X now" | 81.3% | 100.0% | 100.0% | 36.7% | 36.0% | 52.7% |
| "which X do we use" | 88.0% | 100.0% | 100.0% | 43.3% | 36.0% | 40.7% |
| Synonym phrasing | 1.3% | 6.7% | 94.0% | 3.3% | 0.0% | 11.3% |
| Guard answer in page | 100.0% | 100.0% | n/a | 100.0% | 100.0% | 100.0% |

"Embeddings only" is cosine top 10 over every statement and turn, with potion-base-8M.
112 of 150 topics were revised, so 74.7% of questions ask about one.
In every column but `kind=fact`, each of those pages also holds an old value.

Hybrid misses our 99% goal. A synonym question finds old chat, and the fact ranks below the page.
`kind=fact` returns only current facts. In hybrid order it sees only the top 100 by words and top 100 by vectors ([#308](https://github.com/Clawdlinux/atticdb/issues/308)).
Reading the fact by key got 100.0%. AtticDB refused 50 of 50 stale writes.
The data is templated. It shows the mechanism, not a field rate.
See the [results](research/truth_eval/results/2026-12-04-facts-first.md) for page size 5, every arm and the run.

![Current value first at page size 10. AtticDB hybrid rose from 56.9% to 68.9%. Hybrid kind=fact got 98.0%, embeddings only 27.8%, SQLite FTS5 24.0% and Mem0 34.9%. On the synonym phrasing hybrid gets 6.7%.](docs/charts/truth.svg)

The chart plots the same rows as the table, except the guard row.

**Measured correction handoff:** We tried 3 explicit decision changes with fresh stores, repeated 3 times.

| Check | AtticDB | [MCP reference memory server 2.0.0](https://www.npmjs.com/package/@modelcontextprotocol/server-memory/v/2.0.0) |
|---|---:|---:|
| Reader got only the corrected value | 9/9 | 9/9 |
| Reader could retrieve ordered revisions natively | 9/9 | No native revision tool |
| Stale writer was refused after another writer saved | 9/9 | 0/9 |

Both clients read the same value before either edit. AtticDB refused the stale edit.
The reference server kept both edits as observations.
This tests native tools, not a workflow with a separate graph archive or client-managed locking.
See the [correction eval](research/locomo_retrieval/README.md#correction-handoff).

![Correction handoff: AtticDB refused 9 of 9 stale writes, the MCP reference memory server 0 of 9. Both readers got the corrected value 9 of 9.](docs/charts/corrections.svg)

The chart counts the same 9 runs as the table. It doesn't cover a caller that adds its own locking.

**Measured retry after a lost answer:** An agent writes, the write commits, and the agent never sees the reply. It retries the same write. The harness drops the reply on purpose, after the system answered. Each row ran 9 times, each with a fresh store.

| Retried write | 1 copy after retry | Retry reply said duplicate | History shows 1 revision |
|---|---:|---:|---:|
| AtticDB `memory_append` with `op_id` | 9/9 | 9/9 | No revision tool |
| AtticDB `memory_append` without `op_id` | 0/9 | 0/9 | No revision tool |
| AtticDB `fact_set` with `op_id` | 9/9 | 9/9 | 9/9 |
| AtticDB `fact_set` without `op_id` | 0/9 | 0/9 | 0/9 |
| MCP reference memory server 2.0.0 `add_observations` | 9/9 | 9/9 | No revision tool |
| MCP reference memory server 2.0.0 `create_entities` | 9/9 | 9/9 | No revision tool |
| SQLite `INSERT` | 0/9 | 0/9 | No revision tool |
| SQLite `INSERT` with a `UNIQUE` op_id column | 9/9 | 9/9 | No revision tool |
| Mem0 OSS 2.2.1 `add`, `infer=False` | 0/9 | 0/9 | 0/9 |

AtticDB saves once only when the caller passes [`op_id`](crates/atticdb/README.md#retry-a-timed-out-write-with-op_id). Without it, a retry saves a 2nd copy, like a plain SQLite `INSERT`.
The reference server skips text it already holds. It has no operation id, so 2 deliberate writes of the same text also keep 1 copy. It kept both 0/9 times. AtticDB with a new `op_id` per write, SQLite and Mem0 kept both 9/9.
Mem0 has no operation id either. It kept 2 memories, each with its own `ADD` in its history.
This drops the reply after a commit. It doesn't crash a server mid-write, retry from a new adapter process, or retry after AtticDB's dedup window.

**Measured delete residue:** Each system saved 3 records with unique marker strings. We deleted them through the system's own API, stopped it, and scanned every file in its folder for the markers.

| System and step | Read API shows a marker | Marker bytes in its files |
|---|---:|---:|
| AtticDB `atticdb forget` | 0/9 | 9/9 |
| AtticDB `atticdb forget`, then `atticdb purge` | 0/9 | 0/9 |
| MCP reference memory server 2.0.0 `delete_observations` and `delete_entities` | 0/9 | 0/9 |
| SQLite `DELETE` | 0/9 | 9/9 |
| SQLite `DELETE`, then `VACUUM` | 0/9 | 0/9 |
| Mem0 OSS 2.2.1 `delete` | 0/9 | 9/9 |

AtticDB's forget leaves the bytes, as documented. Erasing them takes a 2nd command, purge, with the server stopped. The reference server rewrites its JSONL file on each delete, so 1 call was enough.
2 markers sit in short records. The 3rd is in a 663-byte record. AtticDB stores turns of 256 bytes or more as raw deflate, so a plain byte scan can't see them.
The harness also inflates from every byte offset. That scan found the long marker after forget 9/9, and after purge 0/9.
Mem0 left the text in `history.db` and in local Qdrant's `storage.sqlite`, and its `history` call still returned it. SQLite ran with its default `secure_delete=0`.
This scans files, not the disk. Freed blocks, SSD remapping, snapshots and backups are out of scope. Purge keeps names, keys, LSNs and sizes.

The MCP reference memory server is a reference implementation, not a product. SQLite is a database, not a memory server.
See the [results](research/results/2026-12-03-retry-residue.md) for versions, commands and every column.

![Retry and delete residue over 9 runs each: AtticDB with op_id kept 1 copy 9 of 9, without op_id 0 of 9. AtticDB forget left marker bytes 9 of 9, forget then purge 0 of 9.](docs/charts/retry_residue.svg)

The chart plots the same 2 tables. A 0/9 in "1 copy" means 2 copies, every run.

**Measured lost updates, many agents on 1 memory:** K agents edit 4 shared decisions at once. Each one reads a decision and thinks a random 10 to 30 ms. Then it writes a value that names the one it read.
A write is lost when it was acked, but isn't in the final value's history chain. It is silently lost when, also, no writer ever read it.
25 rounds per agent, 5 runs per cell.

| Silently lost, jittered, median % (min to max) | 2 agents | 4 agents | 8 agents |
|---|---:|---:|---:|
| MEMORY.md, exact-line edit tool | 4% (2 to 8) | 7% (3 to 12) | 8% (4.5 to 14) |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 16% (10 to 26) | 32% (30 to 35) | 43% (41 to 46) |
| MCP reference memory server 2.0.0 | 0% | 0% | 0% |
| SQLite upsert, WAL | 20% (16 to 26) | 33% (29 to 37) | 41.5% (34 to 44.5) |
| Mem0 OSS 2.2.1 | 22% (18 to 24) | 34% (33 to 40) | 40% (37.5 to 45.5) |
| Control: SQLite compare-and-set | 0% | 0% | 0% |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |

The edit tool reads the file again at write time and swaps the exact line it read. If that line is gone, the edit fails and the agent retries.
It has no lock, so a write can land between its 2nd read and its write. The write tool rewrites the whole file from its earlier read.
Compare-and-set is not new. SQLite compare-and-set also lost 0.
AtticDB's difference is that `atticdb mcp` does the check for the agent, with no prompt or code change ([D107](docs/design/0002-decision-log.md)). It also keeps every revision.
Every check costs retries. At 8 agents, each arm acked 200 writes. AtticDB refused a median of 304, compare-and-set 280 and the edit tool 266.

Some lost writes were read by a writer first, so they are not silent. Counting every lost write at 8 agents: SQLite 63%, Mem0 63%, the write tool 87%.
The reference server lost 0% silently. It kept a concurrent write as a 2nd observation. The next writer read both, built on 1 and deleted both:

| Lost after a writer read it, jittered, median % (min to max) | 2 agents | 4 agents | 8 agents |
|---|---:|---:|---:|
| MEMORY.md, exact-line edit tool | 0% | 0% | 0% |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 36% (22 to 40) | 43% (40 to 43) | 44% (41 to 46.5) |
| MCP reference memory server 2.0.0 | 24% (18 to 28) | 42% (38 to 46) | 59% (58 to 61) |
| SQLite upsert, WAL | 4% (0 to 6) | 10% (7 to 12) | 21.5% (19.5 to 28.5) |
| Mem0 OSS 2.2.1 | 2% (0 to 2) | 8% (6 to 9) | 22.5% (18.5 to 24) |
| Control: SQLite compare-and-set | 0% | 0% | 0% |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |

The write tool broke a line in 6 of 15 runs, the edit tool in 2. The reference server ended with 2 values on a key in 10 of 15 runs.
A lockstep run, with every think exactly 20 ms, gave close numbers for SQLite and Mem0. The edit tool lost more there, 17.5% at 8 agents.
These agents spend almost all their time between read and write. Real agents think for seconds and idle between edits.
They would likely collide less, but that wasn't measured. Mem0's agents were threads sharing 1 `Memory`.
See the [results](research/results/2026-12-05-team-memory.md) for the lockstep tables, every column, versions and the run.

![Silently lost updates, median of 5 runs, jittered think time. At 8 agents: markdown edit tool 8%, markdown write tool 43%, MCP reference server 0%, SQLite 41.5%, Mem0 40%, SQLite compare-and-set 0%, AtticDB 0%.](docs/charts/team_memory.svg)

The chart plots the silent-loss medians from the 1st table. The 0% bars have no height.

**Measured agent handoff:** Agent A makes a decision and gives the reason. A fresh agent B, in another app, answers a question that needs it. Without AtticDB, B has only the repo. The writer app's own memory doesn't reach another app. Replies were hand-audited.

| Writer to reader | Cases | Without AtticDB | With AtticDB |
|---|---:|---:|---:|
| Claude Code to Copilot CLI | 6 | 4/6 | 6/6 |
| Copilot CLI to Claude Code | 5 | 2/5 | 5/5 |
| Codex to Claude Code | 3 | 0/3 | 3/3 |
| Claude Code to Codex | 3 | 0/3 | 2/7 |

Codex as the reader often used the memory for its yes or no, but didn't cite the reason or ticket. Those runs fail ([#259](https://github.com/Clawdlinux/atticdb/issues/259)).
Most cells are 1 run per case. The Claude Code to Codex AtticDB cell has 7 runs from 2 batches. This is not a statistical result. The Codex rows use only the 3 cases a reader can't pass from the repo alone.
See the [Copilot results](research/handoff_eval/results/2026-11-04-pilot.md) and the [Codex results](research/handoff_eval/results/2026-11-29-codex.md).

![Agent handoff passes per direction, without vs with AtticDB: 4/6 vs 6/6, 2/5 vs 5/5, 0/3 vs 3/3, and 0/3 vs 2/7 for Claude Code to Codex.](docs/charts/handoff.svg)

The chart plots the table's hand-audited passes with n under each pair. With n of 3 to 7 it shows direction, not effect size.

**Measured retrieval:** On LoCoMo, each retriever got the same 1 KiB text limit.

| Evidence recall | AtticDB ranked search | SQLite FTS5 BM25 |
|---|---:|---:|
| All 1,536 questions | 54.1% | 51.9% |
| 321 temporal questions | 63.2% | 62.0% |

SQLite was faster in this setup. It ran in process, while AtticDB used a Unix socket.
This tests evidence retrieval, not answer accuracy or whether an agent rejects an outdated fact.
See the [full results](research/locomo_retrieval/results/2026-11-19-equal-budget.md) and [run command](research/locomo_retrieval/README.md#how-to-run-it).
With opt-in [hybrid search](crates/atticdb/README.md#hybrid-search), recall at 2 KiB rose from 60.6% to 63.6%. See the [hybrid results](research/locomo_retrieval/results/2026-11-30-hybrid.md).

![LoCoMo evidence recall for AtticDB ranked, AtticDB hybrid and SQLite FTS5 BM25, at 1 KiB and 2 KiB budgets and at top 5, 10 and 20 turns.](docs/charts/retrieval.svg)

The chart uses the hybrid run for all 3 arms, so ranked temporal at 1 KiB reads 63.5%, not 63.2%.
It measures evidence recall only. Hybrid is 1.5 points below ranked at top 5, and SQLite search was faster.
The charts come from `python3 research/charts.py`, which reads the numbers from the files cited under each chart.

## Docs

- [atticdb](crates/atticdb/README.md): server, HTTP API, MCP, studio, `tree`, `forget`, `export`, `upgrade`, `stats`, `load`, `verify`, `dump` and `recover`. It also has these:
  - [Run a server by hand](crates/atticdb/README.md#run-a-server-by-hand), [Keys](crates/atticdb/README.md#keys) and [Where to keep the data directory](crates/atticdb/README.md#where-to-keep-the-data-directory).
  - [MCP](crates/atticdb/README.md#atticdb-mcp), [Secrets](crates/atticdb/README.md#secrets), [Shell verbs](crates/atticdb/README.md#shell-verbs) and [Connect](crates/atticdb/README.md#atticdb-connect-and-atticdb-disconnect).
  - [Studio](crates/atticdb/README.md#atticdb-studio), [`atticdb export`](crates/atticdb/README.md#atticdb-export) and [Windows](crates/atticdb/README.md#windows).
- [atticdb-core](crates/atticdb-core/README.md) and [atticdb-tape](crates/atticdb-tape/README.md): engine, formats, recovery and limits.
- [Overview](docs/overview.md): how it works, benchmark numbers and the build steps.
- [Memory tree](docs/memory-tree.md): the top-level folders for facts, and what chat start loads.
- [Sandboxed agents](docs/deploy/sandboxes.md): who holds memory, and how sandboxed code can reach it.
- [Hosting](docs/hosting.md): 1 VM, Caddy and `atticdb serve`, so remote agents reach 1 store at `POST /mcp`.
- [Python client](clients/python/README.md), [Hermes Agent plugin](clients/hermes/README.md), [TESTING.md](TESTING.md) and the [decision log](docs/design/0002-decision-log.md).
- Benchmarks: [head-to-head tables](bench/H2H.md), [macOS engine runs](bench/RESULTS.md) and [launch facts](docs/launch/facts.md). History: [0001 (historical)](docs/design/0001-architecture.md).

## Contributing

Start with a [good first issue](https://github.com/Clawdlinux/atticdb/labels/good%20first%20issue), or [add the app you use](CONTRIBUTING.md#add-an-app). Comment on the issue to claim it.
Read [CONTRIBUTING.md](CONTRIBUTING.md) before you open a pull request. It has the build and test commands.
Follow the [code of conduct](CODE_OF_CONDUCT.md), and report vulnerabilities as [SECURITY.md](SECURITY.md) says.

## License

License: MIT OR Apache-2.0, at your option. See [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE).

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
