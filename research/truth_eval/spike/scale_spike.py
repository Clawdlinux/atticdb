"""Throwaway spike: hybrid search cost as a store grows (brute-force vector scan, no HNSW).
Run: PYTHONPATH=<atticdb repo> python scale_spike.py <atticdb bin> <potion dir> 10000 50000 100000
"""
import random, statistics, sys, time
from pathlib import Path

from research.locomo_retrieval import run as lr

WORDS = [w.strip().lower() for w in open("/usr/share/dict/words") if 4 <= len(w.strip()) <= 9 and w.strip().isalpha()]


def main(atticdb, model, sizes):
    rng = random.Random(3)
    vocab = rng.sample(WORDS, 5000)
    queries = [" ".join(rng.sample(vocab, 3)) for _ in range(60)]
    print("notes | ingest notes/s | vector catch-up s | ranked p50/p95 ms | hybrid p50/p95 ms")
    for n in sizes:
        with lr.Store(atticdb, Path(model)) as store:
            c = store.client
            t0 = time.perf_counter()
            for start in range(0, n, 200):
                c.append("bench", f"s{start // 5000}", [
                    {"role": "assistant", "content": " ".join(rng.choices(vocab, k=rng.randint(12, 24)))}
                    for _ in range(min(200, n - start))])
            ingest = time.perf_counter() - t0
            t1 = time.perf_counter()
            lr.wait_vectors(store)
            catch = time.perf_counter() - t1
            row = [f"{n}", f"{n / ingest:,.0f}", f"{catch:.2f}"]
            for order in ("relevance", "hybrid"):
                c.search(queries[0], limit=10, order=order)
                lat = []
                for q in queries:
                    s = time.perf_counter()
                    c.search(q, limit=10, order=order)
                    lat.append((time.perf_counter() - s) * 1000)
                lat.sort()
                row.append(f"{statistics.median(lat):.2f} / {lat[int(len(lat) * .95)]:.2f}")
            print(" | ".join(row), flush=True)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2], [int(x) for x in sys.argv[3:]])
