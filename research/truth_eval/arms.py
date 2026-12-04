"""The arms. Each one turns 1 question into 1 page of hit texts, best first.

Arms are fixed before any run, and never tuned on answers.
  embeddings                 every statement and turn embedded with potion-base-8M, cosine top k
  embeddings-newest          the same page, reordered newest first
  atticdb-hybrid             facts by fact_put with if_lsn, turns by append, search order=hybrid
  atticdb-hybrid-facts-first the same page, facts moved above turns
  atticdb-hybrid-facts-top100 the top 100 hybrid hits, facts moved above turns, cut to k
  atticdb-hybrid-kind-fact   search order=hybrid with kind=fact: current facts only
  atticdb-words              search order=relevance, words only
  atticdb-key                the agent reads the fact by key with fact_get, as the chat-start block does
  sqlite-fts5                every statement and turn in 1 FTS5 table, content words OR'd, bm25 order
  mem0                       Mem0 OSS, local Ollama embeddings, local Qdrant, add(infer=False), search
"""

from __future__ import annotations

import json
import os
import sqlite3
import subprocess
import sys
import time
import urllib.request
from pathlib import Path
from tempfile import TemporaryDirectory

from research.locomo_retrieval import words
from research.locomo_retrieval.arms import atticdb_client

from . import data

SEARCH_CAP = 100  # The server's limit cap. The top-100 facts-first arm reads this many.
MEM0_USER = "truth"
MEM0_TIMEOUT = 1800  # Seconds for the Mem0 child. It embeds about 1,000 texts on local Ollama.
OLLAMA = "http://127.0.0.1:11434"

Page = list[str]


class SearchError(Exception):
    """A search failed or gave a reply that can't be scored. It stops the run."""


# ---- in-process arms ----

class Embeddings:
    """Cosine top k over a fixed pile. `t` orders the pile by write time."""

    def __init__(self, texts: list[str], t: list[int], matrix):
        self.texts, self.t, self.matrix = texts, t, matrix

    def page(self, qv, k: int) -> tuple[list[int], float]:
        """Row indexes of the top k, and the ms the scan took. Same call as the spike."""
        import numpy as np  # Here, so the tests of the pure helpers need no numpy.

        start = time.perf_counter()
        top = list(np.argsort(-(self.matrix @ qv))[:k])
        return top, (time.perf_counter() - start) * 1000

    def newest_first(self, rows: list[int]) -> list[int]:
        return sorted(rows, key=lambda j: -self.t[j])


class Fts5:
    """An in-memory FTS5 table over the same texts. Rowid breaks bm25 ties, so runs repeat."""

    def __init__(self, texts: list[str]):
        self.db = sqlite3.connect(":memory:")
        self.db.execute("CREATE VIRTUAL TABLE t USING fts5(content)")
        self.db.executemany("INSERT INTO t (content) VALUES (?)", [(x,) for x in texts])

    def page(self, question: str, k: int) -> tuple[Page, float | None]:
        terms = words.content_words(question)
        if not terms:
            return [], None
        query = " OR ".join(f'"{w}"' for w in terms)  # Content words are [a-z0-9]+. No escapes needed.
        start = time.perf_counter()
        rows = self.db.execute("SELECT content FROM t WHERE t MATCH ? ORDER BY bm25(t), rowid LIMIT ?",
                               (query, k)).fetchall()
        return [r[0] for r in rows], (time.perf_counter() - start) * 1000

    def close(self) -> None:
        self.db.close()


# ---- AtticDB ----

def ingest(client, corpus: data.Corpus) -> None:
    """Writes every event in time order. Topic revisions use if_lsn, as a careful agent would."""
    events = sorted([(r.t, "fact", tp.key, r.agent, r.text) for tp in corpus.topics for r in tp.revs]
                    + [(f.t, "fact", f.key, f.agent, f.text) for f in corpus.facts]
                    + [(n.t, "turn", None, None, n.text) for n in corpus.notes]
                    + [(g.t, "turn", None, None, g.turn) for g in corpus.guard])
    lsn: dict[str, int] = {}
    for _, kind, key, agent, text in events:
        if kind == "fact":
            rec = client.fact_put(key, text, agent=agent, if_lsn=lsn.get(key, 0))
            lsn[key] = rec["lsn"]
        else:
            client.append("claude-code", "s1", [{"role": "assistant", "content": text}])


