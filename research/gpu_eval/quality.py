# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "numpy==2.3.5",
#   "tokenizers==0.22.1",
#   "huggingface_hub==0.36.0",
#   "torch==2.9.1",
#   "transformers==4.57.3",
#   "sentence-transformers==5.1.2",
# ]
# ///
"""Q1: does a bigger embedder, or a cross-encoder reranker, fix synonym recall on the truth benchmark?

Same corpus and questions as research/truth_eval (seed 7, the wide corpus). Nothing there is changed.
Each model ranks 3 piles for each of the 450 truth questions:

  store   what AtticDB holds: the current fact per key, the 50 office facts, and every chat turn.
          recall@k: the topic's current fact is in the top k.
  facts   current facts only, the 150 topic facts and 50 office facts. Like search with kind=fact.
          recall@k as above.
  truth   truth_eval's embeddings pile: every revision and every turn.
          current-first@k: truth_eval's judge over the top k.

The reranker takes potion-base-8M's top 20 in each pile and reorders them. Below 20, nothing moves.
Latency is per question, batch size 1: encode the question, scan the store pile, take the top 10.
For the reranker it also scores 20 pairs. The scan is numpy on the host CPU in every case.

Run it here:      uv run research/gpu_eval/quality.py --device cpu
Run it on a GPU:  hf jobs uv run --flavor l4x1 --timeout 30m research/gpu_eval/quality.py --device cuda
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import platform
import statistics
import sys
import tempfile
import time
import urllib.request
from dataclasses import dataclass
from pathlib import Path
from types import ModuleType

SEED = 7
RERANK_DEPTH = 20
WARMUP = 10
PAGES = (1, 5, 10)
# truth_eval at the commit this note ran on. Used when the script runs outside the repo, as on HF Jobs.
TRUTH_COMMIT = "e1ef33ae1d95ce2a393829f128561b071d8cdd7d"
TRUTH_SHA256 = {
    "data.py": "bee9f8050c960ea002657567691f489cedbbaf0cf607fc63f1fe02b50909b03f",
    "embed.py": "f97163b3bbc018157cb06c7524d88474cb5e638710869f690ae98848eaef4a66",
}
POTION_SHA256 = "f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2"


@dataclass(frozen=True)
class Model:
    name: str
    repo: str
    revision: str
    query_prefix: str = ""
    doc_prefix: str = ""


POTION = Model("potion-base-8M", "minishlab/potion-base-8M", "bf8b056651a2c21b8d2565580b8569da283cab23")
# Prefixes as each model card says for short query to passage retrieval.
EMBEDDERS = (
    POTION,
    Model("bge-small-en-v1.5", "BAAI/bge-small-en-v1.5", "5c38ec7c405ec4b44b94cc5a9bb96e735b38267a",
          query_prefix="Represent this sentence for searching relevant passages: "),
    Model("e5-base-v2", "intfloat/e5-base-v2", "f52bf8ec8c7124536f0efb74aca902b2995e5bcd",
          query_prefix="query: ", doc_prefix="passage: "),
)
RERANKER = Model("bge-reranker-v2-m3", "BAAI/bge-reranker-v2-m3", "953dc6f6f85a1b2dbfca4c34a2796e7dde08d41e")


# ---- truth_eval's data and embedder, unchanged ----

def _sha256(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


def _import(name: str, path: Path) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod  # dataclasses look the module up while the class is built.
    spec.loader.exec_module(mod)
    return mod


def load_truth_eval() -> tuple[ModuleType, ModuleType, dict]:
    """data.py and embed.py from the repo when present, else from GitHub at TRUTH_COMMIT, hash checked."""
    local = Path(__file__).resolve().parents[1] / "truth_eval"
    out, info = {}, {}
    for fname, want in TRUTH_SHA256.items():
        path = local / fname
        if path.is_file():
            got, source = _sha256(path.read_bytes()), str(path)
        else:
            url = f"https://raw.githubusercontent.com/Clawdlinux/atticdb/{TRUTH_COMMIT}/research/truth_eval/{fname}"
            with urllib.request.urlopen(url, timeout=60) as r:
                body = r.read()
            got, source = _sha256(body), url
            if got != want:
                raise SystemExit(f"{url} has sha256 {got}, want {want}")
            path = Path(tempfile.mkdtemp(prefix="truth-")) / fname
            path.write_bytes(body)
        out[fname] = _import(f"truth_eval_{fname[:-3]}", path)
        info[fname] = {"source": source, "sha256": got, "pinned": got == want}
    return out["data.py"], out["embed.py"], info


# ---- piles and scoring: pure, no numpy ----

@dataclass(frozen=True)
class Piles:
    store: list[str]
    store_target: list[int]  # Per topic: the row of its current fact in `store`.
    facts: list[str]
    facts_target: list[int]
    truth: list[str]


def build_piles(corpus) -> Piles:
    """`store` and `facts` in write order, as AtticDB holds them. `truth` is truth_eval's pile."""
    fact_rows = ([(tp.revs[-1].t, tp.revs[-1].text, i) for i, tp in enumerate(corpus.topics)]
                 + [(f.t, f.text, None) for f in corpus.facts])
    turn_rows = [(n.t, n.text, None) for n in corpus.notes] + [(g.t, g.turn, None) for g in corpus.guard]

    def pile(rows):
        rows = sorted(rows, key=lambda r: r[0])
        target = [-1] * len(corpus.topics)
        for j, (_, _, topic) in enumerate(rows):
            if topic is not None:
                target[topic] = j
        return [r[1] for r in rows], target

    store, store_target = pile(fact_rows + turn_rows)
    facts, facts_target = pile(fact_rows)
    return Piles(store, store_target, facts, facts_target, [x for _, x in corpus.texts()])


