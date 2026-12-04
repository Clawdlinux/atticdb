"""The spike's run, copied from spike/truth_spike.py unchanged in behavior."""
import statistics, time
from pathlib import Path

import numpy as np

from research.locomo_retrieval import run as lr
from research.locomo_retrieval.arms import atticdb_client

from .data import QUERIES, corpus, judge
from .embed import Embedder


def main(atticdb, model_dir):
    topics, notes = corpus()
    emb = Embedder(model_dir)
    pile = [(r["t"], r["text"]) for tp in topics for r in tp["revs"]] + [(n["t"], n["text"]) for n in notes]
    pile_t = [p[0] for p in pile]
    pile_x = [p[1] for p in pile]
    M = emb(pile_x)
    queries = [(i, q.format(s=tp["subject"])) for i, tp in enumerate(topics) for q in QUERIES]
    res = {k: [] for k in ["vec", "vec+recent", "atticdb", "atticdb-facts-first", "atticdb-w", "atticdb-key"]}
    lat = {k: [] for k in res}
    Q = emb([q for _, q in queries])
    for (i, q), qv in zip(queries, Q):
        t0 = time.perf_counter()
        top = list(np.argsort(-(M @ qv))[:5])
        lat["vec"].append((time.perf_counter() - t0) * 1000)
        res["vec"].append(judge([pile_x[j] for j in top], topics[i]))
        newest = sorted(top, key=lambda j: -pile_t[j])
        res["vec+recent"].append(judge([pile_x[j] for j in newest], topics[i]))

    conflicts = {"atticdb_refused": 0, "atticdb_pairs": 0}
    with lr.Store(atticdb, Path(model_dir)) as store:
        c = store.client
        events = sorted([(r["t"], "fact", tp, r) for tp in topics for r in tp["revs"]] +
                        [(n["t"], "note", topics[n["topic"]], n) for n in notes], key=lambda e: e[0])
        lsn = {}
        for _, kind, tp, r in events:
            if kind == "fact":
                rec = c.fact_put(tp["key"], r["text"], agent=r["agent"], if_lsn=lsn.get(tp["key"], 0))
                lsn[tp["key"]] = rec["lsn"]
            else:
                c.append("claude-code", "s1", [{"role": "assistant", "content": r["text"]}])
        lr.wait_vectors(store)
        for name, order in [("atticdb", "hybrid"), ("atticdb-w", "relevance")]:
            for i, q in queries:
                t0 = time.perf_counter()
                hits = c.search(q, limit=5, order=order)["hits"]
                lat[name].append((time.perf_counter() - t0) * 1000)
                res[name].append(judge([h.get("content", "") for h in hits], topics[i]))
                if name == "atticdb":
                    ff = sorted(hits, key=lambda h: h.get("kind") != "fact")
                    res["atticdb-facts-first"].append(judge([h.get("content", "") for h in ff], topics[i]))
        for i, q in queries:
            t0 = time.perf_counter()
            f = c.fact_get(topics[i]["key"])
            lat["atticdb-key"].append((time.perf_counter() - t0) * 1000)
            res["atticdb-key"].append(judge([f["content"]] if f else [], topics[i]))
        # 2 agents read the same revision, then both write a different new value.
        for tp in topics[:50]:
            seen = c.fact_get(tp["key"])["lsn"]
            c.fact_put(tp["key"], f"The {tp['subject']} is changed by codex.", agent="codex", if_lsn=seen)
            conflicts["atticdb_pairs"] += 1
            try:
                c.fact_put(tp["key"], f"The {tp['subject']} is changed by claude.", agent="claude-code", if_lsn=seen)
            except atticdb_client.Conflict:
                conflicts["atticdb_refused"] += 1

    n = len(queries)
    print(f"topics={len(topics)} revisions={sum(len(t['revs']) for t in topics)} notes={len(notes)} queries={n}")
    print(f"topics with >1 revision: {sum(len(t['revs']) > 1 for t in topics)}")
    print("arm | current@1 | stale in top 5 | topic missing | p50 ms | p95 ms")
    for k, rows in res.items():
        cur = sum(r[0] for r in rows) / n
        st = sum(r[1] for r in rows) / n
        miss = sum(r[2] for r in rows) / n
        ls = sorted(lat[k] or lat["atticdb" if k.startswith("atticdb") else "vec"])
        print(f"{k} | {cur:.1%} | {st:.1%} | {miss:.1%} | {statistics.median(ls):.2f} | {ls[int(len(ls)*.95)]:.2f}")
    print(f"concurrent stale writes: atticdb refused {conflicts['atticdb_refused']}/{conflicts['atticdb_pairs']}; "
          f"an append-only vector pile keeps both, 0/{conflicts['atticdb_pairs']} refused")
