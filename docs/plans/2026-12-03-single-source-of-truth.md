# Single Source of Truth Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Prove with a public benchmark that AtticDB returns the current truth where an embeddings-only store can't, make search put current facts first, make hybrid search 3x faster, and harden it.

**Architecture:**
- A seeded Python harness, `research/truth_eval`, measures "current value first" across embeddings-only, SQLite, Mem0 and AtticDB arms.
- The engine orders each relevance or hybrid page facts first, and search takes a `kind` filter.
- `VectorIndex::top` scans with int8 dot products and defers the visibility check.
- New tests and benches cover the vector file, write contention and a soak.

**Tech Stack:** Rust (atticdb-core, atticdb), Python 3 harnesses using numpy and `tokenizers` from the LongMemEval venv, the repo's `clients/python/atticdb_client.py`.

**Spec:** [docs/design/0014-single-source-of-truth.md](../design/0014-single-source-of-truth.md)

## Global Constraints

- No new Rust crate. No new on-disk format.
- No paid spend: no cloud VM, no LLM API. Mem0 runs only with local Ollama, `add(infer=False)`, as in `research/retry_residue_eval.py`.
- "Current value first" counts when the first hit naming the topic, turn or fact, states the topic's current value. It's measured at page size 10 and 5.
- Gates:
  - Hybrid "current value first" at 99% or more at page size 10.
  - Turn-answer guard drop at most 1 point.
  - LoCoMo and LongMemEval within 0.5 points of their 2026-11-30 and 2026-12-04 notes.
  - Hybrid p95 at 100k notes at or under 3 ms, single thread, on the M4 and the Ubuntu runner. At 1M, at or under 30 ms on the M4.
- If the hybrid gate misses on the wider data, stop and report. Don't start approach B.
- New decision rows: D131 (facts first and `kind`), D132 (integer scan). Keep rows in number order. Rebase if another PR took the number.
- Writing style for every doc, comment and commit: no em dashes, sentences under 20 words, digits for numbers.
- Commits are signed off (`git commit -s`), with no Co-authored-by trailer.

## Review Focus

- A query that names a fact's key, such as `repo/demo/payments/retry-limit`, returns that fact first. Test in Task 2.
- A page cut short by `max_bytes` still puts facts first among what it returns, and still returns its first hit. Test in Task 2.
- A forgotten fact never comes back through facts-first or `kind=fact`. Test in Task 2.
- A scoped token without read access to a key prefix gets none of those facts from `kind=fact`. Test in Task 2.
- `VectorIndex::top` on an empty tenant, or with a query of the wrong dimension, returns no rows and doesn't panic. Test in Task 3.

---

### Task 1: Truth benchmark harness

**Files:**
- Create: `research/truth_eval/__init__.py`, `__main__.py`, `data.py`, `embed.py`, `arms.py`, `run.py`, `README.md`
- Create: `research/truth_eval/tests/test_truth_eval.py`
- Create: `research/truth_eval/results/2026-12-XX-baseline.md` (date of the run)
- Start from: `research/truth_eval/spike/truth_spike.py`

**Interfaces:**
- Produces:
  - `data.corpus(seed: int, spike: bool) -> Corpus`. `Corpus` has `topics`, `notes`, `queries`, `guard`.
  - `data.value_of(text: str, topic: Topic) -> str | None`.
  - `data.judge(texts: list[str], topic: Topic) -> Verdict`. `Verdict` has `current_first: bool`, `stale_in_page: bool`, `missing: bool`.
  - `embed.Potion(model_dir: Path)`, callable on `list[str]`, returning an `np.ndarray` of shape `(n, 256)`, L2-normalised.
  - `run.run(atticdb: str, model: Path, seed: int, page: int, mem0: bool) -> dict`. It returns per-arm rows and latencies.
  - CLI: `python -m research.truth_eval run --atticdb <bin> --semantic-model <dir> [--spike] [--page 10] [--mem0]`.
- Consumes: `research.locomo_retrieval.run.Store` and `wait_vectors`, and `atticdb_client.Client.fact_put/append/search/fact_get`.

- [ ] **Step 1: Copy the spike in as `data.py`, `embed.py` and `run.py`, unchanged in behavior. Commit it as the starting point.**

- [ ] **Step 2: Write the failing unit tests**

