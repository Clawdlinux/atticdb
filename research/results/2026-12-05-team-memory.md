# Many agents, one memory: lost updates, 2026-12-05

Several coding agents share decisions through 1 memory. Each one reads a decision, thinks, then writes a new one.
This test counts the writes that were acked and then replaced by a writer that never built on them.
5 runs per cell, each with a fresh store and its own seed.
Raw rows: [2026-12-05-team-memory.json](2026-12-05-team-memory.json). Harness: [team_memory_eval.py](../team_memory_eval.py).

## Systems and versions

| System | Version | How it ran |
|---|---|---|
| Shared MEMORY.md file | Python 3.14.6 `open` and `write` | 1 file, 1 line per key. 1 spawned process per agent |
| MCP reference memory server | `@modelcontextprotocol/server-memory@2.0.0` on Node 22.23.4 | 1 `node` process per agent, all with the same `MEMORY_FILE_PATH` |
| SQLite | 3.54.1, Python 3.14.6 `sqlite3` | 1 file in WAL mode. 1 spawned process and connection per agent |
| Mem0 OSS | `mem0ai` 2.2.1, `qdrant-client` 1.20.0, Python 3.12.12 | Local Qdrant at a path, Ollama 0.17.0 `nomic-embed-text:v1.5` on 127.0.0.1. 1 thread per agent |
| AtticDB | commit `e1ae92571fa9648eed98e83057c5ec305ca571bf`, binary sha256 `f5c1c99a...3a1a` | 1 `atticdb serve` on a Unix socket. 1 `atticdb mcp` child per agent, over stdio |

The machine was an Apple M4 on macOS 27.2.1. Nothing called a remote host.

Local Qdrant refuses a 2nd process on the same path: `Storage folder ... is already accessed by another instance`.
So the Mem0 agents are threads that share 1 `Memory` object, in 1 child process. The others are separate processes.

The MCP reference memory server is a reference implementation, not a product. SQLite is a database, not a memory server.

## The workload

- 4 decision keys: `repo/demo/deploy/region`, `repo/demo/build/runner`, `repo/demo/api/encoding`, `repo/demo/tests/fixture`.
- Each key starts as `seed`.
- K agents run at once, with K = 2, 4 and 8. Each agent does 25 rounds.
- Each round: pick a key with a seeded RNG, read it, sleep 20 ms, write `<agent>-<round> after <tag it read>`.
- For example, `a3-7 after a1-2`. The tag is the first word of the value the agent read.
- All agents start at the same moment. The think time is the same for every agent and backend.
- A write counts as acked when the backend said it succeeded.
- Seeds 1 to 5 pick the keys. Each seed is shared across backends and agent counts.

How each backend reads and writes:
- Markdown file: read the whole file, swap the key's line, write the whole file back. No lock, as a plain edit tool does.
- Reference server: `open_nodes` to read. Then `delete_observations` of what it read, then `add_observations` of the new value.
- SQLite: `SELECT`, then `INSERT ... ON CONFLICT(key) DO UPDATE`. Last write wins.
- Mem0: `get(memory_id)`, then `update(memory_id, text=...)`. Each key is 1 memory, added with `infer=False`.
- AtticDB: `fact_get`, then `fact_set`. Each `atticdb mcp` child makes `fact_set` conditional on the LSN it last read ([D107](../../docs/design/0002-decision-log.md)).
  A refused write starts with `conflict:`. The agent reads again and retries, up to 50 tries per round.

If a read finds no value, the agent reads again after 1 ms. A file can be empty mid-write.
If a key holds 2 values, the agent builds on the last one. The others count as "seen".

## How a lost update is counted

Per key, start at each value left in the store. Follow the `after` tags back to `seed`.
Every acked write on such a chain was built on. Every acked write off all chains was lost.
A lost write was replaced by a writer that didn't build on it.

"Seen as a 2nd value" counts lost writes that some writer read next to the value it built on.
Only the reference server can hold 2 values on 1 key.

"Store intact" means every key holds exactly 1 well-formed value, and no line in the file is broken.

## Results

Concurrency is not deterministic. Which writes collide depends on timing, so the same seed can give a different count.

| Lost updates, median % (min to max) | 2 agents | 4 agents | 8 agents |
|---|---:|---:|---:|
| Shared MEMORY.md file | 50% | 75% (74 to 75) | 87% (87 to 87.5) |
| MCP reference memory server 2.0.0 | 20% (16 to 24) | 39% (37 to 42) | 58% (57.5 to 60.5) |
| SQLite upsert, WAL | 24% (20 to 26) | 41% (39 to 45) | 62.5% (62 to 64) |
| Mem0 OSS 2.2.1 | 24% (20 to 26) | 42% (41 to 45) | 64% (62.5 to 65.5) |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |

Per cell, medians with min to max over 5 runs:

