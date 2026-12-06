# GPU eval

Where can a GPU help AtticDB? Embedding can't use one. potion-base-8M is a table lookup and a mean.
So this tests the only 2 places left. Results: [2026-12-06](../results/2026-12-06-gpu-eval.md).

## Q1. Quality: `quality.py`

Does a bigger embedder, or a cross-encoder reranker, fix synonym recall?
It reuses `research/truth_eval`'s wide corpus and its 450 questions, seed 7. It changes nothing there.
Each model ranks 3 piles per question:

| Pile | Rows | What | Metric |
|---|---:|---|---|
| store | 746 | What AtticDB holds: the current fact per key, 50 office facts, every chat turn | recall@k of the topic's current fact |
| facts | 200 | Current facts only, like `kind=fact` | recall@k of the topic's current fact |
| truth | 969 | truth_eval's embeddings pile: every revision and every turn | truth_eval's current-first judge |

Models, pinned by revision in the script:
- `minishlab/potion-base-8M`, the baseline. Same loader as truth_eval. It always runs on the CPU.
- `BAAI/bge-small-en-v1.5` and `intfloat/e5-base-v2`, with the query and passage prefixes their cards give.
- `BAAI/bge-reranker-v2-m3`, over potion's top 20 in each pile. Below 20, nothing moves.

Latency is per question, batch size 1. It covers encoding the question, scanning the store pile and taking the top 10.
For the reranker it also covers scoring 20 pairs. The scan is numpy on the host CPU.

The potion baseline must give truth_eval's numbers: current-first 27.8% at page size 10, and 3.3% on the synonym phrasing.
That checks that this harness reads the corpus the same way.

## Q2. Scale: `scan.py`

When does a GPU scan beat AtticDB's CPU scan?
Exact top 10 by dot product over N random unit vectors at 256 dims, potion-base-8M's size.
fp16 uses `torch.matmul`. int8 uses `torch._int_mm` with 1 scale per row, in 1 pass and with no rescore.
Batch sizes 1 and 32. 5 warm-up calls, then 50 timed calls per cell. A timed call ends when the ids are on the host.
`--backend numpy` runs a CPU scan on this machine for comparison.
The CPU reference in the note is AtticDB's published full hybrid search, not a scan run the same way. So the 2 are not like for like.

## Rerun

Both scripts carry their dependencies inline, so `uv run` and `hf jobs uv run` need nothing else.
Outside the repo, `quality.py` downloads truth_eval's `data.py` and `embed.py` from GitHub at a pinned commit and checks their sha256.

```sh
# Local CPU, about 20 minutes on an M4. Most of it is the reranker.
TMPDIR=/tmp uv run research/gpu_eval/quality.py --device cpu --json /tmp/q1-cpu.json
TMPDIR=/tmp uv run research/gpu_eval/scan.py --backend numpy --sizes 100000 1000000 --chunk 262144 --iters 30 --warmup 3

# Hugging Face Jobs, 1 L4 at $0.80 per hour. Each ran under 3 minutes.
hf jobs uv run --flavor l4x1 --timeout 30m research/gpu_eval/quality.py --device cuda
hf jobs uv run --flavor l4x1 --timeout 20m research/gpu_eval/scan.py
```

Each script prints a table, then 1 line `RESULT_JSON {...}` with every row. HF Jobs logs split long lines at 16,384 characters.
Join the lines from `RESULT_JSON` to the end before parsing.

Unit tests cover the piles, the reranker merge, the summary and the cost math. They load no model.

```sh
PYTEST_DISABLE_PLUGIN_AUTOLOAD=1 python3 -m pytest -q research/gpu_eval/tests
```