def rerank(order: list[int], scores: list[float], depth: int) -> list[int]:
    """The top `depth` of `order` by `scores` (high first, stable), then the rest unchanged."""
    head = order[:depth]
    if len(scores) != len(head):
        raise ValueError(f"{len(scores)} scores for {len(head)} rows")
    by = sorted(range(len(head)), key=lambda i: -scores[i])
    return [head[i] for i in by] + order[depth:]


def pct(n: int, d: int) -> float:
    return round(100 * n / d, 1) if d else 0.0


def ms_stats(xs: list[float]) -> dict:
    s = sorted(xs)
    return {"p50": round(statistics.median(s), 2), "p95": round(s[int(len(s) * 0.95)], 2), "n": len(s)}


def summarize(rows: list[dict], families: list[str]) -> dict:
    """Per family and over all: recall@1/5/10 in store and facts, current-first@5/10 in truth."""
    out = {}
    for fam in ["all", *families]:
        r = [x for x in rows if fam == "all" or x["family"] == fam]
        cell = {"n": len(r)}
        for k in PAGES:
            cell[f"store_r@{k}"] = pct(sum(x["store_rank"] < k for x in r), len(r))
            cell[f"facts_r@{k}"] = pct(sum(x["facts_rank"] < k for x in r), len(r))
        for k in (5, 10):
            cell[f"truth_cf@{k}"] = pct(sum(x[f"cf{k}"] for x in r), len(r))
        out[fam] = cell
    return out


# ---- models ----

def _cpu_name() -> str:
    try:
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    if sys.platform == "darwin":
        import subprocess

        return subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True,
                              text=True).stdout.strip()
    return platform.processor()


def _device_info(device: str) -> dict:
    import numpy
    import sentence_transformers
    import torch
    import transformers

    info = {"device": device, "torch": torch.__version__, "torch_threads": torch.get_num_threads(),
            "transformers": transformers.__version__, "sentence_transformers": sentence_transformers.__version__,
            "numpy": numpy.__version__, "python": platform.python_version(), "platform": platform.platform(),
            "cpu": _cpu_name()}
    if device == "cuda":
        info["gpu"] = torch.cuda.get_device_name(0)
        info["cuda"] = torch.version.cuda
    return info


def _sync(device: str) -> None:
    if device == "cuda":
        import torch

        torch.cuda.synchronize()