| Backend | Agents | Acked writes | Lost writes | Lost, seen as a 2nd value | Stale writes refused | Rounds retried | Rounds given up | Store intact |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Shared MEMORY.md file | 2 | 50 | 25 | 0 | 0 | 0 | 0 | 5/5 |
| Shared MEMORY.md file | 4 | 100 | 75 (74 to 75) | 0 | 0 | 0 | 0 | 4/5 |
| Shared MEMORY.md file | 8 | 200 | 174 (174 to 175) | 0 | 0 | 0 | 0 | 2/5 |
| MCP reference memory server 2.0.0 | 2 | 50 | 10 (8 to 12) | 10 (8 to 12) | 0 | 0 | 0 | 1/5 |
| MCP reference memory server 2.0.0 | 4 | 100 | 39 (37 to 42) | 37 (34 to 42) | 0 | 0 | 0 | 1/5 |
| MCP reference memory server 2.0.0 | 8 | 200 | 116 (115 to 121) | 107 (104 to 112) | 0 | 0 | 0 | 0/5 |
| SQLite upsert, WAL | 2 | 50 | 12 (10 to 13) | 0 | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 4 | 100 | 41 (39 to 45) | 0 | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 8 | 200 | 125 (124 to 128) | 0 | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 2 | 50 | 12 (10 to 13) | 0 | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 4 | 100 | 42 (41 to 45) | 0 | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 8 | 200 | 128 (125 to 131) | 0 | 0 | 0 | 0 | 5/5 |
| AtticDB `atticdb mcp` | 2 | 50 | 0 | 0 | 14 (11 to 20) | 9 (9 to 11) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 4 | 100 | 0 | 0 | 75 (61 to 84) | 35 (31 to 42) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 8 | 200 | 0 | 0 | 356 (325 to 362) | 111 (100 to 116) | 0 | 5/5 |

"Stale writes refused" counts every refused `fact_set`. "Rounds retried" counts rounds with at least 1 refusal.
No run had a harness or backend error. No agent process started late.

Why a store was not intact:
- Markdown file: a broken line at the end. That hit 1 of 5 runs at 4 agents, and 3 of 5 at 8.
  2 writers truncated the file at once. The shorter write left the tail of the longer one.
  Every key was still present. Agents also read an empty file 16 times at 4 agents and 40 times at 8, over 5 runs.
- Reference server: a key held 2 observations at the end, in 4, 4 and 5 of 5 runs.
  Its JSONL file was never broken. It locks the file for each call and replaces it with a rename.

## What it shows

- Without a stale-write check, lost updates grow with the number of agents. Each backend acked every write.
- At 8 agents, SQLite lost a median of 62.5%, Mem0 64%, and the reference server 58%.
- AtticDB lost 0 writes in all 15 runs. It refused the stale writes, and the agents read again and retried.
- That has a cost. At 8 agents, AtticDB refused a median of 356 writes for 200 acked ones.
- The markdown file lost the most. A whole-file write also undoes other agents' edits to other keys.
- With all agents in step, it kept about 1 write per round: 50%, 75% and 87% lost is close to (K-1)/K.
- It also broke the file in 4 of 15 runs.
- SQLite and Mem0 lost about the same share. Both are last write wins on 1 key, and saw the same key choices.
- The reference server never wrote a stale value over a newer one. It kept both as 2 observations.
  The next writer then read 2 values, built on 1, and deleted both.
  Over 5 runs, writers saw 50 of 50 lost writes this way at 2 agents.
  They saw 186 of 197 at 4 agents, and 536 of 588 at 8.
  So its losses are less silent than SQLite's: an agent could notice 2 values. Nothing told it which one was current.

## Not measured

- Real agents or models. The agents here are scripts with a fixed 20 ms think time.
- Agents out of step. Every agent thinks for the same time, so reads line up. Random think times would collide less.
- Edit tools with their own check. Some agent edit tools refuse to write a file that changed since they read it.
  The markdown arm models a plain write with no such check.
- SQLite or a database row with a compare-and-set, such as `UPDATE ... WHERE value = ?`. That would refuse stale writes too.
  These losses come from the access pattern, not from SQLite.
- Mem0 with `infer=True`, a Mem0 server, or Mem0 agents in separate processes.
- A reference server caller that checks what it read before it deletes.
- AtticDB over its HTTP API, or many agents in 1 `atticdb mcp` child.
- Speed, crashes and lost replies. See the [retry results](2026-12-03-retry-residue.md) for lost replies.

## Reproduce

```sh
cd atticdb && git rev-parse HEAD   # e1ae92571fa9648eed98e83057c5ec305ca571bf
CARGO_TARGET_DIR=<target> cargo build --release --locked -p atticdb
cd <deps> && npm init -y && npm install @modelcontextprotocol/server-memory@2.0.0
uv venv -p 3.12 <deps>/.venv && uv pip install -p <deps>/.venv/bin/python mem0ai==2.2.1 ollama==0.6.3 pytest
ollama pull nomic-embed-text:v1.5 && ollama pull qwen2.5:3b   # already present on this machine
TMPDIR=<short dir> timeout 1500 python3 -m research.team_memory_eval \
  --atticdb <target>/release/atticdb --commit "$(git rev-parse HEAD)" \
  --reference <deps>/node_modules/@modelcontextprotocol/server-memory/dist/index.js \
  --mem0-python <deps>/.venv/bin/python \
  --out research/results/2026-12-05-team-memory.json
python3 research/charts.py
```

The defaults are 2, 4 and 8 agents, 25 rounds, 5 runs and 20 ms think time.
`TMPDIR` must be short, since the AtticDB socket path must fit in 104 bytes.
Omit `--reference` or `--mem0-python` to skip that system. Mem0 is also skipped when Ollama doesn't answer.
Mem0's config names `qwen2.5:3b` as its LLM. With `infer=False` it never calls it.
The run took about 4 minutes.

The unit tests need no server and no network:

```sh
python3 -m pytest -q research/test_team_memory_eval.py
```
