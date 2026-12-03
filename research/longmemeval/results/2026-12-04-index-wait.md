# LongMemEval retrieval after the index wait (2026-12-04)

This reruns the [2026-12-03 hybrid study](2026-12-03-hybrid.md) on main at `1be0c3e`, after #297.
#297 makes ranked search wait, up to `search_index_wait` (1 s default), for the word index to catch up.
Nothing else changed: same samples, same harness, same model.

## Packed recall

| Arm | Dev before | Dev after | Conf before | Conf after |
|---|---:|---:|---:|---:|
| AtticDB, fixed chunks | 60.1% | 64.8% | 68.7% | 68.2% |
| AtticDB, turn-aligned | 63.3% | 65.0% | 67.4% | 72.7% |
| AtticDB, turn-aligned + rerank | 73.0% | 72.5% | 77.0% | 77.4% |
| AtticDB, turn-aligned, settled index | 65.0% | 65.0% | 72.7% | 72.7% |
| AtticDB, turn-aligned, hybrid | 76.3% | 76.3% | 78.0% | 78.0% |
| SQLite FTS5, turn-aligned | 75.4% | 75.4% | 79.2% | 79.2% |

"Before" is the last full run in the 2026-12-03 note. "After" is this run.

## What it shows

- The turn-aligned row now equals the settled-index row, to the digit, on both samples.
  So the gap the settled control measured was the partial index, and #297 closes it.
- 2 full runs gave identical tables. Before #297 the same arm moved 67.4% to 69.1% over 4 runs.
- Fixed chunks moved too, +4.7 and -0.5 points. That arm also searched a partial index before.
  The 2026-12-03 note called it stable. It was stable at the wrong number.
- The rerank row moved by under 1 point both ways. It reranks the first 100 hits, so the pool mostly held.
- Hybrid and SQLite did not move. Hybrid already waited for both indexes.

The words-only gap to SQLite is now 10.4 and 6.5 points. Hybrid still about ties SQLite.

## Run

- AtticDB `1be0c3e`, built with `cargo build --release --locked -p atticdb --features semantic`.
  Binary SHA-256 `deaa8c8823f14492b735377d364b6d2ccc6cd3f0a4e37417b141d915a0f33ecc`.
- Dataset, model and tokenizer digests match the 2026-12-03 note.
- Run twice on 1 Apple M4 Mac. Same command as the 2026-12-03 note.
