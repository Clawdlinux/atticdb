# Many agents, one memory: lost updates, 2026-12-05

Several coding agents share decisions through 1 memory. Each one reads a decision, thinks, then writes a new one.
This test counts acked writes whose effect is not in the final state, and that no writer ever read.
We call those silently lost.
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
- Every value the agent reads, on every try, is recorded. If the key holds 2 or more values, it builds on the last one.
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

Per key, start at each value left in the store. Follow the `after` tags back to `seed`. That is the final value's history chain.
Lost: acked, but not in the history chain of any value left in the store. Its effect is not in the final state.
A write a later write built on can still be lost, when that later write is lost too.
For example: A after seed, B after A, and the final value C after seed. A and B are both lost.

Lost writes split in 2:
- Silently lost: lost, and no writer ever read it, on any try. This is the headline.
- Lost after a writer read it: some writer read it, to build on or as a 2nd value. In the example, B's writer read A.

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
| MEMORY.md, exact-line edit tool | 4% (2 to 8) | 7% (3 to 12) | 8% (4.5 to 14) |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 16% (10 to 26) | 32% (30 to 35) | 43% (41 to 46) |
| MCP reference memory server 2.0.0 | 0% | 0% | 0% |
| SQLite upsert, WAL | 20% (16 to 26) | 33% (29 to 37) | 41.5% (34 to 44.5) |
| Mem0 OSS 2.2.1 | 22% (18 to 24) | 34% (33 to 40) | 40% (37.5 to 45.5) |
| Control: SQLite compare-and-set | 0% | 0% | 0% |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |

| Lost after a writer read it, jittered, median % (min to max) | 2 agents | 4 agents | 8 agents |
|---|---:|---:|---:|
| MEMORY.md, exact-line edit tool | 0% | 0% | 0% |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 36% (22 to 40) | 43% (40 to 43) | 44% (41 to 46.5) |
| MCP reference memory server 2.0.0 | 24% (18 to 28) | 42% (38 to 46) | 59% (58 to 61) |
| SQLite upsert, WAL | 4% (0 to 6) | 10% (7 to 12) | 21.5% (19.5 to 28.5) |
| Mem0 OSS 2.2.1 | 2% (0 to 2) | 8% (6 to 9) | 22.5% (18.5 to 24) |
| Control: SQLite compare-and-set | 0% | 0% | 0% |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |

Per cell, medians with min to max over 5 runs:

| Backend, jittered | Agents | Acked writes | Silently lost | Lost after a writer read it | All lost | Writes refused | Rounds retried | Rounds given up | Store intact |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| MEMORY.md, exact-line edit tool | 2 | 50 | 2 (1 to 4) | 0 | 2 (1 to 4) | 14 (8 to 15) | 9 (6 to 12) | 0 | 4/5 |
| MEMORY.md, exact-line edit tool | 4 | 100 | 7 (3 to 12) | 0 | 7 (3 to 12) | 69 (50 to 72) | 36 (29 to 38) | 0 | 5/5 |
| MEMORY.md, exact-line edit tool | 8 | 200 | 16 (9 to 28) | 0 | 16 (9 to 28) | 266 (226 to 298) | 100 (97 to 118) | 0 | 4/5 |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 2 | 50 | 8 (5 to 13) | 18 (11 to 20) | 25 (23 to 27) | 0 | 0 | 0 | 5/5 |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 4 | 100 | 32 (30 to 35) | 43 (40 to 43) | 74 (73 to 75) | 0 | 0 | 0 | 3/5 |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 8 | 200 | 86 (82 to 92) | 88 (82 to 93) | 174 (172 to 175) | 0 | 0 | 0 | 1/5 |
| MCP reference memory server 2.0.0 | 2 | 50 | 0 | 12 (9 to 14) | 12 (9 to 14) | 0 | 0 | 0 | 3/5 |
| MCP reference memory server 2.0.0 | 4 | 100 | 0 | 42 (38 to 46) | 42 (38 to 46) | 0 | 0 | 0 | 2/5 |
| MCP reference memory server 2.0.0 | 8 | 200 | 0 | 118 (116 to 122) | 118 (116 to 122) | 0 | 0 | 0 | 0/5 |
| SQLite upsert, WAL | 2 | 50 | 10 (8 to 13) | 2 (0 to 3) | 12 (8 to 16) | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 4 | 100 | 33 (29 to 37) | 10 (7 to 12) | 43 (38 to 45) | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 8 | 200 | 83 (68 to 89) | 43 (39 to 57) | 126 (122 to 128) | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 2 | 50 | 11 (9 to 12) | 1 (0 to 1) | 11 (10 to 12) | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 4 | 100 | 34 (33 to 40) | 8 (6 to 9) | 42 (40 to 46) | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 8 | 200 | 80 (75 to 91) | 45 (37 to 48) | 126 (123 to 128) | 0 | 0 | 0 | 5/5 |
| Control: SQLite compare-and-set | 2 | 50 | 0 | 0 | 0 | 11 (10 to 18) | 10 (6 to 13) | 0 | 5/5 |
| Control: SQLite compare-and-set | 4 | 100 | 0 | 0 | 0 | 66 (62 to 72) | 37 (37 to 44) | 0 | 5/5 |
| Control: SQLite compare-and-set | 8 | 200 | 0 | 0 | 0 | 280 (265 to 312) | 104 (95 to 111) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 2 | 50 | 0 | 0 | 0 | 16 (8 to 17) | 10 (7 to 12) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 4 | 100 | 0 | 0 | 0 | 68 (62 to 79) | 36 (33 to 40) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 8 | 200 | 0 | 0 | 0 | 304 (286 to 319) | 109 (104 to 119) | 0 | 5/5 |

