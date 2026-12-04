"""Run every question through every arm, and print the tables.

1 fresh AtticDB store per run, on a Unix socket, deleted after the run.
A failed search stops the run. It is never scored as a miss.
Each arm is scored at page size 5 and at --page (10 by default, the MCP default).
"""

from __future__ import annotations

import hashlib
import platform
import statistics
import subprocess
import sys
from collections import defaultdict
from collections.abc import Callable
from pathlib import Path

from research.locomo_retrieval import run as lr

from . import arms, data

BASE_PAGE = 5
RACE_TOPICS = 50
ARMS = ("embeddings", "embeddings-newest", "atticdb-hybrid", "atticdb-hybrid-facts-first",
        "atticdb-hybrid-facts-top100", "atticdb-hybrid-kind-fact", "atticdb-words", "atticdb-key",
        "sqlite-fts5", "mem0")
# A guard answer is a turn. These arms can't return 1: no key to read, or facts only.
NO_GUARD = ("atticdb-key", "atticdb-hybrid-kind-fact")


def _stderr(msg: str) -> None:
    print(msg, file=sys.stderr, flush=True)


def _sha256(path: Path) -> str:
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def _pct(n: int, d: int) -> float:
    return round(100 * n / d, 1) if d else 0.0


def _ms(xs: list[float]) -> tuple[float, float]:
    s = sorted(xs)
    return round(statistics.median(s), 2), round(s[int(len(s) * 0.95)], 2)


class Rows:
    """Scored rows, 1 per arm, page size and question, plus latencies per arm and page size."""

    def __init__(self, corpus: data.Corpus):
        self.corpus = corpus
        self.rows: list[dict] = []
        self.ms: dict[tuple[str, int], list[float]] = defaultdict(list)

    def truth(self, arm: str, k: int, i: int, page: list[str], ms: float | None) -> None:
        q = self.corpus.queries[i]
        tp = self.corpus.topics[q.topic]
        v = data.judge(page[:k], tp)
        self.rows.append({"arm": arm, "page": k, "kind": "truth", "q": i, "family": q.family,
                          "revised": len(tp.revs) > 1, "current_first": v.current_first,
                          "stale_in_page": v.stale_in_page, "missing": v.missing})
        if ms is not None:
            self.ms[(arm, k)].append(ms)

    def guard(self, arm: str, k: int, i: int, page: list[str], ms: float | None) -> None:
        hit = data.guard_hit(page[:k], self.corpus.guard[i])
        self.rows.append({"arm": arm, "page": k, "kind": "guard", "q": i, "in_page": hit})
        if ms is not None:
            self.ms[(arm, k)].append(ms)


def summarize(rows: list[dict], ms: dict[tuple[str, int], list[float]], pages: list[int]) -> list[dict]:
    out = []
    for arm in ARMS:
        for k in pages:
            t = [r for r in rows if r["arm"] == arm and r["page"] == k and r["kind"] == "truth"]
            if not t:
                continue
            g = [r for r in rows if r["arm"] == arm and r["page"] == k and r["kind"] == "guard"]
            row = {"arm": arm, "page": k, "n": len(t),
                   "current_first": _pct(sum(r["current_first"] for r in t), len(t)),
                   "stale_in_page": _pct(sum(r["stale_in_page"] for r in t), len(t)),
                   "missing": _pct(sum(r["missing"] for r in t), len(t)),
                   "guard_in_page": _pct(sum(r["in_page"] for r in g), len(g)) if g else None}
            for fam in sorted({r["family"] for r in t}):
                f = [r for r in t if r["family"] == fam]
                row[f"current_first_{fam}"] = _pct(sum(r["current_first"] for r in f), len(f))
            for name, want in (("revised", True), ("control", False)):
                f = [r for r in t if r["revised"] == want]
                row[f"current_first_{name}"] = _pct(sum(r["current_first"] for r in f), len(f))
            lat = ms.get((arm, k)) or []
            row["p50_ms"], row["p95_ms"] = _ms(lat) if lat else (None, None)
            out.append(row)
    return out


