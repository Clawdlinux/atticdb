# AtticDB

[![Release](https://img.shields.io/github/v/release/Clawdlinux/atticdb)](https://github.com/Clawdlinux/atticdb/releases/latest)
[![Downloads](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FClawdlinux%2Fatticdb%2Fbadges%2Fdownloads.json)](https://github.com/Clawdlinux/atticdb/releases)
[![Coverage](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FClawdlinux%2Fatticdb%2Fbadges%2Fcoverage.json)](https://github.com/Clawdlinux/atticdb/actions/workflows/coverage.yml)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](#license)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey)](docs/install.md#where-to-run-it)
[![Discord](https://img.shields.io/badge/chat-Discord-5865F2?logo=discord&logoColor=white)](https://discord.gg/nhDEvApTxq)
[![Clawdlinux/atticdb MCP server](https://glama.ai/mcp/servers/Clawdlinux/atticdb/badges/score.svg)](https://glama.ai/mcp/servers/Clawdlinux/atticdb)
[![Listed on mcpservers.org](https://mcpservers.org/badge.svg)](https://mcpservers.org/servers/clawdlinux/atticdb)

AtticDB is memory for coding agents. Claude Code, Codex, Copilot and others read and write the same store on your machine.
When 1 agent learns a rule, the next one can use it.

Status: early. Fine for your laptop. Not for production yet.

- MCP Registry name: `mcp-name: io.github.Clawdlinux/atticdb`

![2 MCP agents sharing 1 AtticDB store: agent A saves a correction, and agent B's stale write is refused](docs/launch/demo-correction.gif)

## Install

With Homebrew on macOS and Linux:

```sh
brew install clawdlinux/tap/atticdb
```

Or with the installer, which checks the download and never uses sudo:

```sh
curl -fsSL https://github.com/Clawdlinux/atticdb/releases/latest/download/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"   # also add this line to ~/.zshrc or ~/.bashrc
```

For Windows, building from source, updating or uninstalling, see [docs/install.md](docs/install.md).

## Quick start

```sh
atticdb setup    # asks which apps to connect, then connects them
atticdb doctor   # checks the install
```

Restart your apps. Tell an agent a rule, such as "always run cargo test before a PR". Then open another app in the same repo and ask it.

You can also save and look up memory yourself:

```sh
atticdb fact set --key repo/myrepo/tests --content "Run cargo test before a PR."
atticdb search --query "how do we test"
atticdb studio   # a local web page to browse it all
```

## How it works

- **Facts** are rules and decisions under a name, such as `repo/myrepo/tests`. Old values stay in the history.
- **Notes** are short records an agent saves after a task. Claude Code's compaction summaries are saved too, unless you say no in setup. Full conversations aren't.
- **At chat start**, Claude Code, Codex, Copilot CLI, VS Code and Gemini CLI get your rules, the repo's facts and the 5 newest notes, up to 6,000 characters. Codex needs you to approve the hook once, and has no hook on Windows yet. Cursor, Windsurf, Antigravity and Claude Desktop look things up through MCP tools.
- **When 2 agents change 1 fact**, the stale write is refused. The agent gets the current value and merges. The shell's `fact set` always overwrites.
- **A write is confirmed only after it is synced to disk.**

You don't start a server. The first call starts one in the background. Agents on other machines can share a [server you host](docs/hosting.md).

## Test results

8 scripted agents edited 4 shared decisions at once, 200 writes per run. This is the share of saved writes that got lost, median of 5 runs:

| Memory | Lost |
|---|---:|
| MEMORY.md, whole file rewritten | 87% |
| SQLite upsert | 63% |
| Mem0 OSS 2.2.1 | 63% |
| MCP reference memory server 2.0.0 | 59% |
| MEMORY.md, edited 1 line at a time | 8% |
| SQLite compare-and-set | 0% |
| AtticDB | 0% |

Lost includes writes another agent read first. The MCP server lost none silently. The scripts pause 10 to 30 ms, so real agents would likely collide less.

Checking for a stale write is what matters, and AtticDB does it for the agent. It costs retries: AtticDB refused a median of 304 stale writes to save 200.

SQLite in process searches faster. In a 7-run test, Codex often left out the reason behind a saved decision.
[More results](docs/comparison.md) have the method and raw data.

## Docs

- [Install, update and uninstall](docs/install.md)
- [How to organize facts](docs/memory-tree.md)
- [Forget, purge and export](docs/forget.md)
- [Host it for a team](docs/hosting.md)
- [Every command, the HTTP API and MCP tools](crates/atticdb/README.md)
- [Test results](docs/comparison.md) and [speed benchmarks](bench/H2H.md)
- [Hermes Agent plugin](clients/hermes/README.md) and [Python client](clients/python/README.md)

## Help and contributing

Something broke or missing? [Open an issue](https://github.com/Clawdlinux/atticdb/issues/new/choose) or ask on [Discord](https://discord.gg/nhDEvApTxq). Report vulnerabilities as [SECURITY.md](SECURITY.md) says.
To contribute, pick a [good first issue](https://github.com/Clawdlinux/atticdb/labels/good%20first%20issue) and read [CONTRIBUTING.md](CONTRIBUTING.md).

## License

License: MIT OR Apache-2.0, at your option. See [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE).

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