```python
def test_value_of_prefers_the_longest_match():
    t = topic("gateway secrets store", ["Vault", "Azure Key Vault"])
    assert data.value_of("The gateway secrets store is Azure Key Vault.", t) == "Azure Key Vault"

def test_value_of_needs_whole_words():
    t = topic("cache TTL", ["5 minutes", "15 minutes"])
    assert data.value_of("The cache TTL is 15 minutes.", t) == "15 minutes"

def test_judge_counts_the_first_hit_that_names_the_topic():
    t = topic("cache TTL", ["5 minutes", "15 minutes"])
    v = data.judge(["unrelated", "Earlier we set the cache TTL to 5 minutes.", "The cache TTL is 15 minutes."], t)
    assert (v.current_first, v.stale_in_page, v.missing) == (False, True, False)

def test_the_corpus_is_seeded():
    assert data.corpus(7, spike=False) == data.corpus(7, spike=False)

def test_the_spike_corpus_is_the_spike():
    c = data.corpus(7, spike=True)
    assert (len(c.topics), sum(len(t.revs) for t in c.topics), len(c.notes)) == (150, 366, 216)
```

- [ ] **Step 3: Run them**

Run: `PYTEST_DISABLE_PLUGIN_AUTOLOAD=1 python3 -m pytest -q research/truth_eval/tests`
Expected: FAIL until `data` exposes these names.

- [ ] **Step 4: Implement the names above, then rerun.** Expected: PASS.

- [ ] **Step 5: Reproduce the spike**

Run: `TMPDIR=/tmp python -m research.truth_eval run --atticdb <bin> --semantic-model <potion> --spike --page 5`
Expected: embeddings 42.3%, AtticDB hybrid 65.0%, fact by key 100.0%.

- [ ] **Step 6: Widen the data when `spike=False`**
  - 3 phrasing families per topic: "what is X now", "which X do we use", and a phrasing without the attribute word, from a fixed synonym table.
  - Notes that name the topic with a synonym.
  - Every topic with 1 revision stays as a control.
  - 100 guard questions that only a turn answers, with 50 unrelated facts in the store. `guard` holds them.
  - Test: `test_wide_corpus_has_controls_and_guard_questions` asserts at least 30 single-revision topics and exactly 100 guard questions.

- [ ] **Step 7: Add arms in `arms.py`**
  - `sqlite_fts5`: every statement and note in 1 FTS5 table, bm25 order.
  - `mem0`: only with `--mem0`. Reuse `retry_residue_eval.mem0_child` setup, `add(infer=False)`, `search`.
  - The report prints both page sizes and the guard rate per arm.

- [ ] **Step 8: Run it 3 times and write the baseline note.** Its numbers must match across runs. Follow the format of `research/longmemeval/results/2026-12-04-index-wait.md`.

- [ ] **Step 9: Commit**

```bash
git add research/truth_eval
git commit -s -m "research(truth_eval): measure whether search returns the current truth"
```

### Task 2: Facts first and a `kind` filter

**Files:**
- Modify: `crates/atticdb-core/src/engine.rs`:
  - `SearchQuery` (around line 259): add a `kind` field.
  - `search_ranked` (around line 1913): add the ordering. It covers both the hybrid branch (around line 2031) and the relevance branch.
- Modify: every `SearchQuery { .. }` literal in `crates/` (34 sites). Each gets `kind: None`.
- Modify: `crates/atticdb/src/api.rs` `search` (around line 885), and `crates/atticdb/src/mcp.rs` `memory_search` schema (around line 476) and its handler.
- Modify: `docs/design/0002-decision-log.md` (D131), `README.md` search docs.
- Test: `crates/atticdb-core/src/engine.rs` tests, `crates/atticdb/tests/it/api.rs`, `crates/atticdb/tests/it/mcp.rs`, `crates/atticdb/tests/it/scope.rs`.

**Interfaces:**
- Produces:
  - `pub enum SearchKind { Fact, Turn }` in `engine.rs`.
  - `SearchQuery.kind: Option<SearchKind>`.
  - HTTP `GET /v1/search?kind=fact|turn`. Any other value is a 400 with `kind must be fact or turn`.
  - MCP `memory_search` property `"kind": {"type": "string", "enum": ["fact", "turn"]}`.
- Consumes: Task 1's CLI for the gate.

