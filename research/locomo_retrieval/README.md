# LoCoMo retrieval benchmark

Does AtticDB's search find the turns that answer a question?
This harness scores that on LoCoMo, against a lexical baseline and a chance control.
It is stdlib only, and no answering model is involved.

## What it measures

- LoCoMo has 10 long conversations, each with questions labelled by their evidence turns (`dia_id`s).
- Each conversation goes into its own fresh AtticDB store, 1 note per turn.
- Every scored question runs through 6 arms, or 7 with `--semantic-model`. Each arm returns a ranked list of `dia_id`s.
- Each list is scored against LoCoMo's own `evidence` labels, for k = 5, 10 and 20:
  - `recall@k`: the share of a question's evidence ids in the top k, averaged over questions.
  - `hit@k`: the share of questions with at least 1 evidence id in the top k.
  - `tokens@k`: the bytes of the top-k turn contents divided by 4, averaged. This is "≈ tokens (bytes/4)".
- Latency is the median and p95 wall time of the search call, in ms.
  - Ingestion and server start are excluded.
  - p50 and p95 cover only questions where the arm ran a search. An arm with no content words runs none.
  - Arms 1 to 3, 6 and 7 go over the Unix socket. FTS5 runs in process, so it skips the IPC cost.
- Full context is the average bytes/4 of a whole conversation's turn contents.
- At 1,024 and 2,048 UTF-8 bytes, each arm keeps the longest ranked prefix of up to 20 whole turns.
  Turns aren't skipped or split to fit. Repeated ids count once. Prompt framing is not counted.
- The equal-budget report shows mean recall, mean bytes used, and the share that retrieves all labelled evidence.
  It reports all questions and the temporal slice separately.

## What it doesn't measure

- No QA accuracy. Nothing answers the questions, and nothing judges answers.
- No answering model or reranking. Only arm 7 uses embeddings, from a local model.
- The harness never reads a question's `answer`.
- Finding evidence is necessary for a good answer, but it is not enough.
- The temporal slice does not test whether an agent prefers a current fact over a superseded one.

## License

LoCoMo is CC BY-NC 4.0. None of it is in this repo, and none of it may be committed.
- The run downloads it at run time and checks its SHA-256. A mismatch stops the run.
- The tests use a hand-written fixture, `tests/fixture.py`. Its speakers and sentences are invented.
- `results.csv` stays in `--out` and is never committed. Its `query` column holds question words.
- `summary.md` holds numbers and ids only, never question or turn text.

## How to run it

```sh
cargo build --release --locked -p atticdb
python3 -m research.locomo_retrieval --atticdb "$PWD/target/release/atticdb" --out /tmp/locomo-out
```

Pass the binary as an absolute path. The harness runs it from a temp dir, so a relative path fails.

Options:
- `--cache-dir D`: where the checked dataset is cached. The default is `~/.cache/atticdb-locomo`.
- `--conversations N`: run only the first N conversations.
- `--seed S`: the random arm's seed. The default is 0.
- `--dataset PATH`: a local LoCoMo-shaped file instead of the download. Its hash is reported, not checked.
- `--semantic-model DIR`: adds arm 7. Each server starts with `--semantic-model DIR`. The binary needs the `semantic` feature.

To run arm 7, build with the feature and fetch the model once. The model is about 31 MB, MIT licensed:

```sh
cargo build --release --locked -p atticdb --features semantic
target/release/atticdb model fetch --dir /tmp/potion-base-8M
python3 -m research.locomo_retrieval --atticdb "$PWD/target/release/atticdb" \
  --semantic-model /tmp/potion-base-8M --out /tmp/locomo-out
```

After ingest, the run waits until `atticdb stats` shows `vector_index_lsn` at `durable_lsn`. So no question meets a partial vector index.

Each store's socket must fit in 104 bytes. If the temp dir is too long, set `TMPDIR=/tmp`.

Outputs, both in `--out` and written only when the whole run succeeds:
- `results.csv`: 1 row per question and arm. Columns are `sample_id`, `q_index`, `category`, `arm`, `query`, `retrieved` (the top 20 `dia_id`s), `n_evidence`, `recall@5/10/20`, `hit@5/10/20`, `tokens@5/10/20` and `ms`.
- `results.csv` also includes `recall@1024B`, `complete@1024B`, `bytes@1024B`, and the same fields for 2,048 bytes.
- `summary.md`: tables per arm and k, per arm and category at k = 10, and equal-budget scores.
  It also has latency, the counts and the run's provenance.

Tests:

```sh
cargo build --locked -p atticdb
ATTICDB_BIN=$PWD/target/debug/atticdb PYTHONDONTWRITEBYTECODE=1 PYTEST_DISABLE_PLUGIN_AUTOLOAD=1 \
  python3 -m pytest research/locomo_retrieval/tests -q
```

Tests that start a server skip when `ATTICDB_BIN` is unset.

## Correction handoff

This separate test runs AtticDB and the MCP reference memory server over stdio.
It uses 3 synthetic decisions: build runner, API encoding, and test fixture size.
There is no model, external dataset, or network service.

For each decision:

1. Writer A saves and then corrects a known value. Reader B looks up the current value by key.
2. B checks for native ordered history. AtticDB uses `fact_history`. The reference server has no revision tool.
3. Both clients read the correction before A writes again. B then attempts a different edit from the stale read.
4. B reads the result again. We record whether the stale edit was refused and which values are visible.

AtticDB uses `fact_set` and `fact_get`. The graph uses `add_observations`, `delete_observations`, and `open_nodes`.
A graph caller could keep its own archive or handle conflicts. This test does neither.
We do not time the tools or rank recall quality here.

Run on Unix with Node and an installed `@modelcontextprotocol/server-memory@2.0.0`:

