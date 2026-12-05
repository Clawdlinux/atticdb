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

The 2 controls use the same file and the same SQLite setup as their plain arms.
The machine was an Apple M4 on macOS 27.2.1. Nothing called a remote host.

Local Qdrant refuses a 2nd process on the same path: `Storage folder ... is already accessed by another instance`.
So the Mem0 agents are threads that share 1 `Memory` object, in 1 child process. The others are separate processes.

The MCP reference memory server is a reference implementation, not a product. SQLite is a database, not a memory server.

## The workload

- 4 decision keys: `repo/demo/deploy/region`, `repo/demo/build/runner`, `repo/demo/api/encoding`, `repo/demo/tests/fixture`.
- Each key starts as `seed`.
- K agents run at once, with K = 2, 4 and 8. Each agent does 25 rounds.
- Each round: pick a key with a seeded RNG, read it, think, then write `<agent>-<round> after <tag it read>`.
- For example, `a3-7 after a1-2`. The tag is the first word of the value the agent read.
- Jittered run, the headline: each think is a random 10 to 30 ms. A 2nd seeded RNG draws it, so keys don't change.
- Lockstep run: each think is exactly 20 ms. Every agent's reads line up, so it is close to a worst case.
- All agents start at the same moment. Both schedules are the same for every backend.
- A write counts as acked when the backend said it succeeded.
- Seeds 1 to 5 pick the keys. Each seed is shared across backends, agent counts and schedules.

How each backend reads and writes:
- Markdown file: read the whole file, swap the key's line, write the whole file back. No lock, as a plain edit tool does.
- Reference server: `open_nodes` to read. Then `delete_observations` of what it read, then `add_observations` of the new value.
- SQLite: `SELECT`, then `INSERT ... ON CONFLICT(key) DO UPDATE`. Last write wins.
- Mem0: `get(memory_id)`, then `update(memory_id, text=...)`. Each key is 1 memory, added with `infer=False`.
- AtticDB: `fact_get`, then `fact_set`. Each `atticdb mcp` child makes `fact_set` conditional on the LSN it last read ([D107](../../docs/design/0002-decision-log.md)).
  A refused write starts with `conflict:`.

2 controls add a stale-write check by hand:
- Control, checked markdown edit: before it writes, the agent reads the file again. If it changed at all, the write is refused.
  This models an edit tool that refuses a file changed since it was read. There is no lock.
  A write can still land between the check and the write. A change to any key refuses the write.
- Control, SQLite compare-and-set: `UPDATE decisions SET value = ? WHERE key = ? AND value = ?`, with the value read.
  0 rows changed means the write is refused.

After a refused write, the agent reads again and retries, up to 50 tries per round. After that it gives up on the round.
If a read finds no value, the agent reads again after 1 ms. A file can be empty mid-write.
If a key holds 2 values, the agent builds on the last one. The others count as "seen".

## How a lost update is counted

Per key, start at each value left in the store. Follow the `after` tags back to `seed`.
Every acked write on such a chain was built on. Every acked write off all chains was lost.
A lost write was replaced by a writer that didn't build on it.

"Seen as a 2nd value" counts lost writes that some writer read next to the value it built on.
Only the reference server can hold 2 values on 1 key.

"Stale writes refused" counts every refused write. "Rounds retried" counts rounds with at least 1 refusal.
Only the 2 controls and AtticDB refuse writes. The other arms never retry.

"Store intact" means every key holds exactly 1 well-formed value, and no line in the file is broken.

## What AtticDB adds

AtticDB's difference is not that compare-and-set exists. SQLite compare-and-set also lost 0 writes, in every run.
The difference is that `atticdb mcp` does the check for the agent. No prompt or code change is needed.
It also keeps every revision of each decision, so a refused agent can see what changed.
The checked markdown edit still lost writes. Its check and its write are 2 steps, with a window between them.

## Results, jittered think time

Concurrency is not deterministic. Which writes collide depends on timing, so the same seed can give a different count.

