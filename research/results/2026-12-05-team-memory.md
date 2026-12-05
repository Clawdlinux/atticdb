# Many agents, one memory: lost updates, 2026-12-05

Several coding agents share decisions through 1 memory. Each one reads a decision, thinks, then writes a new one.
This test counts acked writes that were replaced before any writer read them. We call those silently lost.
5 runs per cell, each with a fresh store and its own seed.
Raw rows: [2026-12-05-team-memory.json](2026-12-05-team-memory.json). Harness: [team_memory_eval.py](../team_memory_eval.py).

## Systems and versions

| System | Version | How it ran |
|---|---|---|
| MEMORY.md, 2 ways | Python 3.14.6 `open`, `read` and `write` | 1 file, 1 line per key. 1 spawned process per agent |
| MCP reference memory server | `@modelcontextprotocol/server-memory@2.0.0` on Node 22.23.4 | 1 `node` process per agent, all with the same `MEMORY_FILE_PATH` |
| SQLite, 2 ways | 3.54.1, Python 3.14.6 `sqlite3` | 1 file in WAL mode. 1 spawned process and connection per agent |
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
- Each round: pick a key with a seeded RNG, read it, think, then write `<agent>-<round> after <tag it read>`.
- For example, `a3-7 after a1-2`. The tag is the first word of the value the agent read.
- Jittered run, the headline: each think is a random 10 to 30 ms. A 2nd seeded RNG draws it, so keys don't change.
- Lockstep run: each think is exactly 20 ms. Every agent's reads line up, so it is close to a worst case.
- All agents start at the same moment. Both schedules are the same for every backend.
- Seeds 1 to 5 pick the keys. Each seed is shared across backends, agent counts and schedules.

## How each backend reads and writes

The agent loop is the same for all 7 arms:
- Read the key. If it has no value, read again after 1 ms. A file can be empty mid-write.
- If the key holds 2 or more values, build on the last one. The others are recorded as seen.
- Think, then write. A write is acked when the backend reports success.
- If the backend refuses the write, read again and retry. After 50 tries the agent gives up on that round.
- A write error is not acked, and ends the round. A read error counts as an empty read. No run had either.

Per arm:
- MEMORY.md, exact-line edit tool (`markdown-edit`): the read loads the whole file and finds the line `- <key>: <value>`.
  At write time it reads the file again. If that exact line is still there, it swaps it for the new line and writes the whole file.
  If the line is gone, the edit fails, and the agent reads again and retries.
  There is no lock and no sleep between the 2nd read and the write. This is how an exact-text edit tool works.
- MEMORY.md, write tool (`markdown-rewrite`): the read loads the whole file. At write time it swaps the key's line in that earlier text.
  Then it writes the whole file. It never reads again, so it undoes any change made while it was thinking.
- MCP reference memory server: `open_nodes` reads every observation on the key's entity.
  The write is `delete_observations` of every observation read, then `add_observations` of the new value. Acked when both succeed.
- SQLite upsert: `SELECT value`, then `INSERT ... ON CONFLICT(key) DO UPDATE SET value = excluded.value`. Autocommit, 30 s busy timeout.
- Mem0: `get(memory_id)`, then `update(memory_id, text=...)`. Each key is 1 memory, added with `infer=False`. Each update embeds the text.
- Control, SQLite compare-and-set: `SELECT value`, then a conditional update with the value read:
  `UPDATE decisions SET value = ? WHERE key = ? AND value = ?`. 0 rows changed is a refusal.
- AtticDB: `fact_get`, then `fact_set` with the key and content. Each `atticdb mcp` child makes `fact_set` conditional on the LSN it last read ([D107](../../docs/design/0002-decision-log.md)).
  A reply whose text starts with `conflict:` is a refusal.

Only the edit tool, the compare-and-set control and AtticDB ever refuse a write. The other 4 arms never retry.

An earlier version of this run had a control that refused a write when the file changed at all. It is dropped.
The edit tool fails whenever the line it read has changed. So it refuses every stale write on its own key.
Its only window, between the 2nd read and the write, is the same one that check had.
A whole-file check would add refusals for edits to other keys, and close no window.

## How a lost update is counted

Per key, start at each value left in the store. Follow the `after` tags back to `seed`.
Every acked write on such a chain was built on. Every acked write off all chains was lost.

