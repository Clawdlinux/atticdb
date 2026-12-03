"""Throwaway spike: does search hand an agent the current truth, or a superseded one?

Synthetic project memory. 150 topics, each revised 1 to 4 times by different agents.
Scattered notes also mention old values. Arms:
  vec        every statement and note embedded, cosine top 5 (the "just use embeddings" setup)
  vec+recent same top 5, then the newest statement among them answers
  atticdb    facts via fact_put with if_lsn, notes via append, search order=hybrid, top 5
  atticdb-w  same store, order=relevance (words only)
  atticdb-key the agent reads the fact by key (fact_get), as the chat-start block does
Also: 2 agents write over the same read. Who notices?
Run: PYTHONPATH=<atticdb repo> python truth_spike.py <atticdb bin> <potion dir>
"""
import json, random, re, statistics, struct, sys, time
from pathlib import Path

import numpy as np
from tokenizers import Tokenizer

from research.locomo_retrieval import run as lr
from research.locomo_retrieval.arms import atticdb_client

SEED = 7
SERVICES = ["payments", "auth", "search", "billing", "notifications", "ingest", "reports", "gateway",
            "scheduler", "exporter"]
ATTRS = {
    "retry limit": ["2 retries", "3 retries", "5 retries", "7 retries"],
    "request timeout": ["5 seconds", "10 seconds", "30 seconds", "60 seconds"],
    "primary database": ["Postgres", "MySQL", "SQLite", "DynamoDB"],
    "cache TTL": ["1 minute", "5 minutes", "15 minutes", "1 hour"],
    "deploy region": ["us-east-1", "eu-west-1", "ap-south-1", "us-west-2"],
    "log level": ["debug", "info", "warn", "error"],
    "message queue": ["Kafka", "RabbitMQ", "SQS", "NATS"],
    "rate limit": ["100 per minute", "500 per minute", "1000 per minute", "50 per second"],
    "owning team": ["platform team", "core team", "growth team", "infra team"],
    "max batch size": ["64 items", "128 items", "256 items", "512 items"],
    "API version": ["v1", "v2", "v3", "v4"],
    "test framework": ["pytest", "unittest", "nose2", "hypothesis"],
    "build tool": ["Bazel", "Make", "Gradle", "Cargo"],
    "error format": ["RFC 7807 problem JSON", "plain text", "error codes only", "gRPC status"],
    "secrets store": ["Vault", "AWS Secrets Manager", "SOPS files", "Azure Key Vault"],
}
REASONS = ["after the incident review", "because load doubled", "to match the vendor limit",
           "per the security review", "since the migration finished", "after the cost audit"]
AGENTS = ["claude-code", "codex", "copilot-cli"]
QUERIES = ["what is the {s} now?", "which {s} should I use?"]


class Embedder:
    """potion-base-8M: static token embeddings, mean pooled, L2 normalised."""
    def __init__(self, model_dir):
        self.tok = Tokenizer.from_file(str(Path(model_dir) / "tokenizer.json"))
        raw = (Path(model_dir) / "model.safetensors").read_bytes()
        n = struct.unpack("<Q", raw[:8])[0]
        header = json.loads(raw[8:8 + n])
        name, meta = next((k, v) for k, v in header.items() if k != "__metadata__")
        a, b = meta["data_offsets"]
        assert meta["dtype"] == "F32", meta["dtype"]
        self.emb = np.frombuffer(raw[8 + n + a:8 + n + b], dtype=np.float32).reshape(meta["shape"])

    def __call__(self, texts):
        out = np.zeros((len(texts), self.emb.shape[1]), dtype=np.float32)
        for i, t in enumerate(texts):
            ids = [x for x in self.tok.encode(t, add_special_tokens=False).ids if x < len(self.emb)]
            if ids:
                v = self.emb[ids].mean(axis=0)
                out[i] = v / (np.linalg.norm(v) or 1)
        return out


def corpus():
    rng = random.Random(SEED)
    topics, notes, t = [], [], 0
    for svc in SERVICES:
        for attr, values in ATTRS.items():
            subject = f"{svc} {attr}"
            key = f"repo/demo/{svc}/{attr.replace(' ', '-').lower()}"
            vals = rng.sample(values, rng.randint(1, 4))
            revs = []
            for v in vals:
                t += 1
                revs.append({"t": t, "value": v, "agent": rng.choice(AGENTS),
                             "text": f"The {subject} is {v}, {rng.choice(REASONS)}."})
            topics.append({"subject": subject, "key": key, "revs": revs})
            for old in vals[:-1]:
                t += 1
                notes.append({"t": t, "topic": len(topics) - 1, "value": old,
                              "text": f"Earlier today we set the {subject} to {old} while testing."})
    return topics, notes


def value_of(text, topic):
    hits = [r["value"] for r in topic["revs"] if re.search(r"(?<![\w.-])" + re.escape(r["value"]) + r"(?![\w-])", text)]
    hits = [h for h in hits if not any(h != o and h in o for o in hits)]
    return hits[0] if len(hits) == 1 else None


def judge(top, topic):
    """top: texts in rank order. current@1: first text about this topic states the current value.
    stale@5: some text about this topic in top 5 states a superseded value."""
    cur = topic["revs"][-1]["value"]
    first = next((x for x in top if topic["subject"] in x), None)
    vals = [value_of(x, topic) for x in top[:5] if topic["subject"] in x]
    return (first is not None and value_of(first, topic) == cur,
            any(v is not None and v != cur for v in vals),
            first is None)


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


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