| Lost updates, jittered, median % (min to max) | 2 agents | 4 agents | 8 agents |
|---|---:|---:|---:|
| Shared MEMORY.md file | 50% (48 to 50) | 75% (74 to 75) | 87% (86 to 87.5) |
| MCP reference memory server 2.0.0 | 22% (16 to 24) | 38% (35 to 42) | 60.5% (59 to 65) |
| SQLite upsert, WAL | 22% (16 to 26) | 45% (39 to 47) | 62.5% (60.5 to 64) |
| Mem0 OSS 2.2.1 | 24% (20 to 26) | 45% (41 to 46) | 64% (61.5 to 64.5) |
| Control: MEMORY.md, edit refuses a changed file | 2% (2 to 4) | 7% (4 to 9) | 6% (4.5 to 8.5) |
| Control: SQLite compare-and-set | 0% | 0% | 0% |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |

Per cell, medians with min to max over 5 runs:

| Backend, jittered | Agents | Acked writes | Lost writes | Lost, seen as a 2nd value | Stale writes refused | Rounds retried | Rounds given up | Store intact |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Shared MEMORY.md file | 2 | 50 | 25 (24 to 25) | 0 | 0 | 0 | 0 | 4/5 |
| Shared MEMORY.md file | 4 | 100 | 75 (74 to 75) | 0 | 0 | 0 | 0 | 3/5 |
| Shared MEMORY.md file | 8 | 200 | 174 (172 to 175) | 0 | 0 | 0 | 0 | 1/5 |
| MCP reference memory server 2.0.0 | 2 | 50 | 11 (8 to 12) | 11 (8 to 11) | 0 | 0 | 0 | 1/5 |
| MCP reference memory server 2.0.0 | 4 | 100 | 38 (35 to 42) | 34 (33 to 38) | 0 | 0 | 0 | 2/5 |
| MCP reference memory server 2.0.0 | 8 | 200 | 121 (118 to 130) | 108 (101 to 112) | 0 | 0 | 0 | 1/5 |
| SQLite upsert, WAL | 2 | 50 | 11 (8 to 13) | 0 | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 4 | 100 | 45 (39 to 47) | 0 | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 8 | 200 | 125 (121 to 128) | 0 | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 2 | 50 | 12 (10 to 13) | 0 | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 4 | 100 | 45 (41 to 46) | 0 | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 8 | 200 | 128 (123 to 129) | 0 | 0 | 0 | 0 | 5/5 |
| Control: MEMORY.md, edit refuses a changed file | 2 | 50 | 1 (1 to 2) | 0 | 39 (37 to 42) | 8 (7 to 10) | 0 | 5/5 |
| Control: MEMORY.md, edit refuses a changed file | 4 | 100 | 7 (4 to 9) | 0 | 199 (179 to 218) | 42 (34 to 45) | 0 | 4/5 |
| Control: MEMORY.md, edit refuses a changed file | 8 | 200 (198 to 200) | 12 (9 to 17) | 0 | 887 (846 to 949) | 105 (103 to 115) | 0 (0 to 2) | 3/5 |
| Control: SQLite compare-and-set | 2 | 50 | 0 | 0 | 14 (9 to 17) | 12 (9 to 13) | 0 | 5/5 |
| Control: SQLite compare-and-set | 4 | 100 | 0 | 0 | 65 (56 to 68) | 32 (28 to 41) | 0 | 5/5 |
| Control: SQLite compare-and-set | 8 | 200 | 0 | 0 | 274 (264 to 308) | 106 (103 to 110) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 2 | 50 | 0 | 0 | 15 (10 to 19) | 9 (8 to 13) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 4 | 100 | 0 | 0 | 62 (54 to 75) | 35 (30 to 40) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 8 | 200 | 0 | 0 | 301 (276 to 322) | 116 (106 to 123) | 0 | 5/5 |

No run had a harness or backend error. No agent process started late.

Why a store was not intact:
- Markdown file: a broken line in 1, 2 and 4 of 5 runs, at 2, 4 and 8 agents.
  2 writers truncated the file at once. The shorter write left the tail of the longer one.
