# Comparison and test results

AtticDB runs locally and keeps explicit fact revisions. Its ranked search uses words. An opt-in build adds [hybrid search](../crates/atticdb/README.md#hybrid-search) with a local model.

| Tool | How it retrieves memory | Where it runs |
|---|---|---|
| AtticDB | Ranked word search and keyed fact lookup. Opt-in hybrid word and vector search | Local binary or self-hosted MCP |
| [Mem0](https://docs.mem0.ai/open-source/overview) | Embeddings with configurable retrieval components | Library or self-hosted server |
| [Walrus Memory](https://docs.wal.app/walrus-memory/sdk/overview) | Embedding-based recall | Relayer-backed, even with client-side embeddings |
| [MemPalace](https://github.com/MemPalace/mempalace) | Verbatim conversation text with semantic search, scoped by project and topic | Local Python package, ChromaDB by default |

These are documented differences, not measured rankings. We have not benchmarked Walrus Memory or MemPalace. Mem0 OSS is in the current truth, retry, delete and lost-update tests below, not a general recall ranking.

MemPalace mines past chats and finds what was said. AtticDB keeps what was decided: agents save rules and decisions as keyed facts with history, and the next agent gets them at chat start, in any connected app.

## Why not a file in git?

A CLAUDE.md or AGENTS.md in the repo is a fine place for rules that rarely change. Keep it. `atticdb setup` can import it.
AtticDB covers what a committed file doesn't:
- Agents write mid-session without a commit or a merge.
- 2 agents editing 1 rule get a conflict, not a silent overwrite.
- Your own rules under `user/` follow you across every repo, and stay out of the team's repo.
- Each fact keeps its revisions, so you can see when a rule changed and who changed it.

**Current truth:** A decision has 1 to 4 revisions, and chat repeats the old values. We checked whether search puts the current value first.
450 questions on synthetic data, page size 10. "Before" is hybrid search before facts first ([D131](design/0002-decision-log.md)).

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
See the [results](../research/truth_eval/results/2026-12-04-facts-first.md) for page size 5, every arm and the run.

![Current value first at page size 10. AtticDB hybrid rose from 56.9% to 68.9%. Hybrid kind=fact got 98.0%, embeddings only 27.8%, SQLite FTS5 24.0% and Mem0 34.9%. On the synonym phrasing hybrid gets 6.7%.](charts/truth.svg)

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
See the [correction eval](../research/locomo_retrieval/README.md#correction-handoff).

![Correction handoff: AtticDB refused 9 of 9 stale writes, the MCP reference memory server 0 of 9. Both readers got the corrected value 9 of 9.](charts/corrections.svg)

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

AtticDB saves once only when the caller passes [`op_id`](../crates/atticdb/README.md#retry-a-timed-out-write-with-op_id). Without it, a retry saves a 2nd copy, like a plain SQLite `INSERT`.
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
See the [results](../research/results/2026-12-03-retry-residue.md) for versions, commands and every column.

![Retry and delete residue over 9 runs each: AtticDB with op_id kept 1 copy 9 of 9, without op_id 0 of 9. AtticDB forget left marker bytes 9 of 9, forget then purge 0 of 9.](charts/retry_residue.svg)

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
AtticDB's difference is that `atticdb mcp` does the check for the agent, with no prompt or code change ([D107](design/0002-decision-log.md)). It also keeps every revision.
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
See the [results](../research/results/2026-12-05-team-memory.md) for the lockstep tables, every column, versions and the run.

![Silently lost updates, median of 5 runs, jittered think time. At 8 agents: markdown edit tool 8%, markdown write tool 43%, MCP reference server 0%, SQLite 41.5%, Mem0 40%, SQLite compare-and-set 0%, AtticDB 0%.](charts/team_memory.svg)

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
See the [Copilot results](../research/handoff_eval/results/2026-11-04-pilot.md) and the [Codex results](../research/handoff_eval/results/2026-11-29-codex.md).

![Agent handoff passes per direction, without vs with AtticDB: 4/6 vs 6/6, 2/5 vs 5/5, 0/3 vs 3/3, and 0/3 vs 2/7 for Claude Code to Codex.](charts/handoff.svg)

The chart plots the table's hand-audited passes with n under each pair. With n of 3 to 7 it shows direction, not effect size.

**Measured retrieval:** On LoCoMo, each retriever got the same 1 KiB text limit.

| Evidence recall | AtticDB ranked search | SQLite FTS5 BM25 |
|---|---:|---:|
| All 1,536 questions | 54.1% | 51.9% |
| 321 temporal questions | 63.2% | 62.0% |

SQLite was faster in this setup. It ran in process, while AtticDB used a Unix socket.
This tests evidence retrieval, not answer accuracy or whether an agent rejects an outdated fact.
See the [full results](../research/locomo_retrieval/results/2026-11-19-equal-budget.md) and [run command](../research/locomo_retrieval/README.md#how-to-run-it).
With opt-in [hybrid search](../crates/atticdb/README.md#hybrid-search), recall at 2 KiB rose from 60.6% to 63.6%. See the [hybrid results](../research/locomo_retrieval/results/2026-11-30-hybrid.md).

![LoCoMo evidence recall for AtticDB ranked, AtticDB hybrid and SQLite FTS5 BM25, at 1 KiB and 2 KiB budgets and at top 5, 10 and 20 turns.](charts/retrieval.svg)

The chart uses the hybrid run for all 3 arms, so ranked temporal at 1 KiB reads 63.5%, not 63.2%.
It measures evidence recall only. Hybrid is 1.5 points below ranked at top 5, and SQLite search was faster.
The charts come from `python3 research/charts.py`, which reads the numbers from the files cited under each chart.