- [ ] **Step 1: Write the failing engine tests**
  - `relevance_and_hybrid_pages_put_current_facts_first`:
    - Seed 3 turns and 1 fact, all matching "retry limit". The fact is not the best word match.
    - Assert `hits[0]` is `Hit::Fact`, and the turns follow in their old relative order.
    - Hybrid half is under `#[cfg(feature = "semantic")]`.
  - `newest_order_is_unchanged`: same store, `SearchOrder::Newest`. The hit order equals the order before this change, newest first.
  - `a_fact_outside_the_page_is_not_pulled_in`: `limit` 2, 5 better-matching turns and 1 weak fact. Assert no `Hit::Fact` in the page.
  - `kind_fact_returns_only_facts_and_fills_the_page`: 20 turns, 3 facts, `kind: Some(Fact)`, `limit` 3. Assert exactly the 3 facts.
  - `a_query_naming_a_key_returns_that_fact_first` (Review Focus).
  - `a_byte_capped_page_still_puts_facts_first` (Review Focus): `max_bytes` fits 2 hits. Assert the first is the fact.
  - `a_forgotten_fact_never_comes_back` (Review Focus): forget the fact. Assert no hit with its key under any `kind` or order.

- [ ] **Step 2: Run them**

Run: `cargo test -p atticdb-core --locked --features semantic facts_first kind_ forgotten_fact byte_capped naming_a_key`
Expected: FAIL. The order isn't changed yet and `kind` doesn't exist.

- [ ] **Step 3: Implement**
  - Add `SearchKind` and `SearchQuery.kind`.
  - In both ranked branches, the page fills as today, skipping hits whose kind doesn't match. Then it's stably partitioned with facts first.
  - `Newest` applies `kind` as a skip and keeps its order and cursor.

- [ ] **Step 4: Run the engine tests again.** Expected: PASS.

- [ ] **Step 5: Write the failing surface tests**
  - `api.rs`: `search_takes_kind` (fact-only page over HTTP) and `search_rejects_an_unknown_kind` (400, message as above).
  - `mcp.rs`: `memory_search_takes_kind`.
  - `scope.rs`: `kind_fact_hides_keys_a_scoped_token_cannot_read` (Review Focus).

- [ ] **Step 6: Wire HTTP and MCP, then run**

Run: `cargo test -p atticdb --locked --features semantic --test it search_ kind memory_search_takes_kind`
Expected: PASS. Then run the full `cargo test --workspace --locked`.

- [ ] **Step 7: Gate**
  - Task 1's harness at `--page 10` and `--page 5`: hybrid at 99% or more, guard drop at most 1 point.
  - LoCoMo arm 7 and LongMemEval retrieval: within 0.5 points.
  - If the guard drops more than 1 point, add the design's fallback: a fact moves up only if its fused score is at least half the page's top. Rerun.
  - If hybrid is under 99%, stop and report.

- [ ] **Step 8: Write D131 and the README search docs. Commit.**

```bash
git commit -s -m "feat(search): put current facts first and filter by kind"
```

### Task 3: Integer vector scan

**Files:**
- Modify: `crates/atticdb-core/src/vector_index.rs` `VectorIndex::top` (around line 155).
- Create: `bench/hybrid_scale.py`, from `research/truth_eval/spike/scale_spike.py`.
- Create: `.github/workflows/bench-hybrid.yml`, `workflow_dispatch` only, on `ubuntu-latest`.
- Modify: `docs/design/0002-decision-log.md` (D132), `bench/RESULTS.md`.

**Interfaces:**
- Produces:
  - `VectorIndex::top` keeps its signature and its tie order: equal scores go newest first.
  - `bench/hybrid_scale.py <bin> <model> <sizes...>` prints the spike's table.
- Consumes: nothing from Tasks 1 to 2.

- [ ] **Step 1: Profile before changing anything**
  - Run `bench/hybrid_scale.py` at 100000 with the server under macOS `sample <pid> 10`.
  - Record the split between dot products, `keep` and the heap in the PR body.
  - If `keep` is over half, do Step 4's deferral first.

- [ ] **Step 2: Write the failing tests in `vector_index.rs` `mod tests`**
  - `integer_scan_matches_the_float_scan`:
    - 2,000 seeded random unit vectors and 50 queries.
    - The top 10 LSNs equal a reference float scan's, kept in the test as `fn top_reference`.
    - A tie broken differently counts only if both scores are within 1e-6.
  - `top_on_an_empty_tenant_or_wrong_dimension_is_empty` (Review Focus).
  - `keep_is_not_called_for_rows_that_cannot_make_the_top`: a counting `keep` over 10,000 rows with `k` 10 is called fewer than 10,000 times.

- [ ] **Step 3: Run them**

Run: `cargo test -p atticdb-core --locked --features semantic vector_index`
Expected: the `keep` count test FAILS today. The other 2 pass and pin today's behavior.