- Checked markdown edit: a broken line in 0, 1 and 2 of 5 runs. The check doesn't stop 2 writes at once.
- Reference server: a key held 2 observations at the end, in 4, 3 and 4 of 5 runs. Its JSONL file was never broken.
  It locks the file for each call and replaces it with a rename.

## Results, lockstep think time

The same grid with every think exactly 20 ms. This is the 1st run's setup, rerun with the 2 controls.

| Lost updates, lockstep, median % (min to max) | 2 agents | 4 agents | 8 agents |
|---|---:|---:|---:|
| Shared MEMORY.md file | 50% | 75% (74 to 75) | 87.5% (87 to 87.5) |
| MCP reference memory server 2.0.0 | 22% (18 to 24) | 39% (37 to 40) | 59% (58.5 to 61) |
| SQLite upsert, WAL | 22% (20 to 26) | 42% (42 to 45) | 63.5% (62 to 66.5) |
| Mem0 OSS 2.2.1 | 24% (22 to 26) | 43% (40 to 47) | 63% (62 to 63.5) |
| Control: MEMORY.md, edit refuses a changed file | 12% (8 to 14) | 14.1% (5 to 20) | 18.7% (11.9 to 25.4) |
| Control: SQLite compare-and-set | 0% | 0% | 0% |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |

| Backend, lockstep | Agents | Acked writes | Lost writes | Lost, seen as a 2nd value | Stale writes refused | Rounds retried | Rounds given up | Store intact |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Shared MEMORY.md file | 2 | 50 | 25 | 0 | 0 | 0 | 0 | 4/5 |
| Shared MEMORY.md file | 4 | 100 | 75 (74 to 75) | 0 | 0 | 0 | 0 | 3/5 |
| Shared MEMORY.md file | 8 | 200 | 175 (174 to 175) | 0 | 0 | 0 | 0 | 2/5 |
| MCP reference memory server 2.0.0 | 2 | 50 | 11 (9 to 12) | 11 (9 to 12) | 0 | 0 | 0 | 1/5 |
| MCP reference memory server 2.0.0 | 4 | 100 | 39 (37 to 40) | 36 (32 to 40) | 0 | 0 | 0 | 1/5 |
| MCP reference memory server 2.0.0 | 8 | 200 | 118 (117 to 122) | 107 (102 to 113) | 0 | 0 | 0 | 2/5 |
| SQLite upsert, WAL | 2 | 50 | 11 (10 to 13) | 0 | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 4 | 100 | 42 (42 to 45) | 0 | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 8 | 200 | 127 (124 to 133) | 0 | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 2 | 50 | 12 (11 to 13) | 0 | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 4 | 100 | 43 (40 to 47) | 0 | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 8 | 200 | 126 (124 to 127) | 0 | 0 | 0 | 0 | 5/5 |
| Control: MEMORY.md, edit refuses a changed file | 2 | 50 | 6 (4 to 7) | 0 | 27 (20 to 34) | 6 (4 to 15) | 0 | 3/5 |
| Control: MEMORY.md, edit refuses a changed file | 4 | 100 (99 to 100) | 14 (5 to 20) | 0 | 157 (148 to 185) | 25 (14 to 28) | 0 (0 to 1) | 2/5 |
| Control: MEMORY.md, edit refuses a changed file | 8 | 198 (194 to 199) | 37 (23 to 50) | 0 | 826 (700 to 950) | 76 (67 to 88) | 2 (1 to 6) | 2/5 |
| Control: SQLite compare-and-set | 2 | 50 | 0 | 0 | 15 (9 to 18) | 11 (7 to 14) | 0 | 5/5 |
| Control: SQLite compare-and-set | 4 | 100 | 0 | 0 | 61 (55 to 87) | 33 (27 to 38) | 0 | 5/5 |
| Control: SQLite compare-and-set | 8 | 200 | 0 | 0 | 300 (295 to 328) | 100 (93 to 107) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 2 | 50 | 0 | 0 | 15 (6 to 20) | 8 (6 to 12) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 4 | 100 | 0 | 0 | 74 (66 to 85) | 35 (30 to 40) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 8 | 200 | 0 | 0 | 332 (330 to 384) | 100 (95 to 109) | 0 | 5/5 |