No run had a harness or backend error. No agent process started late.

Why a store was not intact, in runs out of 5 at 2, 4 and 8 agents:
- Write tool, a broken line: 0, 2 and 4. Edit tool, a broken line: 1, 0 and 1.
  2 writers truncated the file at once. The shorter write left the tail of the longer one.
- Reference server, a key with 2 observations at the end: 2, 3 and 5. Its JSONL file was never broken.
  It locks the file for each call and replaces it with a rename.

## Results, lockstep think time

The same grid with every think exactly 20 ms.

| Silently lost, lockstep, median % (min to max) | 2 agents | 4 agents | 8 agents |
|---|---:|---:|---:|
| MEMORY.md, exact-line edit tool | 8% (6 to 12) | 8% (7 to 10) | 17.5% (12.5 to 19) |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 24% (18 to 32) | 41% (32 to 45) | 52.5% (49.5 to 55) |
| MCP reference memory server 2.0.0 | 0% | 0% | 0% |
| SQLite upsert, WAL | 22% (16 to 24) | 34% (31 to 37) | 40.5% (38 to 44.5) |
| Mem0 OSS 2.2.1 | 22% (16 to 24) | 33% (31 to 37) | 41% (37.5 to 46.5) |
| Control: SQLite compare-and-set | 0% | 0% | 0% |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |

| Lost after a writer read it, lockstep, median % (min to max) | 2 agents | 4 agents | 8 agents |
|---|---:|---:|---:|
| MEMORY.md, exact-line edit tool | 0% | 0% | 0.5% (0 to 1) |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 26% (18 to 32) | 32% (30 to 42) | 35% (31.5 to 38) |
| MCP reference memory server 2.0.0 | 20% (20 to 24) | 39% (34 to 42) | 58% (57 to 61) |
| SQLite upsert, WAL | 2% (0 to 4) | 7% (6 to 11) | 21% (19 to 25) |
| Mem0 OSS 2.2.1 | 2% (0 to 4) | 8% (5 to 10) | 21% (17 to 24.5) |
| Control: SQLite compare-and-set | 0% | 0% | 0% |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |

