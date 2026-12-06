"""Pure helpers of the GPU eval. No torch, no models, no network."""

from __future__ import annotations

import pytest

from research.gpu_eval import quality, scan
from research.truth_eval import data


def test_store_pile_holds_one_current_fact_per_topic_and_every_turn():
    corpus = data.corpus(7, spike=False)
    p = quality.build_piles(corpus)
    assert len(p.store) == len(corpus.topics) + len(corpus.facts) + len(corpus.notes) + len(corpus.guard)
    assert len(p.facts) == len(corpus.topics) + len(corpus.facts)
    assert p.truth == [x for _, x in corpus.texts()]
    for i, tp in enumerate(corpus.topics):
        assert p.store[p.store_target[i]] == tp.revs[-1].text
        assert p.facts[p.facts_target[i]] == tp.revs[-1].text
    # No superseded revision is in the store, only in truth_eval's pile.
    old = {r.text for tp in corpus.topics for r in tp.revs[:-1]}
    assert old and not old & set(p.store) and old <= set(p.truth)


def test_rerank_reorders_only_the_head():
    assert quality.rerank([5, 6, 7, 8], [0.1, 0.9], 2) == [6, 5, 7, 8]
    assert quality.rerank([5, 6, 7], [0.5, 0.5, 0.9], 3) == [7, 5, 6]  # stable on ties
    with pytest.raises(ValueError):
        quality.rerank([1, 2, 3], [0.1], 3)


def test_summarize_counts_ranks_below_k():
    rows = [{"family": "synonym", "store_rank": 0, "facts_rank": 4, "cf5": True, "cf10": True},
            {"family": "now", "store_rank": 5, "facts_rank": 0, "cf5": False, "cf10": True}]
    s = quality.summarize(rows, ["now", "synonym"])
    assert s["all"]["store_r@1"] == 50.0 and s["all"]["store_r@5"] == 50.0 and s["all"]["store_r@10"] == 100.0
    assert s["synonym"]["facts_r@1"] == 0.0 and s["synonym"]["facts_r@5"] == 100.0
    assert s["now"]["truth_cf@5"] == 0.0 and s["now"]["truth_cf@10"] == 100.0


def test_ms_stats_p95_is_the_nearest_rank_like_truth_eval():
    s = quality.ms_stats([float(x) for x in range(1, 101)])
    assert s == {"p50": 50.5, "p95": 96.0, "n": 100}


def test_dollars_per_million_queries():
    # 1 ms per query at $3.60 per hour: 1M queries take 1,000 s, which is $1.
    assert scan.dollars_per_million(1.0, 1, 3.60) == 1.0
    assert scan.dollars_per_million(32.0, 32, 3.60) == 1.0


def test_agreement_and_memory_estimate():
    assert scan.agreement([[1, 2], [3, 4]], [[2, 1], [3, 9]]) == 0.75
    assert scan.needed_bytes(1000, "fp16", 4096, 1) == 1000 * 256 * 2 + 1000 * 32 * 2
    assert scan.needed_bytes(1000, "int8", 4096, 32) == 1000 * 256 + 1000 * 4 + 1000 * 32 * 8


def test_scan_handles_a_last_chunk_smaller_than_k():
    torch = pytest.importorskip("torch")
    g = torch.Generator().manual_seed(1)
    x = torch.randn((21, scan.DIM), generator=g)
    x /= x.norm(dim=1, keepdim=True)
    q = x[:2] + 0.01  # 2 queries. Chunks of 8 rows leave a last chunk of 5, under k = 10.
    want = (q @ x.T).topk(scan.K, dim=1).indices.tolist()
    got = scan.scan_fp16(x.half(), q.half(), scan.K, 8).tolist()
    assert [set(r) for r in got] == [set(r) for r in want]
    sc = x.abs().amax(dim=1) / 127
    x8 = torch.round(x / sc[:, None]).to(torch.int8)
    q8 = torch.round(q / (q.abs().amax(dim=1, keepdim=True) / 127)).to(torch.int8)
    exact = ((q8.int() @ x8.int().T).float() * sc).topk(scan.K, dim=1).indices.tolist()
    assert scan.scan_int8(x8, sc, q8, scan.K, 8).tolist() == exact
    assert scan.scan_fp16(x.half()[:4], q.half(), scan.K, 8).shape == (2, 4)  # Fewer rows than k in all.


def test_row_build_failure_is_recorded_and_the_run_goes_on(monkeypatch):
    pytest.importorskip("torch")
    from types import SimpleNamespace

    def boom(n, dtype, device):
        raise RuntimeError("CUDA out of memory")

    monkeypatch.setattr(scan, "_rows", boom)
    args = SimpleNamespace(device="cpu", sizes=[16, 32], dtypes=["fp16", "int8"], batches=[1], iters=1, warmup=0,
                           chunk=8, price_per_hour=0.8)
    out = scan.run_torch(args, lambda msg: None)
    assert [(r["n"], r["dtype"]) for r in out] == [(16, "fp16"), (16, "int8"), (32, "fp16"), (32, "int8")]
    assert all(r["error"].startswith("building rows: RuntimeError") for r in out)


def test_numpy_scan_handles_fewer_rows_than_k_and_small_chunks():
    pytest.importorskip("numpy")
    from types import SimpleNamespace

    args = SimpleNamespace(sizes=[8, 24], batches=[1], iters=1, warmup=0, chunk=8, price_per_hour=0.8)
    out = scan.run_numpy(args, lambda msg: None)
    assert [(r["n"], r["dtype"]) for r in out] == [(8, "fp32"), (8, "int8"), (24, "fp32"), (24, "int8")]
    assert all(r["int8_agreement_with_fp32_top10"] > 0.5 for r in out if r["dtype"] == "int8")