Lockstep broken lines, out of 5 runs at 2, 4 and 8 agents: markdown file 1, 2 and 3, checked markdown edit 2, 3 and 3.
Lockstep runs where the reference server ended with 2 values on a key: 4, 4 and 3.

## What it shows

- Without a stale-write check, lost updates grow with the number of agents. Each backend acked every write.
- At 8 agents with jitter, SQLite lost a median of 62.5%, Mem0 64%, and the reference server 60.5%.
- AtticDB lost 0 writes in all 30 runs. So did SQLite compare-and-set. Both refused stale writes, and the agents retried.
- That has a cost. At 8 agents with jitter, AtticDB refused a median of 301 writes, and compare-and-set 274.
- The checked markdown edit cut losses to 6% at 8 agents, but not to 0. It also gave up some rounds after 50 tries.
- Jitter changed little. Each agent spends almost all its time between read and write.
  So agents overlap whether or not their reads line up. The share of time spent thinking matters, not alignment.
- The markdown file lost the most. A whole-file write also undoes other agents' edits to other keys.
- SQLite and Mem0 lost about the same share. Both are last write wins on 1 key, and saw the same key choices.
- The reference server never wrote a stale value over a newer one. It kept both as 2 observations.
  The next writer then read 2 values, built on 1, and deleted both.
  With jitter, over 5 runs, writers saw 50 of 51 lost writes this way at 2 agents.
  They saw 175 of 192 at 4 agents, and 537 of 615 at 8.
  So its losses are less silent than SQLite's: an agent could notice 2 values. Nothing told it which one was current.

## Not measured

- Real agents or models. These agents are scripts that think for 10 to 30 ms.
  A real agent thinks for seconds, then often idles for minutes before its next edit.
  Collisions depend on how much of the time agents spend between read and write. Real teams would likely collide less.
- A lock. The checked markdown edit has no lock, on purpose.
- Edit tools as they ship. The checked edit compares the whole file. Real tools may compare mtime, which is coarser.
- Other compare-and-set stores, such as a database row with a version column. They would refuse stale writes too.
- Mem0 with `infer=True`, a Mem0 server, or Mem0 agents in separate processes. Here they are threads sharing 1 `Memory`.
- A reference server caller that checks what it read before it deletes.
- AtticDB over its HTTP API, or many agents in 1 `atticdb mcp` child.
- Speed, crashes and lost replies. See the [retry results](2026-12-03-retry-residue.md) for lost replies.

## Reproduce

```sh
cd atticdb && git rev-parse HEAD   # e1ae92571fa9648eed98e83057c5ec305ca571bf for the binary
CARGO_TARGET_DIR=<target> cargo build --release --locked -p atticdb
cd <deps> && npm init -y && npm install @modelcontextprotocol/server-memory@2.0.0
uv venv -p 3.12 <deps>/.venv && uv pip install -p <deps>/.venv/bin/python mem0ai==2.2.1 ollama==0.6.3 pytest
ollama pull nomic-embed-text:v1.5 && ollama pull qwen2.5:3b   # already present on this machine
TMPDIR=<short dir> timeout 2400 python3 -m research.team_memory_eval \
  --atticdb <target>/release/atticdb --commit e1ae92571fa9648eed98e83057c5ec305ca571bf \
  --reference <deps>/node_modules/@modelcontextprotocol/server-memory/dist/index.js \
  --mem0-python <deps>/.venv/bin/python \
  --out research/results/2026-12-05-team-memory.json
python3 research/charts.py
```

The defaults are 2, 4 and 8 agents, 25 rounds, 5 runs, and think schedules `10-30,20` in ms.
`TMPDIR` must be short, since the AtticDB socket path must fit in 104 bytes.
Omit `--reference` or `--mem0-python` to skip that system. Mem0 is also skipped when Ollama doesn't answer.
Mem0's config names `qwen2.5:3b` as its LLM. With `infer=False` it never calls it.
The run took about 12 minutes.

The unit tests need no server and no network:

```sh
python3 -m pytest -q research/test_team_memory_eval.py
```