def search(client, question: str, k: int, order: str, kind: str | None = None) -> tuple[list[dict], float]:
    """1 page of hits. `kind` is sent only when set."""
    start = time.perf_counter()
    try:
        reply = client.search(question, limit=k, order=order, **({"kind": kind} if kind else {}))
    except atticdb_client.Error as e:
        raise SearchError(str(e)) from e
    ms = (time.perf_counter() - start) * 1000
    hits = reply.get("hits") if isinstance(reply, dict) else None
    if not isinstance(hits, list) or not all(isinstance(h, dict) and isinstance(h.get("content"), str) for h in hits):
        raise SearchError(f"search for {question!r} gave a reply with no scorable hits")
    if len(hits) > k:
        raise SearchError(f"search for {question!r} gave {len(hits)} hits for limit {k}")
    return hits, ms


def takes_kind(client) -> bool:
    """Whether the server filters search by `kind` (D131). Older builds answer 400 to it."""
    try:
        client.search("probe", limit=1, order="hybrid", kind="fact")
    except atticdb_client.Error as e:
        if "unknown query parameter" in str(e):
            return False
        raise SearchError(str(e)) from e
    return True


def texts(hits: list[dict]) -> Page:
    return [h["content"] for h in hits]


def facts_first(hits: list[dict]) -> list[dict]:
    """Facts above turns. Each group keeps its search order (a stable sort)."""
    return sorted(hits, key=lambda h: h.get("kind") != "fact")


def by_key(client, key: str) -> tuple[Page, float]:
    start = time.perf_counter()
    f = client.fact_get(key)
    return ([f["content"]] if f else []), (time.perf_counter() - start) * 1000


def stale_write_race(client, topics: tuple[data.Topic, ...]) -> dict:
    """2 agents read the same revision, then both write. Counts how often the 2nd write is refused."""
    refused = 0
    for tp in topics:
        seen = client.fact_get(tp.key)["lsn"]
        client.fact_put(tp.key, f"The {tp.subject} is changed by codex.", agent="codex", if_lsn=seen)
        try:
            client.fact_put(tp.key, f"The {tp.subject} is changed by claude.", agent="claude-code", if_lsn=seen)
        except atticdb_client.Conflict:
            refused += 1
    return {"pairs": len(topics), "refused": refused}


# ---- Mem0, in a child process so its store is fresh and fully stopped ----

def mem0_ready() -> str | None:
    """None when Mem0 can run here, else why not."""
    try:
        import mem0  # noqa: F401
    except ImportError:
        return f"mem0 is not installed in {sys.executable}"
    try:
        with urllib.request.urlopen(f"{OLLAMA}/api/tags", timeout=5) as r:
            models = {m["name"] for m in json.load(r)["models"]}
    except OSError as e:
        return f"Ollama is not reachable at {OLLAMA}: {e}"
    try:
        from research.retry_residue_eval import MEM0_EMBEDDER
    except ImportError as e:
        return f"can't load research.retry_residue_eval's Mem0 setup: {e}"
    if MEM0_EMBEDDER not in models:
        return f"Ollama has no {MEM0_EMBEDDER}"
    return None


