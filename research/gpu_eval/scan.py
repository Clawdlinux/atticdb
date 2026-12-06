# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "numpy==2.3.5",
#   "torch==2.9.1",
# ]
# ///
"""Q2: when does a GPU scan beat AtticDB's CPU scan?

Exact brute-force top 10 by dot product over N random unit vectors, at potion-base-8M's 256 dims.
Rows are unit length, so the dot product is the cosine. 1 query batch per timed call, sizes 1 and 32.

  fp16  rows and queries in fp16. torch.matmul, then topk. The baseline for exactness.
  int8  each row as int8 codes and 1 fp32 scale (max |x| / 127), like AtticDB's pass 1 (D132).
        torch._int_mm gives i32 dots, times the row scale, then topk. 1 pass, no exact rescore.
        CUDA _int_mm needs more than 16 query rows, so a batch of 1 is padded to 32 rows.
        int8 agreement is the share of fp16's top 10 that int8 also returns, on 32 queries.

Each timed call covers the matmul, topk, and copying the ids to the host. Rows stay on the device.
The scan runs in chunks of --chunk rows to bound scratch memory.
A size that does not fit in free device memory is skipped with a reason.

--backend numpy runs the CPU baseline on this machine: fp32 matmul through numpy's BLAS, and an
int8 scan in chunks (codes widened to int32, numpy's own integer loop, no BLAS).

Run it here:      uv run research/gpu_eval/scan.py --backend numpy --sizes 1000000
Run it on a GPU:  hf jobs uv run --flavor l4x1 --timeout 20m research/gpu_eval/scan.py --sizes 1000000 10000000 30000000
"""

from __future__ import annotations

import argparse
import json
import platform
import statistics
import sys
import time
from pathlib import Path

DIM = 256
K = 10
SEED = 20261206


def ms_stats(xs: list[float]) -> dict:
    s = sorted(xs)
    return {"p50": round(statistics.median(s), 3), "p95": round(s[int(len(s) * 0.95)], 3), "n": len(s)}


def dollars_per_million(batch_ms: float, batch: int, price_per_hour: float) -> float:
    """$ for 1M queries when every call takes `batch_ms` and answers `batch` queries."""
    return round(price_per_hour / 3600 * (batch_ms / 1000 / batch) * 1e6, 4)


def agreement(a: list[list[int]], b: list[list[int]]) -> float:
    """Mean share of each row of `a` that is also in the same row of `b`."""
    return round(sum(len(set(x) & set(y)) / len(x) for x, y in zip(a, b)) / len(a), 4)


def needed_bytes(n: int, dtype: str, chunk: int, batch: int) -> int:
    """Rows plus the scan's scratch: 1 chunk of scores, in i32 and f32 for int8."""
    rows = n * DIM * (2 if dtype == "fp16" else 1) + (n * 4 if dtype == "int8" else 0)
    scratch = min(chunk, n) * max(batch, 32) * (2 if dtype == "fp16" else 8)
    return rows + scratch


# ---- torch ----

def _rows(n: int, dtype: str, device: str, gen_chunk: int = 1 << 20):
    """N random unit rows, the same rows for both dtypes. int8 also returns a scale per row."""
    import torch

    g = torch.Generator(device=device).manual_seed(SEED)
    if dtype == "fp16":
        x16 = torch.empty((n, DIM), dtype=torch.float16, device=device)
    else:
        x8 = torch.empty((n, DIM), dtype=torch.int8, device=device)
        scale = torch.empty(n, dtype=torch.float32, device=device)
    for s in range(0, n, gen_chunk):
        e = min(n, s + gen_chunk)
        x = torch.randn((e - s, DIM), generator=g, device=device)
        x /= x.norm(dim=1, keepdim=True)
        if dtype == "fp16":
            x16[s:e] = x.half()
        else:
            sc = x.abs().amax(dim=1) / 127
            x8[s:e] = torch.round(x / sc[:, None]).clamp_(-127, 127).to(torch.int8)
            scale[s:e] = sc
    return (x16, None) if dtype == "fp16" else (x8, scale)


def _queries(count: int, device: str):
    import torch

    g = torch.Generator(device=device).manual_seed(SEED + 1)
    q = torch.randn((count, DIM), generator=g, device=device)
    q /= q.norm(dim=1, keepdim=True)
    sc = q.abs().amax(dim=1) / 127
    q8 = torch.round(q / sc[:, None]).clamp_(-127, 127).to(torch.int8)
    return q.half(), q8


def _merge(vals: list, idx: list, k: int):
    import torch

    v, i = torch.cat(vals, dim=1), torch.cat(idx, dim=1)
    best = v.topk(min(k, v.shape[1]), dim=1).indices
    return i.gather(1, best)


def scan_fp16(x16, q16, k: int, chunk: int):
    vals, idx = [], []
    for s in range(0, x16.shape[0], chunk):
        sc = q16 @ x16[s:s + chunk].T
        v, i = sc.topk(min(k, sc.shape[1]), dim=1)  # A last chunk can hold fewer than k rows.
        vals.append(v.float())
        idx.append(i + s)
    return _merge(vals, idx, k)