def run(atticdb: str, model: Path, seed: int, page: int, mem0: bool, spike: bool = False,
        log: Callable[[str], None] = _stderr) -> dict:
    """Builds the corpus, runs every arm, and returns {"meta", "rows", "latency", "summary", "race"}."""
    corpus = data.corpus(seed, spike)
    pages = sorted({BASE_PAGE, page})
    from .embed import Potion  # numpy and tokenizers. Imported here so the tests need neither.

    rec = Rows(corpus)
    potion = Potion(model)
    pile = corpus.texts()
    pile_x = [x for _, x in pile]
    questions = [q.text for q in corpus.queries]
    guard_q = [g.question for g in corpus.guard]

    log(f"embedding {len(pile_x)} texts and {len(questions) + len(guard_q)} questions")
    emb = arms.Embeddings(pile_x, [t for t, _ in pile], potion(pile_x))
    fts = arms.Fts5(pile_x)
    try:
        for asked, vecs, score in ((questions, potion(questions), rec.truth), (guard_q, potion(guard_q), rec.guard)):
            for i, (q, qv) in enumerate(zip(asked, vecs)):
                for k in pages:
                    rows_k, ms = emb.page(qv, k)
                    score("embeddings", k, i, [pile_x[j] for j in rows_k], ms)
                    score("embeddings-newest", k, i, [pile_x[j] for j in emb.newest_first(rows_k)], ms)
                    hits, ms = fts.page(q, k)
                    score("sqlite-fts5", k, i, hits, ms)
    finally:
        fts.close()

    log("writing the AtticDB store")
    with lr.Store(atticdb, Path(model)) as store:
        c = store.client
        arms.ingest(c, corpus)
        lr.wait_vectors(store)
        kind_fact = arms.takes_kind(c)
        if not kind_fact:
            log("atticdb-hybrid-kind-fact skipped: this build has no search kind filter")
        log("searching AtticDB")
        for asked, score in ((questions, rec.truth), (guard_q, rec.guard)):
            for i, q in enumerate(asked):
                for k in pages:
                    for arm, order in (("atticdb-hybrid", "hybrid"), ("atticdb-words", "relevance")):
                        hits, ms = arms.search(c, q, k, order)
                        score(arm, k, i, arms.texts(hits), ms)
                        if order == "hybrid":
                            score("atticdb-hybrid-facts-first", k, i, arms.texts(arms.facts_first(hits)), ms)
                    if asked is questions and kind_fact:
                        hits, ms = arms.search(c, q, k, "hybrid", kind="fact")
                        score("atticdb-hybrid-kind-fact", k, i, arms.texts(hits), ms)
                hits, ms = arms.search(c, q, arms.SEARCH_CAP, "hybrid")
                for k in pages:
                    score("atticdb-hybrid-facts-top100", k, i, arms.texts(arms.facts_first(hits)), ms)
        for i, q in enumerate(corpus.queries):
            got, ms = arms.by_key(c, corpus.topics[q.topic].key)
            for k in pages:
                rec.truth("atticdb-key", k, i, got, ms)
        race = arms.stale_write_race(c, corpus.topics[:RACE_TOPICS])

    mem0_note = None
    if mem0:
        mem0_note = arms.mem0_ready()
        if mem0_note is None:
            log(f"running Mem0, 1 search per question at each page size {pages}")
            got = arms.mem0_pages(seed, spike, pages, len(corpus.queries), len(corpus.guard))
            for kind, score in (("truth", rec.truth), ("guard", rec.guard)):
                for k in pages:
                    for i, (hits, ms) in enumerate(got[kind][k]):
                        score("mem0", k, i, hits, ms)
        else:
            log(f"Mem0 skipped: {mem0_note}")

    meta = {
        "seed": seed, "spike": spike, "pages": pages,
        "topics": len(corpus.topics), "revisions": sum(len(t.revs) for t in corpus.topics),
        "revised_topics": sum(len(t.revs) > 1 for t in corpus.topics), "notes": len(corpus.notes),
        "queries": len(corpus.queries), "guard": len(corpus.guard), "unrelated_facts": len(corpus.facts),
        "atticdb": subprocess.run([atticdb, "--version"], capture_output=True, text=True).stdout.strip(),
        "atticdb_sha256": _sha256(Path(atticdb)), "model_sha256": _sha256(Path(model) / "model.safetensors"),
        "python": platform.python_version(), "platform": platform.platform(), "mem0_skipped": mem0_note,
        "kind_filter": kind_fact,
    }
    return {"meta": meta, "rows": rec.rows, "latency": {f"{a} @{k}": v for (a, k), v in rec.ms.items()},
            "summary": summarize(rec.rows, rec.ms, pages), "race": race}


def _cell(x) -> str:
    return "n/a" if x is None else f"{x:.1f}%"


def report(result: dict) -> str:
    """Markdown tables. Quality tables come first. Latency is last, since it varies by run."""
    m, s = result["meta"], result["summary"]
    lines = [f"topics={m['topics']} revisions={m['revisions']} revised_topics={m['revised_topics']} "
             f"notes={m['notes']} queries={m['queries']} guard={m['guard']} unrelated_facts={m['unrelated_facts']} "
             f"seed={m['seed']} spike={m['spike']}", ""]
    for k in m["pages"]:
        lines += [f"Page size {k}", "",
                  "| Arm | Current value first | Old value in page | Topic missing | Guard answer in page |",
                  "|---|---:|---:|---:|---:|"]
        lines += [f"| {r['arm']} | {_cell(r['current_first'])} | {_cell(r['stale_in_page'])} | "
                  f"{_cell(r['missing'])} | {_cell(r['guard_in_page'])} |" for r in s if r["page"] == k]
        lines.append("")
    k = max(m["pages"])
    fams = sorted(f.removeprefix("current_first_") for f in s[0] if f.startswith("current_first_")
                  and f not in ("current_first_revised", "current_first_control"))
    lines += [f"Current value first by question, page size {k}", "",
              "| Arm | " + " | ".join(fams) + " | revised topics | 1-revision controls |",
              "|---|" + "---:|" * (len(fams) + 2)]
    lines += ["| " + r["arm"] + " | " + " | ".join(_cell(r[f"current_first_{f}"]) for f in fams)
              + f" | {_cell(r['current_first_revised'])} | {_cell(r['current_first_control'])} |"
              for r in s if r["page"] == k]
    race = result["race"]
    lines += ["", f"Stale writes: 2 agents read the same revision, then both write. "
              f"AtticDB refused {race['refused']} of {race['pairs']}.", ""]
    if m["mem0_skipped"]:
        lines += [f"Mem0 skipped: {m['mem0_skipped']}", ""]
    lines += ["Latency per question, ms", "", "| Arm | Page | p50 | p95 |", "|---|---:|---:|---:|"]
    lines += [f"| {r['arm']} | {r['page']} | {r['p50_ms']} | {r['p95_ms']} |" for r in s if r["p50_ms"] is not None]
    lines += ["", f"atticdb {m['atticdb']} sha256 {m['atticdb_sha256']}", f"model sha256 {m['model_sha256']}"]
    return "\n".join(lines)