Lost writes split in 2:
- Silently lost: no writer read it before it was replaced. This is the headline.
- Seen, then discarded by agent policy: a writer read it next to the value it built on, then deleted both.
  Only the reference server can hold 2 values on 1 key, so only it has these.

"Writes refused" counts every refused write. "Rounds retried" counts rounds with at least 1 refusal.
"Store intact" means every key holds exactly 1 well-formed value, and no line in the file is broken.

## What AtticDB adds

Compare-and-set is not new. SQLite compare-and-set also lost 0 writes, in every run.
AtticDB's difference is that `atticdb mcp` does the check for the agent. No prompt or code change is needed.
It also keeps every revision of each decision, so a refused agent can see what changed.
The edit tool comes close, but its 2nd read and its write are 2 steps with no lock. It still lost writes.

## Results, jittered think time

Concurrency is not deterministic. Which writes collide depends on timing, so the same seed can give a different count.

| Silently lost, jittered, median % (min to max) | 2 agents | 4 agents | 8 agents |
|---|---:|---:|---:|
| MEMORY.md, exact-line edit tool | 4% (0 to 10) | 6% (2 to 10) | 10.5% (9 to 15) |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 48% (46 to 50) | 73% (73 to 75) | 87% (86 to 87.5) |
| MCP reference memory server 2.0.0 | 0% (0 to 6) | 3% (1 to 6) | 6% (5 to 8.5) |
| SQLite upsert, WAL | 26% (16 to 30) | 42% (37 to 45) | 62.5% (61 to 64) |
| Mem0 OSS 2.2.1 | 24% (22 to 26) | 44% (37 to 46) | 64% (62 to 64.5) |
| Control: SQLite compare-and-set | 0% | 0% | 0% |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |

| Seen, then discarded by agent policy, jittered, median % (min to max) | 2 agents | 4 agents | 8 agents |
|---|---:|---:|---:|
| MEMORY.md, exact-line edit tool | 0% | 0% | 0% |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 0% | 0% | 0% |
| MCP reference memory server 2.0.0 | 20% (12 to 24) | 38% (33 to 38) | 53% (51 to 54) |
| SQLite upsert, WAL | 0% | 0% | 0% |
| Mem0 OSS 2.2.1 | 0% | 0% | 0% |
| Control: SQLite compare-and-set | 0% | 0% | 0% |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |

Per cell, medians with min to max over 5 runs:

| Backend, jittered | Agents | Acked writes | Silently lost | Seen, then discarded | All lost | Writes refused | Rounds retried | Rounds given up | Store intact |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| MEMORY.md, exact-line edit tool | 2 | 50 | 2 (0 to 5) | 0 | 2 (0 to 5) | 14 (7 to 17) | 11 (6 to 13) | 0 | 5/5 |
| MEMORY.md, exact-line edit tool | 4 | 100 | 6 (2 to 10) | 0 | 6 (2 to 10) | 62 (50 to 78) | 34 (31 to 44) | 0 | 5/5 |
| MEMORY.md, exact-line edit tool | 8 | 200 | 21 (18 to 30) | 0 | 21 (18 to 30) | 240 (231 to 263) | 100 (91 to 101) | 0 | 5/5 |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 2 | 50 | 24 (23 to 25) | 0 | 24 (23 to 25) | 0 | 0 | 0 | 4/5 |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 4 | 100 | 73 (73 to 75) | 0 | 73 (73 to 75) | 0 | 0 | 0 | 1/5 |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 8 | 200 | 174 (172 to 175) | 0 | 174 (172 to 175) | 0 | 0 | 0 | 1/5 |
| MCP reference memory server 2.0.0 | 2 | 50 | 0 (0 to 3) | 10 (6 to 12) | 10 (6 to 15) | 0 | 0 | 0 | 2/5 |
| MCP reference memory server 2.0.0 | 4 | 100 | 3 (1 to 6) | 38 (33 to 38) | 39 (39 to 42) | 0 | 0 | 0 | 0/5 |
| MCP reference memory server 2.0.0 | 8 | 200 | 12 (10 to 17) | 106 (102 to 108) | 118 (117 to 122) | 0 | 0 | 0 | 1/5 |
| SQLite upsert, WAL | 2 | 50 | 13 (8 to 15) | 0 | 13 (8 to 15) | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 4 | 100 | 42 (37 to 45) | 0 | 42 (37 to 45) | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 8 | 200 | 125 (122 to 128) | 0 | 125 (122 to 128) | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 2 | 50 | 12 (11 to 13) | 0 | 12 (11 to 13) | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 4 | 100 | 44 (37 to 46) | 0 | 44 (37 to 46) | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 8 | 200 | 128 (124 to 129) | 0 | 128 (124 to 129) | 0 | 0 | 0 | 5/5 |
| Control: SQLite compare-and-set | 2 | 50 | 0 | 0 | 0 | 15 (6 to 16) | 13 (5 to 13) | 0 | 5/5 |
| Control: SQLite compare-and-set | 4 | 100 | 0 | 0 | 0 | 69 (58 to 70) | 37 (34 to 39) | 0 | 5/5 |
| Control: SQLite compare-and-set | 8 | 200 | 0 | 0 | 0 | 296 (267 to 304) | 108 (96 to 113) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 2 | 50 | 0 | 0 | 0 | 14 (8 to 17) | 11 (6 to 12) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 4 | 100 | 0 | 0 | 0 | 64 (52 to 72) | 36 (29 to 41) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 8 | 200 | 0 | 0 | 0 | 319 (289 to 327) | 113 (100 to 116) | 0 | 5/5 |

