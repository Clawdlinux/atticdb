# Spikes behind design 0014

Throwaway scripts. No tests. They produced the tables in [design 0014](../../../docs/design/0014-single-source-of-truth.md) on main at `15a4f08`, Apple M4.
Task 1 and Task 3 of the [plan](https://github.com/Clawdlinux/atticdb/blob/75f5022/docs/plans/2026-12-03-single-source-of-truth.md) replace them with a harness and a bench.

They need a `--features semantic` release build, `potion-base-8M` from `atticdb model fetch`, and a Python with numpy and `tokenizers`.

```sh
TMPDIR=/tmp PYTHONPATH=. python research/truth_eval/spike/truth_spike.py target/release/atticdb <potion dir>
TMPDIR=/tmp PYTHONPATH=. python research/truth_eval/spike/scale_spike.py target/release/atticdb <potion dir> 1000 10000 50000 100000
```
