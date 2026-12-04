"""A long mixed load on 1 server, to catch memory that grows without bound.

Run from the repo root:
  TMPDIR=/tmp PYTHONPATH=. python bench/soak.py <atticdb bin> <potion dir> --minutes 60

The bin must be built with --features semantic. It starts a fresh `atticdb serve` with the
model and stores --preload turns, 20,000 by default. Then it runs a paced load of --rate ops
per second, 5 by default: 70% append, 20% fact_put on 64 keys, 10% hybrid search. Text comes
from a fixed sample of 2,000 words, so the model rows the load touches settle early.

Each minute it prints the server's RSS from `ps -o rss=`, ops done, errors, p99 latency, and
the vector index's size from `atticdb stats`. On macOS it also prints the physical footprint
from `footprint`. That counts compressed pages, which RSS leaves out: an idle server's RSS
drops as macOS compresses it, so RSS alone is noisy there.

It exits 1 when the RSS grew over 5% in the last 30 minutes, or when any op failed. Each end
of the window is the median of 5 samples. A run under 60 minutes checks its last half. Stored
data grows memory by design: each append adds a vector of about 270 bytes, and more.
"""

from __future__ import annotations

import argparse
import random
import re
import statistics
import subprocess
import sys
import time
from pathlib import Path

from research.locomo_retrieval import run as lr

APPEND, FACT, SEARCH = 0.70, 0.20, 0.10
VOCAB = 2000
BATCH = 1000
KEYS = 64
SESSIONS = 16
GROWTH = 0.05
WINDOW = 30
SMOOTH = 5


def words(rng: random.Random) -> list[str]:
    """A fixed sample of [`VOCAB`] words, so the model rows the load touches settle early."""
    with open("/usr/share/dict/words") as f:
        every = sorted({w.strip().lower() for w in f
                        if 4 <= len(w.strip()) <= 9 and w.strip().isalpha()})
    return rng.sample(every, VOCAB)


def preload(store, rng: random.Random, vocab: list[str], notes: int) -> None:
    """Appends `notes` turns in batches, then waits for the vector index to hold them."""
    for start in range(0, notes, BATCH):
        turns = [{"role": "user", "content": " ".join(rng.choices(vocab, k=12))}
                 for _ in range(min(BATCH, notes - start))]
        store.client.append("soak", "preload", turns)
    lr.wait_vectors(store)


def rss_kib(pid: int) -> int:
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True)
    return int(out.stdout.strip())


def footprint_kib(pid: int) -> int | None:
    """macOS physical footprint: dirty memory, compressed pages included. RSS leaves those
    out, so an idle server's RSS drops as macOS compresses it. None off macOS."""
    if sys.platform != "darwin":
        return None
    out = subprocess.run(["footprint", "-f", "bytes", "-p", str(pid)], capture_output=True,
                         text=True).stdout
    found = re.search(r"Footprint: (\d+) B", out)
    return int(found.group(1)) // 1024 if found else None


def vectors(store) -> str:
    """The vector index's records and heap bytes, from `atticdb stats`, for context."""
    r = subprocess.run([store.atticdb, "stats", "--url", f"unix://{store.sock}"], cwd=store.root,
                       env=lr.child_env(f"{store.root}/zh"), capture_output=True, text=True,
                       timeout=30)
    stats = dict(line.split("=", 1) for line in r.stdout.splitlines() if "=" in line)
    return (f"vectors={stats.get('vector_index_records', '?')} "
            f"vector_kib={int(stats.get('vector_index_bytes') or 0) // 1024}")


def growth(samples: list[int], window: int) -> float:
    """Growth over the last `window` minutes, as a fraction. Each end is the median of up to 5
    samples, so 1 noisy sample can't decide it."""
    span = max(1, min(SMOOTH, window // 2))
    then = statistics.median(samples[-1 - window:][:span])
    now = statistics.median(samples[-span:])
    return (now - then) / then


def p99(values: list[float]) -> float:
    return sorted(values)[int(len(values) * 0.99)] if values else 0.0


def op(client, rng: random.Random, vocab: list[str], n: int) -> None:
    roll = rng.random()
    if roll < APPEND:
        text = " ".join(rng.choices(vocab, k=12))
        client.append("soak", f"s{n % SESSIONS}", [{"role": "user", "content": text}])
    elif roll < APPEND + FACT:
        client.fact_put(f"soak/k{rng.randrange(KEYS)}", " ".join(rng.choices(vocab, k=8)))
    else:
        client.search(" ".join(rng.choices(vocab, k=3)), limit=10, order="hybrid")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument("atticdb")
    ap.add_argument("model", type=Path)
    ap.add_argument("--minutes", type=int, default=60)
    ap.add_argument("--rate", type=float, default=5.0, help="ops per second")
    ap.add_argument("--preload", type=int, default=20000, help="turns stored before the load")
    ap.add_argument("--seed", type=int, default=1)
    args = ap.parse_args()
    rng = random.Random(args.seed)
    vocab = words(rng)
    window = min(WINDOW, args.minutes // 2)
    samples, feet, errors = [], [], 0
    with lr.Store(args.atticdb, args.model) as store:
        pid = store.process.pid
        preload(store, rng, vocab, args.preload)
        samples.append(rss_kib(pid))
        feet.append(footprint_kib(pid))
        print(f"soak pid={pid} rate={args.rate}/s minutes={args.minutes}", flush=True)
        print(f"minute 0 rss_kib={samples[0]} footprint_kib={feet[0]} preloaded={args.preload} "
              f"{vectors(store)}", flush=True)
        start, n = time.monotonic(), 0
        for minute in range(1, args.minutes + 1):
            latencies, done, failed = [], 0, 0
            end = start + minute * 60
            while (now := time.monotonic()) < end:
                due = start + n / args.rate
                if due > now:
                    time.sleep(min(due - now, end - now))
                    continue
                t0 = time.perf_counter()
                try:
                    op(store.client, rng, vocab, n)
                except Exception as error:  # noqa: BLE001
                    failed += 1
                    print(f"  error: {type(error).__name__}: {error}", flush=True)
                latencies.append((time.perf_counter() - t0) * 1000)
                done, n = done + 1, n + 1
            if store.process.poll() is not None:
                print(f"the server exited with code {store.process.returncode}", flush=True)
                return 1
            samples.append(rss_kib(pid))
            feet.append(footprint_kib(pid))
            errors += failed
            print(f"minute {minute} rss_kib={samples[-1]} footprint_kib={feet[-1]} ops={done} "
                  f"errors={failed} "
                  f"p99_ms={p99(latencies):.1f} {vectors(store)}", flush=True)
    grew = growth(samples, window) if window else 0.0
    if window and None not in feet:
        print(f"footprint growth over the last {window} minutes: "
              f"{growth(feet, window) * 100:.2f}% (context only)", flush=True)
    verdict = "ok" if grew <= GROWTH and errors == 0 else "FAIL"
    print(f"rss growth over the last {window} minutes: {grew * 100:.2f}% (limit {GROWTH * 100:.0f}%), "
          f"errors={errors}: {verdict}", flush=True)
    return 0 if verdict == "ok" else 1


if __name__ == "__main__":
    sys.exit(main())