def mem0_child(root: str, seed: int, spike: bool, pages: list[int]) -> dict:
    """Runs in the child. Same Memory config as retry_residue_eval.mem0_child.

    Writes every text in time order with add(infer=False). Then it asks every question once per
    page size, with top_k set to that size. No page is cut from a larger one.
    Returns {"truth": {k: [[page, ms], ...]}, "guard": {k: [[page, ms], ...]}}, with k as a string.
    """
    os.environ.update({"MEM0_DIR": root, "MEM0_TELEMETRY": "false"})
    from mem0 import Memory

    from research.retry_residue_eval import MEM0_EMBEDDER, MEM0_LLM

    corpus = data.corpus(seed, spike)
    memory = Memory.from_config({
        "history_db_path": f"{root}/history.db",
        "llm": {"provider": "ollama", "config": {"model": MEM0_LLM, "ollama_base_url": OLLAMA}},
        "embedder": {"provider": "ollama", "config": {"model": MEM0_EMBEDDER, "ollama_base_url": OLLAMA,
                                                    "embedding_dims": 768}},
        "vector_store": {"provider": "qdrant", "config": {"path": f"{root}/qdrant", "embedding_model_dims": 768}},
    })
    try:
        for _, text in corpus.texts():
            memory.add([{"role": "user", "content": text}], user_id=MEM0_USER, infer=False)

        def ask(question: str, k: int) -> tuple[Page, float]:
            start = time.perf_counter()
            hits = memory.search(question, filters={"user_id": MEM0_USER}, top_k=k)["results"]
            return [h["memory"] for h in hits], (time.perf_counter() - start) * 1000

        return {"truth": {str(k): [ask(q.text, k) for q in corpus.queries] for k in pages},
                "guard": {str(k): [ask(g.question, k) for g in corpus.guard] for k in pages}}
    finally:
        memory.close()
        memory.vector_store.client.close()


def parse_mem0_output(stdout: str, pages: list[int], n_truth: int, n_guard: int) -> dict:
    """The child's last stdout line as {"truth": {k: [(page, ms)]}, "guard": ...}, keyed by int k.

    Anything else raises SearchError, so the run stops with a short message.
    """
    lines = stdout.strip().splitlines()
    if not lines:
        raise SearchError("the Mem0 child printed nothing")
    try:
        got = json.loads(lines[-1])
    except ValueError as e:
        raise SearchError(f"the Mem0 child's last line is not JSON: {lines[-1][:200]!r}") from e
    out: dict[str, dict[int, list[tuple[Page, float]]]] = {}
    for kind, n in (("truth", n_truth), ("guard", n_guard)):
        by_k = got.get(kind) if isinstance(got, dict) else None
        if not isinstance(by_k, dict):
            raise SearchError(f"the Mem0 child's output has no {kind} pages")
        out[kind] = {}
        for k in pages:
            rows = by_k.get(str(k))
            ok = isinstance(rows, list) and len(rows) == n and all(
                isinstance(r, list) and len(r) == 2 and isinstance(r[0], list) and len(r[0]) <= k
                and all(isinstance(x, str) for x in r[0]) and isinstance(r[1], (int, float)) for r in rows)
            if not ok:
                raise SearchError(f"the Mem0 child's {kind} pages at size {k} are malformed")
            out[kind][k] = [(r[0], float(r[1])) for r in rows]
    return out


def mem0_pages(seed: int, spike: bool, pages: list[int], n_truth: int, n_guard: int) -> dict:
    """Pages per question at each size in `pages`, from 1 fresh Mem0 store in a child process."""
    with TemporaryDirectory(prefix="te-mem0-") as root:
        argv = [sys.executable, "-m", "research.truth_eval", "mem0-child", root, "--seed", str(seed),
                "--pages", *map(str, pages)] + (["--spike"] if spike else [])
        try:
            r = subprocess.run(argv, cwd=Path(__file__).resolve().parents[2], capture_output=True, text=True,
                               stdin=subprocess.DEVNULL, timeout=MEM0_TIMEOUT)
        except subprocess.TimeoutExpired as e:
            raise SearchError(f"the Mem0 child did not finish in {MEM0_TIMEOUT} s") from e
        if r.returncode != 0:
            raise SearchError(f"Mem0 child exited {r.returncode}: {r.stderr[-2000:]}")
        return parse_mem0_output(r.stdout, pages, n_truth, n_guard)