class Encoder:
    """Texts to an (n, dim) float32 array of unit rows. potion-base-8M always runs on the CPU."""

    def __init__(self, m: Model, device: str, embed_mod: ModuleType):
        self.m = m
        if m is POTION:
            from huggingface_hub import hf_hub_download

            path = hf_hub_download(m.repo, "model.safetensors", revision=m.revision)
            hf_hub_download(m.repo, "tokenizer.json", revision=m.revision)
            got = _sha256(Path(path).read_bytes())
            if got != POTION_SHA256:
                raise SystemExit(f"potion-base-8M sha256 {got}, want {POTION_SHA256}")
            self.potion = embed_mod.Potion(Path(path).parent)
        else:
            from sentence_transformers import SentenceTransformer

            self.st = SentenceTransformer(m.repo, revision=m.revision, device=device)

    def docs(self, texts: list[str]):
        if self.m is POTION:
            return self.potion(texts)
        return self.st.encode([self.m.doc_prefix + t for t in texts], batch_size=64, normalize_embeddings=True,
                              convert_to_numpy=True, show_progress_bar=False)

    def query(self, text: str):
        if self.m is POTION:
            return self.potion([text])[0]
        return self.st.encode([self.m.query_prefix + text], normalize_embeddings=True, convert_to_numpy=True,
                              show_progress_bar=False)[0]


def order(matrix, qv) -> list[int]:
    """truth_eval's scan, the same numpy call as arms.Embeddings.page, as the whole ranking."""
    import numpy as np

    return [int(i) for i in np.argsort(-(matrix @ qv))]


def evaluate(device: str, limit: int | None, log) -> dict:
    data, embed_mod, truth_info = load_truth_eval()
    corpus = data.corpus(SEED, spike=False)
    piles = build_piles(corpus)
    queries = corpus.queries[:limit] if limit else corpus.queries
    families = sorted({q.family for q in queries})
    log(f"store {len(piles.store)} rows, facts {len(piles.facts)}, truth pile {len(piles.truth)}, "
        f"{len(queries)} questions")
    result = {"meta": {"seed": SEED, "queries": len(queries), "store_rows": len(piles.store),
                       "facts_rows": len(piles.facts), "truth_rows": len(piles.truth),
                       "topics": len(corpus.topics), "revisions": sum(len(t.revs) for t in corpus.topics),
                       "notes": len(corpus.notes), "rerank_depth": RERANK_DEPTH, "truth_eval": truth_info,
                       **_device_info(device)},
              "models": {}}

    def score(name: str, orders, ms: list[float], extra: dict) -> None:
        rows = []
        for q, (o_store, o_facts, o_truth), t in zip(queries, orders, ms):
            tp = corpus.topics[q.topic]
            page = [piles.truth[j] for j in o_truth[:10]]
            rows.append({"family": q.family, "topic": q.topic,
                         "store_rank": o_store.index(piles.store_target[q.topic]),
                         "facts_rank": o_facts.index(piles.facts_target[q.topic]),
                         "cf5": data.judge(page[:5], tp).current_first,
                         "cf10": data.judge(page, tp).current_first, "ms": round(t, 3)})
        result["models"][name] = {**extra, "summary": summarize(rows, families), "latency_ms": ms_stats(ms),
                                  "rows": rows}
        log(f"{name}: all {result['models'][name]['summary']['all']}")
        log(f"{name}: latency {result['models'][name]['latency_ms']}")

    potion_orders = None
    for m in EMBEDDERS:
        log(f"loading {m.repo}@{m.revision[:7]}")
        enc = Encoder(m, device, embed_mod)
        _sync(device)
        start = time.perf_counter()
        store_m = enc.docs(piles.store)
        _sync(device)
        ingest_s = time.perf_counter() - start
        facts_m, truth_m = enc.docs(piles.facts), enc.docs(piles.truth)
        for q in queries[:WARMUP]:
            order(store_m, enc.query(q.text))
        orders, ms = [], []
        for q in queries:
            _sync(device)
            start = time.perf_counter()
            qv = enc.query(q.text)
            order(store_m, qv)[:10]
            _sync(device)
            ms.append((time.perf_counter() - start) * 1000)
            orders.append((order(store_m, qv), order(facts_m, qv), order(truth_m, qv)))
        if m is POTION:
            potion_orders = orders
        score(m.name, orders, ms, {"repo": m.repo, "revision": m.revision, "dim": int(store_m.shape[1]),
                                   "runs_on": "cpu" if m is POTION else device,
                                   "embed_store_s": round(ingest_s, 3)})
        del enc

    log(f"loading {RERANKER.repo}@{RERANKER.revision[:7]}")
    from sentence_transformers import CrossEncoder

    ce = CrossEncoder(RERANKER.repo, revision=RERANKER.revision, device=device)
    potion = Encoder(POTION, "cpu", embed_mod)
    store_p = potion.docs(piles.store)

    def ce_scores(question: str, texts: list[str]) -> list[float]:
        return [float(s) for s in ce.predict([(question, t) for t in texts], batch_size=RERANK_DEPTH,
                                             show_progress_bar=False)]

    for q in queries[:WARMUP]:
        ce_scores(q.text, [piles.store[j] for j in order(store_p, potion.query(q.text))[:RERANK_DEPTH]])
    orders, ms = [], []
    for q, (o_store, o_facts, o_truth) in zip(queries, potion_orders):
        _sync(device)
        start = time.perf_counter()
        head = order(store_p, potion.query(q.text))[:RERANK_DEPTH]
        s = ce_scores(q.text, [piles.store[j] for j in head])
        rerank(head, s, RERANK_DEPTH)[:10]
        _sync(device)
        ms.append((time.perf_counter() - start) * 1000)
        if head != o_store[:RERANK_DEPTH]:
            raise RuntimeError(f"potion top {RERANK_DEPTH} changed between passes for {q.text!r}")
        new_facts = rerank(o_facts, ce_scores(q.text, [piles.facts[j] for j in o_facts[:RERANK_DEPTH]]),
                           RERANK_DEPTH)
        new_truth = rerank(o_truth, ce_scores(q.text, [piles.truth[j] for j in o_truth[:RERANK_DEPTH]]),
                           RERANK_DEPTH)
        orders.append((rerank(o_store, s, RERANK_DEPTH), new_facts, new_truth))
    score(f"potion top {RERANK_DEPTH} + {RERANKER.name}", orders, ms,
          {"repo": RERANKER.repo, "revision": RERANKER.revision, "runs_on": device})
    return result


