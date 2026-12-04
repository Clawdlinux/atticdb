"""Hybrid search cost as a store grows. The vector scan is exact, with no HNSW (D121).

Run from the repo root:
  PYTHONPATH=. python bench/hybrid_scale.py <atticdb bin> <potion dir> 1000 10000 100000

The bin must be built with --features semantic. Words come from /usr/share/dict/words.
Each size gets a fresh store. It ingests the notes, waits for the vector index, then times
60 searches per order. It prints 1 table row per size. At 1M notes the default 256 MiB vector
budget stops the index near 987K vectors. A note under the row says so.

Under each row it prints the vector kernel and the rows rescored per hybrid search, from
`atticdb stats`. Older builds don't report them.

--max-hybrid-p95 MS exits 1 when the largest size's hybrid p95 is over MS.
--hold SECONDS keeps running hybrid searches on the largest store that long, so a profiler can
attach. It prints the server's pid first.
"""

import argparse
import os
import platform
import random
import statistics
import subprocess
import sys
import time
from pathlib import Path

from research.locomo_retrieval import run as lr

QUERIES = 60
BATCH = 200


def words():
    with open("/usr/share/dict/words") as f:
        return [w.strip().lower() for w in f if 4 <= len(w.strip()) <= 9 and w.strip().isalpha()]


def cpu():
    """The CPU's model name, best effort."""
    try:
        if platform.system() == "Darwin":
            return subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True,
                                  text=True, timeout=5, check=False).stdout.strip()
        with open("/proc/cpuinfo") as f:
            return next(line.split(":", 1)[1].strip() for line in f if line.startswith("model name"))
    except (OSError, StopIteration, subprocess.SubprocessError):
        return platform.processor() or "unknown"


def stats(store):
    """The server's `atticdb stats` as a dict of strings."""
    r = subprocess.run([store.atticdb, "stats", "--url", f"unix://{store.sock}"], cwd=store.root,
                       env=lr.child_env(os.path.join(store.root, "zh")), stdin=subprocess.DEVNULL,
                       capture_output=True, timeout=lr.CHILD_TIMEOUT, check=False)
    if r.returncode != 0:
        raise lr.RunError(f"atticdb stats failed: {store.status()}")
    return dict(line.split("=", 1) for line in r.stdout.decode().splitlines() if "=" in line)


def wait_vectors(store):
    """Waits for the vector index to cover every note, or to stop at its memory budget.

    The default budget is 256 MiB, about 987K vectors of 256 dims. Returns the vectors held
    when the budget stopped it, else None. Any other stop is an error.
    """
    deadline = time.monotonic() + lr.VECTOR_TIMEOUT
    while True:
        now = stats(store)
        if "vector_index_lsn" not in now:
            raise lr.RunError(f"atticdb stats has no vector index. Is it built with --features semantic? "
                              f"{store.status()}")
        if now["vector_index_lsn"] == now.get("durable_lsn"):
            return None
        stopped = now.get("vector_index_stopped", "null")
        if stopped not in ("", "null", "None"):
            if "budget" not in stopped:
                raise lr.RunError(f"the vector index stopped: {stopped}")
            return int(now["vector_index_records"])
        if time.monotonic() > deadline:
            raise lr.RunError(f"the vector index did not catch up in {lr.VECTOR_TIMEOUT:.0f} s")
        time.sleep(0.05)


def timed(client, queries, order):
    client.search(queries[0], limit=10, order=order)
    lat = []
    for q in queries:
        start = time.perf_counter()
        client.search(q, limit=10, order=order)
        lat.append((time.perf_counter() - start) * 1000)
    lat.sort()
    return statistics.median(lat), lat[int(len(lat) * .95)]


def scan(before, after):
    """The vector kernel and rows rescored per hybrid search between 2 stats reads."""
    if "vector_index_searches" not in after:
        return "this build doesn't report its vector scan"
    searches = int(after["vector_index_searches"]) - int(before["vector_index_searches"])
    rescored = int(after["vector_index_rows_rescored"]) - int(before["vector_index_rows_rescored"])
    per = f"{rescored / searches:,.0f}" if searches > 0 else "n/a"
    return f"vector kernel {after['vector_index_dot_kernel']}, {per} rows rescored per hybrid search"


def main(atticdb, model, sizes, hold=0.0):
    """Prints the table and returns each size's hybrid p95, in ms."""
    # The server runs from a temp dir, so relative paths would break there.
    atticdb, model = str(Path(atticdb).resolve(strict=True)), Path(model).resolve(strict=True)
    rng = random.Random(3)
    vocab = rng.sample(words(), 5000)
    queries = [" ".join(rng.sample(vocab, 3)) for _ in range(QUERIES)]
    print(f"cpu: {cpu()}, {platform.system()} {platform.machine()}", flush=True)
    print("notes | ingest notes/s | vector catch-up s | ranked p50/p95 ms | hybrid p50/p95 ms")
    hybrid_p95 = {}
    for n in sizes:
        with lr.Store(atticdb, Path(model)) as store:
            c = store.client
            t0 = time.perf_counter()
            for start in range(0, n, BATCH):
                c.append("bench", f"s{start // 5000}", [
                    {"role": "assistant", "content": " ".join(rng.choices(vocab, k=rng.randint(12, 24)))}
                    for _ in range(min(BATCH, n - start))])
            ingest = time.perf_counter() - t0
            t1 = time.perf_counter()
            held = wait_vectors(store)
            catch = time.perf_counter() - t1
            row = [f"{n}", f"{n / ingest:,.0f}", f"{catch:.2f}"]
            p50, p95 = timed(c, queries, "relevance")
            row.append(f"{p50:.2f} / {p95:.2f}")
            before = stats(store)
            p50, p95 = timed(c, queries, "hybrid")
            row.append(f"{p50:.2f} / {p95:.2f}")
            hybrid_p95[n] = p95
            print(" | ".join(row), flush=True)
            print(f"  ({scan(before, stats(store))})", flush=True)
            if held is not None:
                print(f"  ({n} notes: the vector index stopped at its memory budget with {held:,} vectors)",
                      flush=True)
            if hold > 0 and n == max(sizes):
                print(f"holding: server pid {store.process.pid} for {hold:.0f} s", flush=True)
                end = time.monotonic() + hold
                while time.monotonic() < end:
                    for q in queries:
                        c.search(q, limit=10, order="hybrid")
    return hybrid_p95


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("atticdb")
    parser.add_argument("model")
    parser.add_argument("sizes", nargs="+", type=int)
    parser.add_argument("--max-hybrid-p95", type=float,
                        help="fail when the largest size's hybrid p95 is over this, in ms")
    parser.add_argument("--hold", type=float, default=0.0, help="seconds of hybrid searches after the last size")
    args = parser.parse_args()
    p95 = main(args.atticdb, args.model, args.sizes, args.hold)
    largest = max(args.sizes)
    if args.max_hybrid_p95 is not None and p95[largest] > args.max_hybrid_p95:
        print(f"FAIL: hybrid p95 {p95[largest]:.2f} ms at {largest} notes is over {args.max_hybrid_p95} ms",
              file=sys.stderr)
        sys.exit(1)
