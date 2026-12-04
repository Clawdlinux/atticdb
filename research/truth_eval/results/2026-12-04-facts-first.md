# Truth benchmark after facts first (2026-12-04)

This reruns `research/truth_eval` on the final code of design [0014](../../../docs/design/0014-single-source-of-truth.md).
It compares the [baseline](2026-12-04-baseline.md) with the build after D131 and D132.
D131 puts current facts first in a ranked or hybrid page and adds `kind=fact`. D132 changes only the vector scan's speed.
Same data as the baseline: 150 topics, 373 revisions, 446 notes, 450 questions, 100 guard questions, seed 7.

**The 99% goal was missed.** Hybrid search puts the current value first for 68.9% of questions at page size 10.
Design 0014 set 99%. Both direct phrasings reach 100.0%. The synonym phrasing gets 6.7%.

## Current value first

"Before" is the baseline. "After" is this run. Guard is the guard rate after. It matched the baseline in every arm.
"Old @10" is a page of 10 holding an old value, after.

| Arm | @5 before | @5 after | @10 before | @10 after | Old @10 | Guard @5 | Guard @10 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Embeddings only, cosine | 27.1% | 27.1% | 27.8% | 27.8% | 74.7% | 100.0% | 100.0% |
| Embeddings, newest first | 20.0% | 20.0% | 18.2% | 18.2% | 74.7% | 100.0% | 100.0% |
| AtticDB hybrid | 56.4% | 67.1% | 56.9% | 68.9% | 74.7% | 100.0% | 100.0% |
| AtticDB hybrid, facts first in the page | 67.1% | 67.1% | 68.9% | 68.9% | 74.7% | 100.0% | 100.0% |
| AtticDB hybrid, kind=fact | n/a | 93.1% | n/a | 98.0% | 0.0% | n/a | n/a |
| AtticDB hybrid, facts first from the top 100 | 93.1% | 93.1% | 98.0% | 98.0% | 0.0% | 20.0% | 51.0% |
| AtticDB words only | 22.4% | 66.7% | 22.4% | 66.7% | 74.7% | 100.0% | 100.0% |
| AtticDB, fact read by key | 100.0% | 100.0% | 100.0% | 100.0% | 0.0% | n/a | n/a |
| SQLite FTS5, bm25 | 24.0% | 24.0% | 24.0% | 24.0% | 74.7% | 100.0% | 100.0% |
| Mem0 2.2.1, infer=False | 33.6% | 33.6% | 34.9% | 34.9% | 74.7% | 50.0% | 100.0% |

## By phrasing, page size 10

Rows marked before and after are the arms that changed. The other rows match the baseline in every cell.
The baseline did not list the key read here. Its text said 100.0% on every phrasing.

| Arm, page 10 | "what is X now" | "which X do we use" | Synonym | Revised topics | Controls |
|---|---:|---:|---:|---:|---:|
| Embeddings only, cosine | 36.7% | 43.3% | 3.3% | 13.7% | 69.3% |
| AtticDB hybrid, before | 81.3% | 88.0% | 1.3% | 53.0% | 68.4% |
| AtticDB hybrid, after | 100.0% | 100.0% | 6.7% | 69.0% | 68.4% |
| AtticDB hybrid, kind=fact | 100.0% | 100.0% | 94.0% | 97.9% | 98.2% |
| AtticDB hybrid, facts first from the top 100 | 100.0% | 100.0% | 94.0% | 97.9% | 98.2% |
| AtticDB words only, before | 25.3% | 42.0% | 0.0% | 7.4% | 66.7% |
| AtticDB words only, after | 100.0% | 100.0% | 0.0% | 66.7% | 66.7% |
| AtticDB, fact read by key | 100.0% | 100.0% | 100.0% | 100.0% | 100.0% |
| SQLite FTS5, bm25 | 36.0% | 36.0% | 0.0% | 9.5% | 66.7% |
| Mem0 2.2.1, infer=False | 52.7% | 40.7% | 11.3% | 19.0% | 81.6% |

## By phrasing, page size 5

The baseline did not record this table. These are after only.

