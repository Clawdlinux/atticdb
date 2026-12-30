# 0014: One source of truth for agent context

Status: proposal, 2026-12-03. No code yet. Plan: [2026-12-03-single-source-of-truth.md](https://github.com/Clawdlinux/atticdb/blob/75f5022/docs/plans/2026-12-03-single-source-of-truth.md).

## Why

Many teams put agent memory in a vector store. Every note and decision gets embedded, and search returns the nearest text.
That works until a decision changes. The old text and the new text are both still there, and they look the same to a cosine.

AtticDB's case is different. You run several agents, Claude Code, Codex and Copilot CLI, and context is scattered across their sessions.
AtticDB should be the 1 place that says what's true now. Facts have revisions, and a stale write is refused.
We claim that edge today, but we haven't measured it, and search doesn't use it yet.
This design does 3 things:
- proves the edge with a public benchmark
- makes search use it
- makes semantic search fast and solid enough for a team-sized store

## Who and how big

- 1 developer, 2 to 4 agents, 1 local store, 1k to 50k records. That's who uses it today.
- A small team on 1 self-hosted store, 100k to 1M records. That's the design-partner target.
- The hosted plan (draft #280) serves many tenants from 1 server, so CPU per query matters there.

## What a spike measured today

These come from 2 throwaway scripts in `research/truth_eval/spike/`, on main at `15a4f08`, Apple M4, $0. Task 1 turns the first into a harness.

**Current truth.** 150 topics, such as "payments retry limit", revised 1 to 4 times by different agents. 107 topics have more than 1 revision.
216 chat notes repeat old values ("earlier we set it to X"). The test asks 300 questions, 2 phrasings per topic.
The embeddings arm uses the same potion-base-8M model as AtticDB. It gave identical scores in 3 runs.

| Arm | Current value first | Old value in top 5 |
|---|---:|---:|
| Embeddings only, cosine | 42.3% | 70.7% |
| Embeddings, newest of top 5 | 28.3% | 70.7% |
| AtticDB hybrid search today | 65.0% | 71.3% |
| AtticDB hybrid, facts placed first in the top 5 | 100.0% | 71.3% |
| AtticDB words only | 37.3% | 71.0% |
| AtticDB, fact read by key | 100.0% | 0.0% |

2 agents read the same revision, then both wrote. AtticDB refused the second write 50 of 50 times. An append-only pile keeps both.

What it says:
- No embedding model can pick the current revision. Every revision is about equally close to the question.
- Picking the newest of the top 5 makes it worse, because later chat repeats old values.
- AtticDB has the answer as a fact, but hybrid search ranks the chat above it 35% of the time.
- The data is synthetic and templated. It shows the mechanism, not a field rate. Task 1 widens it.

**Hybrid search at scale.** Notes of 12 to 24 random words, 60 three-word queries, top 10.

| Notes | Words p50 / p95 | Hybrid p50 / p95 |
|---:|---:|---:|
| 1,000 | 0.11 / 0.14 ms | 0.24 / 0.26 ms |
| 10,000 | 0.14 / 0.18 ms | 1.06 / 1.19 ms |
| 50,000 | 0.15 / 0.19 ms | 4.47 / 4.84 ms |
| 100,000 | 0.17 / 0.22 ms | 8.81 / 9.42 ms |

Ingest ran at about 46,000 notes/s. The vector index caught up within 0.06 s at every size.
Hybrid cost grows linearly, about 88 µs per 1,000 vectors. At 1M that's about 90 ms and 1 core per query.
For 1 agent that's fine. For a hosted server it caps a core near 11 queries/s at 1M.
The scan in `VectorIndex::top` (`vector_index.rs:155`) converts each int8 code to f32, multiplies, and runs on 1 thread.
It also calls a visibility check per row under the word index's lock.

## Goals

1. When a current fact covers the question, search returns it first.
   - Target: the truth benchmark's "current value first" at 99% or more for hybrid and relevance search.
   - LoCoMo and LongMemEval may not drop by more than 0.5 points. They hold no facts, so they shouldn't move.
2. A committed, reproducible truth benchmark against embeddings only, SQLite FTS5 and Mem0, with a chart in the README.
3. Hybrid p95 at 100k notes at or under 3 ms, from 9.4 ms. At 1M, at or under 30 ms. No ANN.
4. Reliability:
   - The vector index survives the same crash rounds as the store.
   - A many-agent write test shows 0 lost updates.
   - A 1 hour soak shows flat memory.

## Non-goals

- ANN or HNSW. D121 rejected it. Revisit when a real store passes 1M vectors, or the hosted CPU budget says so.
- Pulling facts out of chat with an LLM. That's #267, off by default, separate work.
- A bigger embedding model.

## Anti-goals

- Turning AtticDB into a vector database. A change that raises recall but returns superseded values more often fails.
- A number in the README without a committed harness behind it.

## Approaches

For search:
- **A. Facts first (chosen).** Within the page a search would return anyway, current facts go above turns.
  A fact outside the page isn't pulled in. Add a `kind` filter (`fact` or `turn`) to search, so an agent can ask for facts only.
  It's cheap and it doesn't touch scoring. The spike shows it closes the whole gap on this data.
- **B. Mark stale turns.** Flag a turn that mentions a value a fact later replaced.
  It needs value matching inside free text, which is fragile. Later, if A isn't enough on real data.
- **C. Embeddings first.** Make vectors the main index and add metadata filters. Rejected. That's every vector store, and it drops the edge.

For speed:
- **S1. Integer scan (chosen).** Quantize the query to int8 once, then use int8 dot products into i32. The compiler vectorizes those on NEON and AVX2.
  Check visibility only for rows that would make the top k. Single thread.
  No new crate, no new file format.
- **S2. ANN index.** Rejected for now. See non-goals.

## Design

1. **Truth benchmark** (`research/truth_eval/`). It grows from the spike:
   - 3 phrasing families per topic.
   - Notes that name the topic in other words.
   - Topics with 1 revision as a control.
   - Arms:
     - embeddings only, same model
     - embeddings, newest of top 5
     - SQLite FTS5 over every statement
     - AtticDB words, hybrid, and fact by key
     - Mem0, optional, needs an LLM key and isn't run by default
   - Concurrent writers as their own table. Seeded and deterministic. Results under `research/truth_eval/results/`.
2. **Facts first.** In `Engine::search_ranked` (`engine.rs:1913`), both the hybrid and relevance paths fill a page, then order it facts first.
   The fill keeps its order otherwise. Newest order doesn't change.
   New decision row D131. `memory_search` and `GET /v1/search` take `kind=fact|turn`. The MCP tool text says so.
3. **Integer scan.** `VectorIndex::top` gets the S1 scan. First, a profile at 100k splits the time between dot products, `keep` and the heap.
   The S1 work then follows what the profile finds. New decision row D132.
4. **Reliability.**
   - Crash rounds for `VECTORS` in the sims: torn file, stale LSN, wrong model. Each must rebuild from the tape.
   - `bench/contention.py`: N agents loop `fact_get` then `fact_put` with `if_lsn` on a few hot keys. It reports conflicts, retries and lost updates, which must be 0.
   - A 1 hour soak, capped, sampling RSS each minute.
5. **Publish.** A README "current truth" table and chart, from the harness only. Post drafts for the owner.

Order: 1, then 2 and 3 in either order, then 4, then 5. Task 1 comes first so 2 and 3 are measured, not guessed.

## Settled after the builder check

- **MCP agents get the refusal too.** D107: `atticdb mcp` sends each `fact_set` with the LSN that client last saw for the key. The model never sees `if_lsn`.
  The contention bench runs both paths: HTTP with explicit `if_lsn`, and 2 `atticdb mcp` children.
- **"Current value first" is measured at page size 10, the MCP default, and at 5.**
  A hit counts when the first hit naming the topic, turn or fact, states the current value. That's the spike's metric, kept as is.
  The 99% target is for hybrid search. Relevance search is reported, not gated.
  If hybrid misses 99% on the wider data, we stop and report. We don't move to approach B in this plan. (My call.)
- **Guard against burying turn answers.** The truth benchmark adds questions only a turn answers, with unrelated facts in the store.
  Facts-first may not drop their "answer in page" rate by more than 1 point. If it does, a fact must also score at least half the page's top fused score to move up. (My call.)
- **The spike scripts** are copied into `research/truth_eval/` as task 1's first commit. The harness must reproduce 42.3% and 65.0% on the spike's data before widening it.
- **Goal 3 is single-thread CPU time per query.** That's what limits a hosted server.
  It's measured on the M4 and on a GitHub-hosted Ubuntu x86 runner, which costs $0.
  Threading isn't in this plan. It cuts wall time, not CPU. (My call.)
- **Mem0** reuses #295's setup: Mem0 OSS, local Ollama embeddings, local Qdrant, `add(infer=False)`. No API key, no spend.
  It runs when Ollama is present. The README chart ships without it if Ollama isn't there.
- **"Stale LSN"** means a `VECTORS` file ahead of the tape, or with a mismatched mark. That must rebuild, and the code already does.
  A file behind the tape loads and catches up, and a test pins that too. No behavior change.

## Left to the builder

- Exact phrasing templates and topic vocabulary for the benchmark, as long as they stay seeded.
- Wording of the `kind` parameter's errors.