def scan_int8(x8, scale, q8, k: int, chunk: int):
    import torch

    b = q8.shape[0]
    if b <= 16:  # CUDA _int_mm needs more than 16 rows in the left matrix.
        q8 = torch.cat([q8, q8.new_zeros((32 - b, q8.shape[1]))])
    vals, idx = [], []
    for s in range(0, x8.shape[0], chunk):
        dots = torch._int_mm(q8, x8[s:s + chunk].T)[:b]
        sc = dots.float() * scale[s:s + chunk]
        v, i = sc.topk(min(k, sc.shape[1]), dim=1)  # A last chunk can hold fewer than k rows.
        vals.append(v)
        idx.append(i + s)
    return _merge(vals, idx, k)


def _sync(device: str) -> None:
    import torch

    if device == "cuda":
        torch.cuda.synchronize()


def free_bytes(device: str) -> int | None:
    import torch

    if device == "cuda":
        return torch.cuda.mem_get_info()[0]
    return None


def run_torch(args, log) -> list[dict]:
    import torch

    device = args.device
    out = []
    q16_all, q8_all = _queries(max(args.batches) * (args.iters + args.warmup), device)
    for n in args.sizes:
        fp16_top: list[list[int]] | None = None
        for dtype in args.dtypes:
            free = free_bytes(device)
            need = needed_bytes(n, dtype, args.chunk, max(args.batches))
            if free is not None and need * 1.1 > free:
                out.append({"n": n, "dtype": dtype, "skipped": f"needs about {need / 2**30:.1f} GiB, "
                                                                 f"{free / 2**30:.1f} GiB free"})
                log(f"skip N={n} {dtype}: {out[-1]['skipped']}")
                continue
            start = time.perf_counter()
            rows = scale = None
            try:
                rows, scale = _rows(n, dtype, device)
                _sync(device)
            except (RuntimeError, torch.OutOfMemoryError) as e:
                out.append({"n": n, "dtype": dtype, "error": f"building rows: {type(e).__name__}: {str(e)[:300]}"})
                log(f"N={n} {dtype} failed: {out[-1]['error']}")
            if rows is None:
                # The traceback is gone here, so the half-built rows can be freed.
                if device == "cuda":
                    torch.cuda.empty_cache()
                continue
            log(f"N={n} {dtype}: rows built in {time.perf_counter() - start:.1f} s, "
                f"{rows.element_size() * rows.nelement() / 2**30:.2f} GiB")

            def call(lo: int, hi: int):
                if dtype == "fp16":
                    return scan_fp16(rows, q16_all[lo:hi], K, args.chunk)
                return scan_int8(rows, scale, q8_all[lo:hi], K, args.chunk)

            try:
                top32 = call(0, 32).cpu().tolist()
                if dtype == "fp16":
                    fp16_top = top32
                for b in args.batches:
                    for w in range(args.warmup):
                        call(w * b, (w + 1) * b).cpu()
                    ms = []
                    for it in range(args.warmup, args.warmup + args.iters):
                        _sync(device)
                        t0 = time.perf_counter()
                        call(it * b, (it + 1) * b).cpu()  # .cpu() waits for the device.
                        ms.append((time.perf_counter() - t0) * 1000)
                    st = ms_stats(ms)
                    row = {"n": n, "dtype": dtype, "batch": b, "batch_ms": st,
                           "per_query_ms_p50": round(st["p50"] / b, 4), "qps_p50": round(b / st["p50"] * 1000, 1),
                           "rows_gib": round(rows.element_size() * rows.nelement() / 2**30, 3),
                           "dollars_per_1m_queries": dollars_per_million(st["p50"], b, args.price_per_hour)}
                    if dtype == "int8" and fp16_top is not None:
                        row["int8_agreement_with_fp16_top10"] = agreement(fp16_top, top32)
                    out.append(row)
                    log(json.dumps(row))
            except (RuntimeError, torch.OutOfMemoryError) as e:
                out.append({"n": n, "dtype": dtype, "error": f"{type(e).__name__}: {str(e)[:300]}"})
                log(f"N={n} {dtype} failed: {out[-1]['error']}")
            del rows, scale
            if device == "cuda":
                torch.cuda.empty_cache()
    return out


# ---- numpy, the local CPU baseline ----