| Arm, page 5 | "what is X now" | "which X do we use" | Synonym | Revised topics | Controls |
|---|---:|---:|---:|---:|---:|
| Embeddings only, cosine | 36.7% | 42.7% | 2.0% | 13.7% | 66.7% |
| AtticDB hybrid | 100.0% | 100.0% | 1.3% | 67.3% | 66.7% |
| AtticDB hybrid, kind=fact | 100.0% | 100.0% | 79.3% | 93.5% | 92.1% |
| AtticDB hybrid, facts first from the top 100 | 100.0% | 100.0% | 79.3% | 93.5% | 92.1% |
| AtticDB words only | 100.0% | 100.0% | 0.0% | 66.7% | 66.7% |
| AtticDB, fact read by key | 100.0% | 100.0% | 100.0% | 100.0% | 100.0% |
| SQLite FTS5, bm25 | 36.0% | 36.0% | 0.0% | 9.5% | 66.7% |
| Mem0 2.2.1, infer=False | 52.7% | 40.7% | 7.3% | 19.0% | 76.3% |

## What it shows

- Hybrid rose from 56.9% to 68.9% at page size 10, and from 56.4% to 67.1% at 5.
- Both direct phrasings went to 100.0%. The server now does what the client-side facts-first arm did.
- Words-only search rose from 22.4% to 66.7%. It still gets 0.0% on the synonym phrasing.
- Loss: the synonym phrasing. Hybrid gets 6.7% at 10 and 1.3% at 5.
  A synonym question finds old chat. The fact ranks below the page, so facts first can't move it up.
- Loss: a hybrid page still holds an old value for 74.7% of questions at 10. Facts first reorders. It doesn't drop.
- Hybrid with `kind=fact` gets 98.0% at 10 and 93.1% at 5. On the synonym phrasing it gets 94.0% and 79.3%.
- `kind=fact` matches facts first from the top 100 on every question, at both sizes. Both read the same fused list.
  A first run of this note had 93.3% at 5. That build's walk dropped turns before scoring, unlike the index.
  So a ranking moved with where the walk stopped. The walk now scores both kinds, and only the read skips.
- Loss: `kind=fact` in hybrid order sees only the fused top 100 by words and top 100 by vectors.
  A weak fact below both lists is missing. That is [#308](https://github.com/Clawdlinux/atticdb/issues/308).
- `kind=fact` returns no turns. So it has no guard rate. An agent asks for it when it wants a decision.
- The guard rate held at 100.0% for hybrid at both sizes. Facts first only reorders the page.
- Reading the fact by key is 100.0% on every phrasing. The agent must know the key.
- AtticDB refused 50 of 50 stale writes, as in the baseline.
- SQLite FTS5, embeddings and Mem0 did not change. They don't run AtticDB code.
- The data is synthetic and templated. It shows the mechanism, not a field rate.

## Run

- AtticDB at `ffeb064` on the branch of PR #307: `atticdb --version` prints `atticdb 0.1.0+dev`.
  A release build with `--features semantic`.
  Binary SHA-256 `0ad910aaffad6bf5e7c361747eac07805b622a4394ed875dda8586dcd1762f35`.
- potion-base-8M `model.safetensors` SHA-256 `f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2`.
- Mem0 `mem0ai` 2.2.1, `qdrant-client` 1.20.0, Ollama 0.17.0, `nomic-embed-text:v1.5` digest `0a109f422b47`.
- Python 3.12.12, numpy 2.5.5, `tokenizers` 0.22.1, seed 7. 1 Apple M4 Mac.
- Run 3 times with `--page 10` and 3 times with `--page 5`, all with `--mem0`.
  The quality tables were identical, byte for byte, within each page setting.
  The page 5 tables from the `--page 10` runs matched the `--page 5` runs.
- Latency per question at page size 10, medians of the 3 `--page 10` runs, p50 / p95 ms.
  Hybrid 0.15 / 0.20. Hybrid `kind=fact` 0.17 / 0.22. Key read 0.02 / 0.03.
  SQLite FTS5 0.05 / 0.08. Mem0 31.43 / 43.81. The baseline's 1 run had hybrid at 0.24 / 0.29.
  The first run of this note, at `21c7ae8` on the same branch, had `kind=fact` at 0.13 / 0.17.
  Its walk skipped turns unread. Now it scores them, up to 64 records per search.

```sh
TMPDIR=/tmp PYTHONPATH=. python -m research.truth_eval run \
  --atticdb target/release/atticdb --semantic-model <potion dir> --page 10 --mem0
TMPDIR=/tmp PYTHONPATH=. python -m research.truth_eval run \
  --atticdb target/release/atticdb --semantic-model <potion dir> --page 5 --mem0
```