def report(result: dict) -> str:
    m = result["meta"]
    lines = [f"device={m['device']} gpu={m.get('gpu')} cpu={m['cpu']} torch={m['torch']} "
             f"threads={m['torch_threads']} queries={m['queries']}", ""]
    for fam in ("all", "synonym"):
        lines += [f"Questions: {fam}", "",
                  "| Model | runs on | store r@1 | store r@5 | facts r@1 | facts r@5 | facts r@10 | truth cf@10 "
                  "| p50 ms | p95 ms |", "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|"]
        for name, x in result["models"].items():
            s = x["summary"].get(fam)
            if s is None:
                continue
            lines.append(f"| {name} | {x['runs_on']} | {s['store_r@1']} | {s['store_r@5']} | {s['facts_r@1']} | "
                         f"{s['facts_r@5']} | {s['facts_r@10']} | {s['truth_cf@10']} | "
                         f"{x['latency_ms']['p50']} | {x['latency_ms']['p95']} |")
        lines.append("")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    p.add_argument("--device", choices=("cpu", "cuda"), default="cpu")
    p.add_argument("--limit", type=int, help="first N questions only, for a quick check")
    p.add_argument("--json", type=Path, help="also write the full result here")
    args = p.parse_args(argv)
    if args.device == "cuda":
        import torch

        if not torch.cuda.is_available():
            print("quality: --device cuda but torch sees no CUDA device", file=sys.stderr)
            return 1

    def log(msg: str) -> None:
        print(f"[{time.strftime('%H:%M:%S')}] {msg}", file=sys.stderr, flush=True)

    result = evaluate(args.device, args.limit, log)
    print(report(result), flush=True)
    blob = json.dumps(result)
    if args.json:
        args.json.write_text(blob + "\n", encoding="utf-8")
    print("RESULT_JSON " + blob, flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