def run_numpy(args, log) -> list[dict]:
    import numpy as np

    rng = np.random.default_rng(SEED)
    out = []
    for n in args.sizes:
        x = rng.standard_normal((n, DIM), dtype=np.float32)
        x /= np.linalg.norm(x, axis=1, keepdims=True)
        sc = np.abs(x).max(axis=1) / 127
        x8 = np.clip(np.round(x / sc[:, None]), -127, 127).astype(np.int8)
        q = rng.standard_normal((max(args.batches) * (args.iters + args.warmup), DIM), dtype=np.float32)
        q /= np.linalg.norm(q, axis=1, keepdims=True)
        q8 = np.clip(np.round(q / (np.abs(q).max(axis=1, keepdims=True) / 127)), -127, 127).astype(np.int32)

        def top(scores, ids=None):  # scores (b, m) -> ids (b, min(K, m)), best first
            k = min(K, scores.shape[1])
            part = np.argpartition(-scores, k - 1, axis=1)[:, :k]
            best = np.take_along_axis(part, np.argsort(-np.take_along_axis(scores, part, 1), axis=1), 1)
            return best if ids is None else np.take_along_axis(ids, best, 1)

        def fp32(lo, hi):
            return top(q[lo:hi] @ x.T)

        def int8(lo, hi):
            qb = q8[lo:hi]
            # Keep only each chunk's top K, so --chunk bounds the score scratch.
            cand_s, cand_i = [], []
            for s in range(0, n, args.chunk):
                part = (x8[s:s + args.chunk].astype(np.int32) @ qb.T).T * sc[s:s + args.chunk]
                ids = top(part) + s
                cand_i.append(ids)
                cand_s.append(np.take_along_axis(part, ids - s, 1))
            return top(np.concatenate(cand_s, axis=1), np.concatenate(cand_i, axis=1))

        ref = fp32(0, 32).tolist()
        for dtype, fn in (("fp32", fp32), ("int8", int8)):
            got32 = fn(0, 32).tolist()
            for b in args.batches:
                for w in range(args.warmup):
                    fn(w * b, (w + 1) * b)
                ms = []
                for it in range(args.warmup, args.warmup + args.iters):
                    t0 = time.perf_counter()
                    fn(it * b, (it + 1) * b)
                    ms.append((time.perf_counter() - t0) * 1000)
                st = ms_stats(ms)
                row = {"n": n, "dtype": dtype, "batch": b, "batch_ms": st,
                       "per_query_ms_p50": round(st["p50"] / b, 4), "qps_p50": round(b / st["p50"] * 1000, 1)}
                if dtype == "int8":
                    row["int8_agreement_with_fp32_top10"] = agreement(ref, got32)
                out.append(row)
                log(json.dumps(row))
    return out


def _meta(args) -> dict:
    device = "cpu" if args.backend == "numpy" else args.device
    meta = {"backend": args.backend, "device": device, "dim": DIM, "k": K, "seed": SEED, "iters": args.iters,
            "warmup": args.warmup, "chunk": args.chunk, "price_per_hour": args.price_per_hour,
            "python": platform.python_version(), "platform": platform.platform(), "machine": platform.machine()}
    try:
        meta["cpu"] = next(line.split(":", 1)[1].strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
                           if line.startswith("model name"))
    except (OSError, StopIteration):
        meta["cpu"] = platform.processor()
        if sys.platform == "darwin":
            import subprocess

            meta["cpu"] = subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True,
                                         text=True).stdout.strip()
    import numpy

    meta["numpy"] = numpy.__version__
    if args.backend == "torch":
        import torch

        meta["torch"], meta["torch_threads"] = torch.__version__, torch.get_num_threads()
        if args.device == "cuda":
            p = torch.cuda.get_device_properties(0)
            meta.update({"gpu": p.name, "gpu_mem_gib": round(p.total_memory / 2**30, 2), "cuda": torch.version.cuda})
    return meta


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    p.add_argument("--backend", choices=("torch", "numpy"), default="torch")
    p.add_argument("--device", choices=("cuda", "cpu"), default="cuda")
    p.add_argument("--sizes", type=int, nargs="+", default=[100_000, 1_000_000, 10_000_000, 30_000_000])
    p.add_argument("--dtypes", nargs="+", choices=("fp16", "int8"), default=["fp16", "int8"])
    p.add_argument("--batches", type=int, nargs="+", default=[1, 32])
    p.add_argument("--iters", type=int, default=50)
    p.add_argument("--warmup", type=int, default=5)
    p.add_argument("--chunk", type=int, default=4_194_304, help="rows per scan step, a multiple of 8")
    p.add_argument("--price-per-hour", type=float, default=0.80, help="HF l4x1 list price, $ per hour")
    p.add_argument("--json", type=Path)
    args = p.parse_args(argv)
    if args.chunk % 8 or any(n % 8 for n in args.sizes) or max(args.batches) > 32:
        p.error("--chunk and --sizes must be multiples of 8, and batches at most 32")
    if args.backend == "torch" and args.device == "cuda":
        import torch

        if not torch.cuda.is_available():
            print("scan: --device cuda but torch sees no CUDA device", file=sys.stderr)
            return 1

    def log(msg: str) -> None:
        print(f"[{time.strftime('%H:%M:%S')}] {msg}", file=sys.stderr, flush=True)

    meta = _meta(args)
    log(json.dumps(meta))
    rows = run_numpy(args, log) if args.backend == "numpy" else run_torch(args, log)
    result = {"meta": meta, "rows": rows}
    blob = json.dumps(result)
    if args.json:
        args.json.write_text(blob + "\n", encoding="utf-8")
    print("RESULT_JSON " + blob, flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