```sh
cargo build --release --locked -p atticdb
TMPDIR=/tmp python3 -m research.correction_eval \
  --atticdb ./target/release/atticdb \
  --reference /path/to/node_modules/@modelcontextprotocol/server-memory/dist/index.js
```

For the integration test, set `ATTICDB_BIN` and `MCP_MEMORY_ENTRY` to those paths:

```sh
TMPDIR=/tmp python3 -m pytest -q research/test_correction_eval.py
```

The test skips without either setting. On 2026-11-19, all 3 fresh-store runs matched.
The run used Node 22.23.4 and AtticDB built at `7dfa70c`.

## The stores

- Each conversation gets a fresh temp dir with its own `ATTICDB_HOME`.
- The harness runs `atticdb init`, then `atticdb serve --listen none --unix-socket <dir>/s`.
- The client is `clients/python/atticdb_client.py`, with the token from the store's config.
- Each turn becomes 1 note: content `"<speaker>: <text>"`, meta `{"dia_id": ...}`, agent `locomo`, session `<sample_id>`.
- Turns go in session order, then turn order, in batches of up to 1,000.
- Session dates, summaries, observations and image captions are never used.
- The server is stopped and the dir deleted after each conversation, on errors too.

A failed search, a dead server or an unscorable reply stops the run with exit code 1.
It is never scored as 0 recall.

## The arms

The arms, the stopword list and k were fixed in the plan before any run.
Arm 6 was added later, fixed in [2026-11-13-search-ranking.md](https://github.com/Clawdlinux/atticdb/blob/75f5022/docs/plans/2026-11-13-search-ranking.md) before its first run.
Arm 7 was added with hybrid search (D121). Its fusion constants were fixed before its first run.

1. `atticdb-question`: the whole question as the search query, `limit` 100.
2. `atticdb-1word`: the question's rarest content word in this conversation.
3. `atticdb-2words`: the question's 2 rarest content words.
4. `fts5-bm25`: an in-memory SQLite FTS5 table over the same note contents.
   - The query is every content word, double-quoted and joined by ` OR `.
   - Results are ordered by `bm25()`, then rowid, and cut to 20.
5. `random`: a shuffle of every turn, seeded with `seed * 1_000_003 + question index`, cut to 20.
   - Top 5 is a prefix of top 20. It is the chance floor: recall@k is near k / turns.
6. `atticdb-ranked`: the whole question as the search query, `limit` 100, with `order=relevance`.
   - Arms 1 to 3 send no `order`, so they stay newest first.
7. `atticdb-hybrid`: the whole question as the search query, `limit` 100, with `order=hybrid`.
   - It runs only with `--semantic-model`.

Notes on arms 1 to 3:
- AtticDB search in newest order returns turns holding every query word, newest first.
- It matches each whitespace-separated word as a lowercase substring.
  - Every word must be present, filler words included. So a whole question almost never matches.
  - Arm 1 shows what happens when an agent passes the question as it is.
- A content word is a lowercase `[a-z0-9]+` token of 3 or more characters, not in `words.STOPWORDS`.
- "Rarest" means the fewest turns in the conversation hold it. Ties break alphabetically.
- Words the conversation never holds are skipped. With none left, the arm runs no search and returns nothing.
- The hits come in returned order. The first 20 are kept, and each k is scored from them.

Notes on arm 6:
- Ranked search keeps turns holding at least 1 query word.
- Each turn scores the summed IDF of the query words it holds. Ties go newest first.
- The server picks the query words itself. Its rules and stopwords are in `crates/atticdb-core/src/rank.rs`.
- `N` and each word's `df` come from the server's word index.
  - Right after ingest, the index may not have caught up. So the first questions can rank differently.
  - Over 4 runs, up to 16 of 1,536 arm 6 rows changed. Overall recall moved 0.2 points at most.
  - Arms 1 to 5 give the same rows on every run.

Notes on arm 7:
- The server fuses arm 6's ranking with the 100 most similar turns, by reciprocal rank fusion with k = 60.
- A hit needs no query word. The model is `minishlab/potion-base-8M`, read by the server itself.
- The run waits for the vector index. The word part has arm 6's index timing caveat.

## Questions and normalization

- LoCoMo has 1,986 questions. 446 are category 5, adversarial with no answer, and are excluded.
- That leaves 1,540 in categories 1 to 4: multi-hop, temporal, open-domain and single-hop.
- 4 open-domain questions have no evidence and are excluded. So 1,536 are scored.
- Evidence ids are normalized once at load, the same for every arm:
  - Each entry is split on `;`, `,` and whitespace.
  - `D<int>:<int>` loses leading zeros, so `D30:05` becomes `D30:5`.
  - Ids the conversation has no turn for are dropped. Duplicates are removed.
- On the real file this normalizes 10 questions and drops 4 ids. No question becomes unscorable.
- `summary.md` reports `category_5`, `empty_evidence`, `unscorable_evidence`, `normalized_questions` and `dropped_ids`.

## Reading the numbers next to Living Brain's

Living Brain's LoCoMo page reports 92.2% with GPT-5: https://docs.livingbrain.com/docs/benchmarks
- That is QA accuracy. A model reads retrieved memory and answers, and the answers are graded.
- These numbers are retrieval recall. No model answers anything here.
- So the 2 are different measures. Never put them side by side as scores.

What can't be compared:
- Latency. Their 592 ms covers search plus page reads in a hosted service. This run's p50 is a local substring scan.
- Context size. Their 9.4K tokens buy 92% QA accuracy. `tokens@k` here is for a far lower hit rate.
- Token units. Living Brain counts about 26K tokens for full context. This harness's bytes/4 gives about 19.2K for the same conversations.

High recall at small k is what any answering model needs first. Low recall caps what it can answer.
