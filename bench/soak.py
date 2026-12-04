"""A long steady load on 1 server. It gates on the slope of its memory.

Run from the repo root:
  TMPDIR=/tmp PYTHONPATH=. timeout 5400 python bench/soak.py <atticdb bin> <potion dir> --minutes 60

The bin must be built with --features semantic. The run has 3 phases.

1. Preload: --preload turns, 20,000 by default.
2. Warm-up: fact_put on 64 fixed keys from 32 threads, until each bounded structure is full.
   That is 1M retry keys, the per-tenant cap, and 17 revisions per key. The vector index
   stops at its 256 MiB budget on the way. Every write adds a retry key and a vector, so
   only full structures stay flat.
3. Steady: --minutes of --rate ops per second, 150 by default, with no appends. A third are
   fact_put overwrites on the same 64 keys. The rest are hybrid searches.

Each steady minute prints the memory sample, ops, errors and p99 latency. It also prints
the server's counters from `atticdb stats`. The sample is the macOS physical footprint
from `footprint`, which counts compressed pages. Elsewhere it is RSS from `ps -o rss=`.

The gate fits a least-squares line to the steady samples. It passes when the slope is at
most 1% of their mean per 30 minutes, and no op failed. The word index still grows by
design with each overwrite. Its bytes are printed so the slope can be read against them.
"""

from __future__ import annotations

import argparse
import os
import random
import re
import statistics
import subprocess
import sys
import threading
import time
from pathlib import Path

from research.locomo_retrieval import run as lr

PUT_SHARE = 1 / 3
VOCAB = 2000
BATCH = 1000
KEYS = 64
REVISIONS = 17
DEDUP_CAP = 1_000_000
WARM_WRITERS = 32
WORKERS = 4
SLOPE_LIMIT = 0.01
PER = 30
STATS = ("dedup_entries", "fact_revisions", "search_index_bytes", "vector_index_records",
         "vector_index_bytes", "tape_index_resident_bytes", "durable_lsn")


def words(rng: random.Random) -> list[str]:
    """A fixed sample of VOCAB words, so the model rows the load touches settle early."""
    with open("/usr/share/dict/words") as f:
        every = sorted({w.strip().lower() for w in f
                        if 4 <= len(w.strip()) <= 9 and w.strip().isalpha()})
    return rng.sample(every, VOCAB)


def memory_kib(pid: int) -> int:
    """The macOS physical footprint, or RSS elsewhere, in KiB."""
    if sys.platform == "darwin":
        out = subprocess.run(["footprint", "-f", "bytes", "-p", str(pid)], capture_output=True,
                             text=True).stdout
        found = re.search(r"Footprint: (\d+) B", out)
        if not found:
            raise RuntimeError(f"footprint printed no total: {out[:200]!r}")
        return int(found.group(1)) // 1024
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True)
    return int(out.stdout.strip())


def stats(store) -> dict[str, str]:
    r = subprocess.run([store.atticdb, "stats", "--url", f"unix://{store.sock}"], cwd=store.root,
                       env=lr.child_env(f"{store.root}/zh"), capture_output=True, text=True,
                       timeout=30)
    return dict(line.split("=", 1) for line in r.stdout.splitlines() if "=" in line)


def shown(s: dict[str, str]) -> str:
    return " ".join(f"{name}={s.get(name, '?')}" for name in STATS)


def slope(samples: list[int]) -> float:
    """Least-squares slope of samples taken 1 minute apart, per minute."""
    n = len(samples)
    mx, my = (n - 1) / 2, statistics.fmean(samples)
    num = sum((x - mx) * (y - my) for x, y in enumerate(samples))
    return num / sum((x - mx) ** 2 for x in range(n))


def gate(samples: list[int]) -> tuple[float, float, bool]:
    """(slope per 30 minutes, mean, pass). It passes at most SLOPE_LIMIT of the mean."""
    per, mean = slope(samples) * PER, statistics.fmean(samples)
    return per, mean, per <= SLOPE_LIMIT * mean


def p99(values: list[float]) -> float:
    return sorted(values)[int(len(values) * 0.99)] if values else 0.0


def text(rng: random.Random, vocab: list[str], n: int) -> str:
    return " ".join(rng.choices(vocab, k=n))


def preload(store, rng: random.Random, vocab: list[str], notes: int) -> None:
    for start in range(0, notes, BATCH):
        turns = [{"role": "user", "content": text(rng, vocab, 12)}
                 for _ in range(min(BATCH, notes - start))]
        store.client.append("soak", "preload", turns)


