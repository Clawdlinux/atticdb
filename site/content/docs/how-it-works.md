AtticDB saves what your agents learn. Every agent you connect reads the same store.

## What is saved

| Kind | What it is | Who saves it |
|---|---|---|
| Fact | A rule or decision under a name, such as `repo/app/test-command`. Old values stay in its history. | An agent, or you |
| Note | A short record of what changed, with links or numbers. | An agent, after a task |
| Compaction summary | Claude Code's own summary when it compacts a long chat. At most 16,000 characters. | A Claude Code hook |

AtticDB doesn't save your full conversations. An agent decides what is worth keeping.

## How an agent gets it

1. **At chat start.** A hook adds a block of up to 6,000 characters: your rules, this repo's facts and the 5 newest notes. It works in Copilot CLI, VS Code, Claude Code, Codex and Gemini CLI. Codex asks you to approve the hook once.
2. **During the chat.** The agent searches, or reads a fact by name. Search needs no AI model. It ranks by the words in the question.

Long results are cut to the part that matches. The agent can ask for the full text.

Cursor, Windsurf, Antigravity and Claude Desktop have no start hook. There, the agent has to look things up itself.

## When 2 agents change the same fact

An agent must have read a fact's current value before it replaces it. If the fact changed since, nothing is written. The agent gets the new value, merges and saves again.

## When it runs

You don't start a server. The first call starts it, and it keeps running after the app closes. After a restart or a crash, the next call starts it again. It doesn't start at login.

## Where it lives

- **On your machine.** 1 folder, no account. [The home](docs:mcp#the-home) says where. The files look bigger than your data, because space is reserved ahead of time.
- **On your own server.** The same program behind HTTPS, for agents on other machines. Each team gets its own space. Tokens can limit who reads or writes what. [Hosting](https://github.com/Clawdlinux/atticdb/blob/main/docs/hosting.md) has the steps.

An agent on a hosted store gets no start block, so it has to look things up.

What an agent reads goes to the model that agent uses. A local store doesn't change that.

## Inside the store

AtticDB keeps 1 append-only tape. Indexes and checkpoints are derived from it.

- 1 append-only tape is both WAL and store. Indexes and checkpoints are derived and rebuild from it (D1, I8).
- A zero-filled spare segment is kept ready for the next roll. On ext4 an `fdatasync` is then usually 1 device round trip (D78).
- Group commit never waits on a timer. The writer syncs whatever is queued when it wakes (D80).
- Frames carry location-seeded CRC32C and footers bind whole transactions. Recovery cuts only an unproven tail (D64, D65, D8).
- Damage inside the last synced group has no later proof, so it can still be cut (I1).
- Windows cost O(returned). Paged arrays, held to a memory budget, map seqs to LSNs and LSNs to offsets (D2, D66, I5).
- Every write carries an `idem_key`, so a retry in the dedup window can't commit twice (D67, I6).
- A client that can't tell whether a write landed reports `unknown`, never `not_committed` (D75). See [the outcome rule](docs:http-api#the-outcome-rule).
- Below a free-space floor the engine goes read-only. Writes are rejected before anything is written. Reads keep working (I14).

D-ids are in the [decision log](https://github.com/Clawdlinux/atticdb/blob/main/docs/design/0002-decision-log.md). I-ids are invariants in [0003](https://github.com/Clawdlinux/atticdb/blob/main/docs/design/0003-slim-v0.1.md), which defines the current scope.

CI runs both SimDisk crash simulations on 2,000 seeds. Anyone with write access to the data directory can edit history. Nothing detects it.

## Sandboxed agents

The harness is the trusted loop that calls the model and starts sandboxes. By default it holds memory (D79). It reads the window and facts, builds the prompt and appends results.

Code in a microVM or container gets no token and no socket, because a token grants a whole tenant. Direct access ([sandboxes.md](https://github.com/Clawdlinux/atticdb/blob/main/docs/deploy/sandboxes.md)) is for code you trust with that tenant. Or for code that has its own tenant.

Source: [README.md](https://github.com/Clawdlinux/atticdb/blob/main/README.md)