- [ ] **Step 4: Implement**
  - Quantize the query once with the existing `quantize` helper.
  - The dot product becomes `codes.iter().zip(&q8).map(|(&a, &b)| i32::from(a) * i32::from(b)).sum::<i32>()`, scaled by both scales.
  - Call `keep(lsn)` only when the score beats the heap's minimum, or the heap holds fewer than `k`.

- [ ] **Step 5: Run the tests again.** Expected: PASS.

- [ ] **Step 6: Gate**
  - `bench/hybrid_scale.py <bin> <model> 1000 10000 100000 1000000` on the M4: p95 at 100k at or under 3 ms, at 1M at or under 30 ms.
  - Run `gh workflow run bench-hybrid.yml`. Its 100k p95 must also be at or under 3 ms.
  - LoCoMo arm 7 scores must be unchanged to 1 decimal place.

- [ ] **Step 7: Write D132 and the `bench/RESULTS.md` rows. Commit.**

```bash
git commit -s -m "perf(vectors): scan int8 codes with integer dot products"
```

### Task 4: Reliability

**Files:**
- Test: `crates/atticdb-core/src/vector_file.rs` and `vector_index.rs` `mod tests`
- Create: `bench/contention.py`, `bench/test_contention.py`, `bench/soak.py`
- Modify: `bench/RESULTS.md`

**Interfaces:**
- Produces:
  - `bench/contention.py --agents 8 --keys 4 --rounds 200 --path http|mcp`. It prints commits, conflicts, retries and lost updates.
  - `contention.lost_updates(history: list[dict], commits: dict[str, int]) -> int`.
  - `bench/soak.py --minutes 60`. It prints RSS per minute and exits non-zero if the last 30 minutes grew over 5%.

- [ ] **Step 1: Write the vector file tests. Each opens an engine with a damaged `VECTORS` and asserts what happens.**
  - Each of these rebuilds from the tape, with search results equal to a fresh build's:
    - `a_vectors_file_ahead_of_the_tape_rebuilds`
    - `a_vectors_file_with_a_mismatched_mark_rebuilds`
    - `a_vectors_file_for_another_model_rebuilds`
    - `a_torn_vectors_file_rebuilds`, truncated at 3 offsets
  - `a_vectors_file_behind_the_tape_loads_and_catches_up`: loads without a rebuild, then reaches `durable_lsn`.
  - Some may already be covered by `files_round_trip_and_reject_damage`. Reuse it where it already asserts the outcome, and add only what's missing.

- [ ] **Step 2: Run them**

Run: `cargo test -p atticdb-core --locked --features semantic vectors_file`
Expected: PASS. They pin today's behavior. Any FAIL is a bug: stop and report it.

- [ ] **Step 3: Write `bench/test_contention.py`**
  - `test_lost_updates_is_zero_when_every_commit_is_in_history`.
  - `test_lost_updates_counts_a_commit_missing_from_history`.
  - Implement `lost_updates`, run `python3 -m pytest -q bench/test_contention.py`, expect PASS.

- [ ] **Step 4: Implement `bench/contention.py`**
  - The HTTP path loops `fact_get`, then `fact_put` with `if_lsn`, retrying on `Conflict`.
  - The MCP path drives 2 `atticdb mcp` children over stdio JSON-RPC with `fact_get` and `fact_set`.
  - Both read `fact_history` at the end.
  - Run both paths. Expected: lost updates 0, conflicts above 0.

- [ ] **Step 5: Implement and run `bench/soak.py --minutes 60` with `timeout 4200`**
  - Mixed load: 70% append, 20% `fact_put`, 10% hybrid search.
  - Expected: exit 0.

- [ ] **Step 6: Record results in `bench/RESULTS.md`. Commit.**

```bash
git commit -s -m "test(reliability): vector file damage, write contention and a soak"
```

### Task 5: Publish

**Files:**
- Modify: `README.md` "Memory comparison" section, adding a "Current truth" table and chart.
- Modify: `research/charts.py`. It adds a `truth` chart and writes `docs/charts/truth.svg`.
- Create: post drafts in the session's `post-drafts-charts.md`, not in the repo.

- [ ] **Step 1: Rerun Task 1's harness on the final main 3 times. Write `research/truth_eval/results/<date>-facts-first.md` with before and after.**
- [ ] **Step 2: Add the chart. Run `python3 research/charts.py` and check that `docs/charts/truth.svg` renders.**
- [ ] **Step 3: Write the README rows, every one from the results note, with losses shown.**
- [ ] **Step 4: Draft the LinkedIn and X posts for the owner. Don't post.**
- [ ] **Step 5: Commit**

```bash
git commit -s -m "docs(readme): current truth results and chart"
```