No run had a harness or backend error. No agent process started late.

Why a store was not intact, in runs out of 5 at 2, 4 and 8 agents:
- Write tool, a broken line: 1, 4 and 4. The edit tool never left a broken line.
  2 writers truncated the file at once. The shorter write left the tail of the longer one.
- Reference server, a key with 2 observations at the end: 3, 5 and 4. Its JSONL file was never broken.
  It locks the file for each call and replaces it with a rename.

## Results, lockstep think time

The same grid with every think exactly 20 ms.

| Silently lost, lockstep, median % (min to max) | 2 agents | 4 agents | 8 agents |
|---|---:|---:|---:|
| MEMORY.md, exact-line edit tool | 4% (0 to 10) | 13% (8 to 16) | 13.5% (13.5 to 15.5) |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 50% (48 to 50) | 75% (73 to 75) | 87% (86.5 to 87.5) |
| MCP reference memory server 2.0.0 | 0% | 5% (1 to 5) | 6% (4 to 6.5) |
| SQLite upsert, WAL | 24% (18 to 26) | 40% (39 to 45) | 63.5% (62 to 65.5) |
| Mem0 OSS 2.2.1 | 24% (22 to 26) | 42% (42 to 46) | 63% (62 to 64.5) |
| Control: SQLite compare-and-set | 0% | 0% | 0% |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |

| Seen, then discarded by agent policy, lockstep, median % (min to max) | 2 agents | 4 agents | 8 agents |
|---|---:|---:|---:|
| MEMORY.md, exact-line edit tool | 0% | 0% | 0% |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 0% | 0% | 0% |
| MCP reference memory server 2.0.0 | 20% (16 to 24) | 39% (36 to 40) | 54% (52.5 to 56) |
| SQLite upsert, WAL | 0% | 0% | 0% |
| Mem0 OSS 2.2.1 | 0% | 0% | 0% |
| Control: SQLite compare-and-set | 0% | 0% | 0% |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |

| Backend, lockstep | Agents | Acked writes | Silently lost | Seen, then discarded | All lost | Writes refused | Rounds retried | Rounds given up | Store intact |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| MEMORY.md, exact-line edit tool | 2 | 50 | 2 (0 to 5) | 0 | 2 (0 to 5) | 10 (7 to 13) | 7 (4 to 10) | 0 | 5/5 |
| MEMORY.md, exact-line edit tool | 4 | 100 | 13 (8 to 16) | 0 | 13 (8 to 16) | 53 (40 to 60) | 34 (28 to 36) | 0 | 5/5 |
| MEMORY.md, exact-line edit tool | 8 | 200 | 27 (27 to 31) | 0 | 27 (27 to 31) | 259 (251 to 275) | 96 (92 to 106) | 0 | 5/5 |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 2 | 50 | 25 (24 to 25) | 0 | 25 (24 to 25) | 0 | 0 | 0 | 4/5 |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 4 | 100 | 75 (73 to 75) | 0 | 75 (73 to 75) | 0 | 0 | 0 | 1/5 |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 8 | 200 | 174 (173 to 175) | 0 | 174 (173 to 175) | 0 | 0 | 0 | 0/5 |
| MCP reference memory server 2.0.0 | 2 | 50 | 0 | 10 (8 to 12) | 10 (8 to 12) | 0 | 0 | 0 | 2/5 |
| MCP reference memory server 2.0.0 | 4 | 100 | 5 (1 to 5) | 39 (36 to 40) | 41 (40 to 45) | 0 | 0 | 0 | 2/5 |
| MCP reference memory server 2.0.0 | 8 | 200 | 12 (8 to 13) | 108 (105 to 112) | 120 (114 to 121) | 0 | 0 | 0 | 0/5 |
| SQLite upsert, WAL | 2 | 50 | 12 (9 to 13) | 0 | 12 (9 to 13) | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 4 | 100 | 40 (39 to 45) | 0 | 40 (39 to 45) | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 8 | 200 | 127 (124 to 131) | 0 | 127 (124 to 131) | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 2 | 50 | 12 (11 to 13) | 0 | 12 (11 to 13) | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 4 | 100 | 42 (42 to 46) | 0 | 42 (42 to 46) | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 8 | 200 | 126 (124 to 129) | 0 | 126 (124 to 129) | 0 | 0 | 0 | 5/5 |
| Control: SQLite compare-and-set | 2 | 50 | 0 | 0 | 0 | 14 (7 to 17) | 11 (6 to 14) | 0 | 5/5 |
| Control: SQLite compare-and-set | 4 | 100 | 0 | 0 | 0 | 64 (60 to 78) | 35 (32 to 35) | 0 | 5/5 |
| Control: SQLite compare-and-set | 8 | 200 | 0 | 0 | 0 | 317 (305 to 324) | 99 (86 to 106) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 2 | 50 | 0 | 0 | 0 | 13 (11 to 19) | 11 (6 to 13) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 4 | 100 | 0 | 0 | 0 | 71 (56 to 81) | 36 (27 to 39) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 8 | 200 | 0 | 0 | 0 | 345 (312 to 364) | 108 (89 to 110) | 0 | 5/5 |

Lockstep broken lines: edit tool 0, 0 and 0, write tool 1, 4 and 5, in runs out of 5. Reference server with 2 values at the end: 3, 3 and 5.

## What it shows

- With no check on the write, silent losses grow with the number of agents. Each backend acked every write.
- At 8 agents with jitter, SQLite lost 62.5% silently, Mem0 64%, and the write tool 87%.
- The edit tool lost 10.5% silently at 8 agents. Its check closes most of the gap, but not the race between its 2nd read and its write.
- The reference server lost 6% silently at 8 agents. Another 53% were seen by a writer, then discarded.
  It never wrote a stale value over a newer one. It kept both as 2 observations, and the next writer deleted both.
  So most of its losses were not silent. Nothing told the agent which of the 2 values was current.
- AtticDB lost 0 writes in all 30 runs. So did SQLite compare-and-set.
- Every check costs retries. At 8 agents with jitter, AtticDB refused a median of 319 writes, compare-and-set 296, and the edit tool 240.
- Jitter changed little. Each agent spends almost all its time between read and write.
  So agents overlap whether or not their reads line up. The share of time spent thinking matters, not alignment.
- SQLite and Mem0 lost about the same share. Both are last write wins on 1 key, and saw the same key choices.

## Not measured

- Real agents or models. These agents are scripts that think for 10 to 30 ms.
  A real agent thinks for seconds, then often idles for minutes before its next edit.
  Collisions depend on how much of the time agents spend between read and write. Real teams would likely collide less.
- Real edit tools. The edit arm models exact-text replace. A shipped tool may also check the file's mtime, or write through a temp file.
- A lock on the markdown file.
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

The JSON keeps every write, so the counts can be checked without the harness's own totals.
Each row's `writes` holds 1 record per round: `[key index, tag, after, acked, conflicts]`, plus `seen` when not empty.
`final` holds every value each key held at the end. This recomputes a row's counts:

```python
from research.team_memory_eval import expand, losses
losses(expand(row["writes"]), row["final"])   # {"acked", "lost", "silent", "seen_discarded"}
```

The unit tests need no server and no network:

```sh
python3 -m pytest -q research/test_team_memory_eval.py
```