| Backend, lockstep | Agents | Acked writes | Silently lost | Lost after a writer read it | All lost | Writes refused | Rounds retried | Rounds given up | Store intact |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| MEMORY.md, exact-line edit tool | 2 | 50 | 4 (3 to 6) | 0 | 4 (3 to 6) | 13 (9 to 18) | 8 (7 to 13) | 0 | 4/5 |
| MEMORY.md, exact-line edit tool | 4 | 100 | 8 (7 to 10) | 0 | 8 (7 to 10) | 58 (55 to 73) | 34 (28 to 42) | 0 | 5/5 |
| MEMORY.md, exact-line edit tool | 8 | 200 | 35 (25 to 38) | 1 (0 to 2) | 36 (27 to 38) | 249 (239 to 259) | 99 (90 to 100) | 0 | 5/5 |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 2 | 50 | 12 (9 to 16) | 13 (9 to 16) | 25 (24 to 25) | 0 | 0 | 0 | 3/5 |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 4 | 100 | 41 (32 to 45) | 32 (30 to 42) | 74 (73 to 75) | 0 | 0 | 0 | 2/5 |
| MEMORY.md, write tool rewrites the whole file from its earlier read | 8 | 200 | 105 (99 to 110) | 70 (63 to 76) | 174 (173 to 175) | 0 | 0 | 0 | 1/5 |
| MCP reference memory server 2.0.0 | 2 | 50 | 0 | 10 (10 to 12) | 10 (10 to 12) | 0 | 0 | 0 | 2/5 |
| MCP reference memory server 2.0.0 | 4 | 100 | 0 | 39 (34 to 42) | 39 (34 to 42) | 0 | 0 | 0 | 0/5 |
| MCP reference memory server 2.0.0 | 8 | 200 | 0 | 116 (114 to 122) | 116 (114 to 122) | 0 | 0 | 0 | 1/5 |
| SQLite upsert, WAL | 2 | 50 | 11 (8 to 12) | 1 (0 to 2) | 12 (9 to 13) | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 4 | 100 | 34 (31 to 37) | 7 (6 to 11) | 40 (38 to 46) | 0 | 0 | 0 | 5/5 |
| SQLite upsert, WAL | 8 | 200 | 81 (76 to 89) | 42 (38 to 50) | 126 (120 to 128) | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 2 | 50 | 11 (8 to 12) | 1 (0 to 2) | 12 (9 to 13) | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 4 | 100 | 33 (31 to 37) | 8 (5 to 10) | 41 (41 to 44) | 0 | 0 | 0 | 5/5 |
| Mem0 OSS 2.2.1 | 8 | 200 | 82 (75 to 93) | 42 (34 to 49) | 124 (124 to 128) | 0 | 0 | 0 | 5/5 |
| Control: SQLite compare-and-set | 2 | 50 | 0 | 0 | 0 | 14 (8 to 16) | 10 (6 to 12) | 0 | 5/5 |
| Control: SQLite compare-and-set | 4 | 100 | 0 | 0 | 0 | 73 (57 to 79) | 34 (25 to 40) | 0 | 5/5 |
| Control: SQLite compare-and-set | 8 | 200 | 0 | 0 | 0 | 310 (284 to 328) | 101 (98 to 109) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 2 | 50 | 0 | 0 | 0 | 16 (9 to 18) | 11 (7 to 13) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 4 | 100 | 0 | 0 | 0 | 70 (63 to 74) | 36 (34 to 40) | 0 | 5/5 |
| AtticDB `atticdb mcp` | 8 | 200 | 0 | 0 | 0 | 340 (323 to 347) | 109 (99 to 116) | 0 | 5/5 |

Lockstep broken lines, in runs out of 5: edit tool 1, 0 and 0, write tool 2, 3 and 4.
Lockstep runs where the reference server ended with 2 values on a key: 3, 5 and 4.

## What it shows

- With no check on the write, losses grow with the number of agents. Each backend acked every write.
- At 8 agents with jitter, SQLite lost 41.5% silently, Mem0 40%, and the write tool 43%.
  Counting every lost write, read or not: SQLite 63%, Mem0 63%, the write tool 87%.
- In those 3 arms, a write that someone read can still be lost. A later write built on it, and then that write was lost too.
- The edit tool lost 8% silently at 8 agents. Its check closes most of the gap, but not the race between its 2nd read and its write.
- The reference server lost 0% silently, in every cell. It lost 59% at 8 agents, all after a writer read them.
  It never wrote a stale value over a newer one. It kept both as 2 observations, and the next writer deleted both.
  In the jittered run at 8 agents, a writer read 533 of its 595 lost writes as a 2nd value. The rest were read, built on, and lost with the later write.
  Nothing told the agent which of the 2 values was current.
- AtticDB lost 0 writes in all 30 runs. So did SQLite compare-and-set.
- Every check costs retries. At 8 agents with jitter, AtticDB refused a median of 304 writes, compare-and-set 280, and the edit tool 266.
- Jitter changed little for SQLite and Mem0. Each agent spends almost all its time between read and write.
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
`--think-ms` takes at most 1 range and 1 fixed time, since each is its own workload.
Each cell's agents get 600 s. After that the harness kills them and their backend children, and the run stops with an error.
`TMPDIR` must be short, since the AtticDB socket path must fit in 104 bytes.
Omit `--reference` or `--mem0-python` to skip that system. Mem0 is also skipped when Ollama doesn't answer.
Mem0's config names `qwen2.5:3b` as its LLM. With `infer=False` it never calls it.
The run took about 12 minutes.

The JSON keeps every write, so the counts can be checked without the harness's own totals.
Each row's `writes` holds 1 record per round: `[key index, tag, after, acked, conflicts]`.
A 6th field, `seen`, lists every other value the writer read on any try, when there is one.
`final` holds every value each key held at the end. This recomputes a row's counts:

```python
from research.team_memory_eval import expand, losses
losses(expand(row["writes"]), row["final"])   # {"acked", "lost", "silent", "lost_seen"}
```

The unit tests need no server and no network:

```sh
python3 -m pytest -q research/test_team_memory_eval.py
```