def warm_up(store, vocab: list[str], seed: int) -> None:
    """fact_put from WARM_WRITERS threads until the retry keys hit their cap, then waits for
    the vector index to stop at its budget."""
    s = stats(store)
    need = DEDUP_CAP - int(s["dedup_entries"]) + 1000
    count, lock, failed = [0], threading.Lock(), []

    def writer(i: int) -> None:
        rng = random.Random(seed * 100 + i)
        try:
            while True:
                with lock:
                    if count[0] >= need:
                        return
                    count[0] += 1
                store.client.fact_put(f"soak/k{rng.randrange(KEYS)}", text(rng, vocab, 8))
        except Exception as error:  # noqa: BLE001
            failed.append(f"{type(error).__name__}: {error}")

    started = time.monotonic()
    threads = [threading.Thread(target=writer, args=(i,)) for i in range(WARM_WRITERS)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    if failed:
        raise RuntimeError(f"warm-up writes failed: {failed[:3]}")
    print(f"warm-up wrote {need} facts in {time.monotonic() - started:.0f} s", flush=True)
    while True:
        s = stats(store)
        stopped = s.get("vector_index_stopped", "null")
        if stopped not in ("", "null", "None"):
            if "budget" not in stopped:
                raise RuntimeError(f"the vector index stopped: {stopped}")
            break
        time.sleep(1)
    if int(s["dedup_entries"]) < DEDUP_CAP or int(s["fact_revisions"]) != KEYS * REVISIONS:
        raise RuntimeError(f"warm-up did not fill the bounded state: {shown(s)}")
    print(f"warm-up done: {shown(s)} vector_index_stopped={stopped!r}", flush=True)


def steady(store, vocab: list[str], args) -> tuple[list[int], int]:
    pid, samples, errors = store.process.pid, [], 0
    lock = threading.Lock()
    start = time.monotonic()
    samples.append(memory_kib(pid))
    print(f"steady minute 0 mem_kib={samples[0]} {shown(stats(store))}", flush=True)
    for minute in range(1, args.minutes + 1):
        end = start + minute * 60
        latencies, done, failed = [], [0], [0]

        def worker(i: int) -> None:
            rng = random.Random(args.seed * 1_000_003 + minute * 101 + i)
            n = 0
            while True:
                due = start + (minute - 1) * 60 + n * WORKERS / args.rate + i / args.rate
                now = time.monotonic()
                if due >= end:
                    return
                if due > now:
                    time.sleep(due - now)
                t0 = time.perf_counter()
                try:
                    if rng.random() < PUT_SHARE:
                        store.client.fact_put(f"soak/k{rng.randrange(KEYS)}", text(rng, vocab, 8))
                    else:
                        store.client.search(text(rng, vocab, 3), limit=10, order="hybrid")
                except Exception as error:  # noqa: BLE001
                    with lock:
                        failed[0] += 1
                    print(f"  error: {type(error).__name__}: {error}", flush=True)
                with lock:
                    latencies.append((time.perf_counter() - t0) * 1000)
                    done[0] += 1
                n += 1

        threads = [threading.Thread(target=worker, args=(i,)) for i in range(WORKERS)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        if store.process.poll() is not None:
            raise RuntimeError(f"the server exited with code {store.process.returncode}")
        samples.append(memory_kib(pid))
        errors += failed[0]
        print(f"steady minute {minute} mem_kib={samples[-1]} ops={done[0]} errors={failed[0]} "
              f"p99_ms={p99(latencies):.1f} {shown(stats(store))}", flush=True)
    return samples, errors


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument("atticdb")
    ap.add_argument("model", type=Path)
    ap.add_argument("--minutes", type=int, default=60, help="length of the steady phase")
    ap.add_argument("--rate", type=float, default=150.0, help="steady ops per second")
    ap.add_argument("--preload", type=int, default=20000, help="turns stored first")
    ap.add_argument("--seed", type=int, default=1)
    args = ap.parse_args()
    # The server runs from a temp dir, so relative paths would break there.
    args.atticdb = str(Path(args.atticdb).resolve(strict=True))
    args.model = args.model.resolve(strict=True)
    rng = random.Random(args.seed)
    vocab = words(rng)
    with lr.Store(args.atticdb, args.model) as store:
        what = "physical footprint" if sys.platform == "darwin" else "RSS"
        print(f"soak pid={store.process.pid} memory={what} rate={args.rate}/s "
              f"minutes={args.minutes}", flush=True)
        preload(store, rng, vocab, args.preload)
        warm_up(store, vocab, args.seed)
        samples, errors = steady(store, vocab, args)
    per, mean, ok = gate(samples)
    print(f"samples_kib={samples}", flush=True)
    print(f"slope={per:.0f} KiB per {PER} min, mean={mean:.0f} KiB, "
          f"slope/mean={per / mean * 100:.3f}% (limit {SLOPE_LIMIT * 100:.0f}%), errors={errors}",
          flush=True)
    verdict = ok and errors == 0
    print(f"verdict: {'ok' if verdict else 'FAIL'}", flush=True)
    return 0 if verdict else 1


if __name__ == "__main__":
    sys.exit(main())
