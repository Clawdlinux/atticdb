# Truth benchmark

Does search hand an agent the current value of a decision, or a superseded one?
This harness answers that on seeded synthetic data. It started as `spike/truth_spike.py`, which stays as it was.
Design: [0014](../../docs/design/0014-single-source-of-truth.md).

## The data

A topic is 1 decision, such as "payments retry limit". 10 services times 15 attributes make 150 topics.
Each topic is revised 1 to 4 times, by different agents. Each revision is a fact on 1 key.
The last revision is the current value. Chat notes repeat old values.

`--spike` rebuilds the spike's data exactly: 366 revisions, 216 notes, 2 phrasings per topic.
Without `--spike` the data is wider:

- 3 phrasings per topic: "what is the X now?", "which X do we use?", and a synonym phrasing.
  The synonym phrasing drops the attribute's words. It uses a fixed table in `data.py`, such as "max attempts" for "retry limit".
- Each old value gets 2 notes. 1 names the topic by its subject, 1 by its synonym.
- Revision counts 1 to 4 come in equal shares. About a quarter of topics have 1 revision. They are the controls.
- 100 guard questions. Each asks for a detail that only 1 chat turn holds.
  50 unrelated facts, about offices, sit in the store with them.
- All writes are interleaved in a seeded order. Each topic keeps its own order.

## The metrics

- **Current value first.** Take the first hit that names the topic, turn or fact. It must state the current value.
  This is the spike's judge, kept as is. A hit names a topic when it holds the subject or the synonym.
- **Old value in page.** Some hit that names the topic states a superseded value.
- **Topic missing.** No hit in the page names the topic.
- **Guard answer in page.** For guard questions, the answering turn is in the page.

Every arm is scored at page size 5 and at `--page`, 10 by default. 10 is the MCP default.

## The arms

| Arm | What it does |
|---|---|
| embeddings | Every statement and turn embedded with potion-base-8M. Cosine top k. |
| embeddings-newest | The same page, newest first. |
| atticdb-hybrid | Facts by `fact_put` with `if_lsn`, turns by `append`. `search` with `order=hybrid`. |
| atticdb-hybrid-facts-first | The same page, facts moved above turns. |
| atticdb-hybrid-facts-top100 | The top 100 hybrid hits, facts moved above turns, then cut to k. |
| atticdb-hybrid-kind-fact | `search` with `order=hybrid` and `kind=fact`: current facts only. Truth questions only. |
| atticdb-words | `search` with `order=relevance`. Words only. |
| atticdb-key | The agent reads the fact by key with `fact_get`. The chat-start block does this. |
| sqlite-fts5 | Every statement and turn in 1 FTS5 table. Content words joined by OR, bm25 order. |
| mem0 | Mem0 OSS, local Ollama embeddings, local Qdrant, `add(infer=False)`, `search`. Only with `--mem0`. |

Notes on the arms:

- facts-first reorders within the page. It can't change which hits are in the page.
  So its guard rate always equals hybrid's. The top-100 arm shows what pulling facts in from further down costs.
- Since D131 the server puts facts first itself. So atticdb-hybrid and atticdb-hybrid-facts-first now match.
- kind-fact has no guard rate. A guard answer is a turn, and that arm returns only facts.
- Mem0 uses the same config as `research/retry_residue_eval.py`. It runs in a child process with a fresh store.
  It writes the store once. Then it searches each question once per page size, with `top_k` set to that size.
  No page is cut from a larger one.
- `--mem0` skips the arm, with a printed reason, when `mem0` or Ollama's `nomic-embed-text:v1.5` is missing.
- After the searches, 2 agents read the same revision of 50 topics and both write. The report counts refusals.

## Run it

It needs a `--features semantic` release build and `potion-base-8M` from `atticdb model fetch`.
It needs a Python with numpy and `tokenizers`, and `mem0ai` for the Mem0 arm.
Set `TMPDIR` short. The AtticDB socket path must fit in 104 bytes.

```sh
TMPDIR=/tmp PYTHONPATH=. python -m research.truth_eval run \
  --atticdb target/release/atticdb --semantic-model <potion dir> [--spike] [--page 10] [--mem0] [--json out.json]
```

`--spike --page 5` reproduces the spike: embeddings 42.3%, AtticDB hybrid 65.0%, fact by key 100.0%.
The quality tables print first. Latency prints last, since it varies by run.
`--json` also writes every scored row and every latency.

Unit tests cover the data, the judge and the corpus. They don't start AtticDB or load the model.

```sh
PYTEST_DISABLE_PLUGIN_AUTOLOAD=1 python3 -m pytest -q research/truth_eval/tests
```

## Results

- [2026-12-04 baseline](results/2026-12-04-baseline.md)
- [2026-12-04 after facts first](results/2026-12-04-facts-first.md)
