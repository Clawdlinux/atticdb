# AtticDB for Hermes Agent

AtticDB adds local facts and notes to Hermes Agent 1.1.0 or later.
It puts a snapshot in the system prompt when a chat starts.
It exposes AtticDB's tools for explicit searches, reads and writes.

## Install

1. Install [AtticDB](../../README.md#install) first. With Homebrew:
   `brew install clawdlinux/tap/atticdb`.
   The linked guide has other installs. Add `~/.local/bin` to `PATH` if needed.
2. Install the plugin: `hermes plugins install Clawdlinux/atticdb/clients/hermes`.
   The plugin is not in the Hermes catalog.
3. Select it: `hermes memory setup`, then choose `atticdb`.
   Check it with `hermes memory status`. Only 1 external memory provider can be active.

Notes and facts are shared with every other agent on this machine using AtticDB.
They are shared across all Hermes profiles too.
The plugin runs the separately installed `atticdb` binary.
It starts a local background server when needed; the server outlives the chat.
Stop it with `kill <pid>`, using the pid in the store's `data/LOCK`.
Hermes can send the memory block and tool results to your model.
The local AtticDB server normally asks GitHub for new releases at most once a day.
If a check fails, it can retry after 1 hour.
Set `ATTICDB_NO_UPDATE_CHECK=1` before starting the server to turn that off.
The plugin does not read Hermes credentials.

This plugin does not save turns by itself. It does not mirror Hermes's built-in memory.
Use `memory_append` to save a note explicitly.
`file_ref` stores metadata including the path, size and hash, not the file's bytes.
The built-in `MEMORY.md` and `USER.md` stay active.

`atticdb pause vscode` (VS Code) or `atticdb pause copilot` (Copilot CLI) empties the chat-start block.
`atticdb pause mcp` blocks saves from Hermes.

## Tests

```sh
cargo build --locked -p atticdb --release
ATTICDB_BIN="$PWD/target/release/atticdb" python3 -m pytest clients/hermes/tests
```

Tests skip when the Hermes SDK is unavailable. They use a temporary home, not your store.
