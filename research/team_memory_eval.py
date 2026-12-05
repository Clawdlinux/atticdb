"""Many agents, one memory: updates lost when several agents edit the same decisions.

K agents run at once, each as its own client. Each round, an agent picks 1 of 4 decision keys,
reads it, thinks for a seeded random 10 to 30 ms, then writes `<agent>-<round> after <tag it read>`.
At the end, each key's final value is followed back to the seed through those pointers.
Lost: acked, but not in the final value's history chain. Its effect is not in the final state.
Silently lost: lost, and no writer ever read it.

Backends: 1 shared MEMORY.md file, edited 2 ways, the MCP reference memory server 2.0.0, SQLite
in WAL mode, Mem0 OSS with local Ollama and Qdrant, and AtticDB over `atticdb mcp`. A control adds
a stale-write check by hand: SQLite compare-and-set. Nothing calls the network, except Mem0's
embedder on localhost.
"""

from __future__ import annotations

import argparse
import itertools
import json
import multiprocessing
import os
import random
import re
import sqlite3
import statistics
import subprocess
import sys
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor, wait
from pathlib import Path
from tempfile import TemporaryDirectory

from bench.contention import Mcp
from research.locomo_retrieval.run import Store, child_env
from research.retry_residue_eval import (
    MEM0_EMBEDDER,
    MEM0_LLM,
    OLLAMA,
    check_reference,
    versions,
)

KEYS = ("repo/demo/deploy/region", "repo/demo/build/runner", "repo/demo/api/encoding",
        "repo/demo/tests/fixture")
SEED = "seed"
ARMS = ("markdown-edit", "markdown-rewrite", "mcp-reference", "sqlite-upsert", "mem0", "sqlite-cas", "atticdb-mcp")
LABELS = {"markdown-edit": "MEMORY.md, exact-line edit tool",
          "markdown-rewrite": "MEMORY.md, write tool rewrites the whole file from its earlier read",
          "mcp-reference": "MCP reference memory server 2.0.0", "sqlite-upsert": "SQLite upsert, WAL",
          "mem0": "Mem0 OSS 2.2.1", "sqlite-cas": "Control: SQLite compare-and-set",
          "atticdb-mcp": "AtticDB `atticdb mcp`"}
OK, CONFLICT, ERROR = "ok", "conflict", "error"
MAX_TRIES = 50  # Reads and writes per round, before the agent gives up on that round.
EMPTY_READ_PAUSE = 0.001
PROCESS_START = 3.0  # Seconds for spawned agent processes to import, before they all start.
CHILD_TIMEOUT = 600
HEADER = "# Team memory"
TAG = r"a\d+-\d+"
VALUE = re.compile(rf"{SEED}|({TAG}) after ({SEED}|{TAG})")
LINE = re.compile(r"- (\S+): (.*)")


# Values, chains and integrity


def value(tag: str, after: str) -> str:
    return f"{tag} after {after}"


def parse_value(text: str) -> tuple[str, str | None] | None:
    """(tag, tag it was built on), or None for text this eval never writes."""
    m = VALUE.fullmatch(text)
    if not m:
        return None
    return (SEED, None) if m[0] == SEED else (m[1], m[2])


def lost_writes(writes: list[dict], finals: dict[str, list[str]]) -> list[dict]:
    """Acked writes outside the history chain of every value left in the store, by tag.

    writes: {"key", "tag", "after", "acked", "seen"} per write. `after` is the value the write
    built on. `seen` lists every other value the writer read, on any try. finals: every value
    each key holds at the end.
    """
    acked = {w["tag"]: w for w in writes if w["acked"]}
    kept = set()
    for key, values in finals.items():
        for text in values:
            parsed = parse_value(text)
            tag = parsed[0] if parsed else None
            while tag in acked and acked[tag]["key"] == key and tag not in kept:
                kept.add(tag)
                tag = acked[tag]["after"]
    return [acked[tag] for tag in sorted(acked) if tag not in kept]


def losses(writes: list[dict], finals: dict[str, list[str]]) -> dict:
    """Lost writes, split in 2. lost_seen: some writer read it, to build on or not. silent: no
    writer ever read it."""
    read = {w["after"] for w in writes} | {tag for w in writes for tag in w["seen"]}
    lost = lost_writes(writes, finals)
    seen = sum(w["tag"] in read for w in lost)
    return {"acked": sum(w["acked"] for w in writes), "lost": len(lost), "silent": len(lost) - seen,
            "lost_seen": seen}


def compact(writes: list[dict]) -> list[list]:
    """[key index, tag, after, acked, conflicts], plus `seen` when not empty. See expand."""
    return [[KEYS.index(w["key"]), w["tag"], w["after"], int(w["acked"]), w["conflicts"]]
            + ([w["seen"]] if w["seen"] else []) for w in writes]


def expand(records: list[list]) -> list[dict]:
    return [{"key": KEYS[r[0]], "tag": r[1], "after": r[2], "acked": bool(r[3]), "conflicts": r[4],
             "seen": r[5] if len(r) > 5 else []} for r in records]


def render_markdown(values: dict[str, str]) -> str:
    return "\n".join([HEADER, *(f"- {key}: {text}" for key, text in values.items())]) + "\n"


def parse_markdown(text: str, keys) -> dict:
    """Every value per key, and lines that are neither the header nor `- <key>: <value>`."""
    values: dict[str, list[str]] = {key: [] for key in keys}
    bad = 0
    for line in text.splitlines():
        if not line.strip() or line == HEADER:
            continue
        m = LINE.fullmatch(line)
        if m and m[1] in values and parse_value(m[2]):
            values[m[1]].append(m[2])
        else:
            bad += 1
    return {"values": values, "bad_lines": bad}


def integrity(values: dict[str, list[str]], bad_lines: int) -> dict:
    """Whether every key holds exactly 1 well-formed value and nothing else is broken."""
    keys_ok = sum(len(v) == 1 and parse_value(v[0]) is not None for v in values.values())
    multi = sum(len(v) > 1 for v in values.values())
    return {"keys_ok": keys_ok, "bad_lines": bad_lines, "multi_value_keys": multi,
            "intact": keys_ok == len(values) and bad_lines == 0}


def parse_think(ms: str) -> tuple[float, float]:
    """'20' -> (0.02, 0.02) seconds. '10-30' -> (0.01, 0.03), drawn uniformly each round."""
    low, _, high = ms.partition("-")
    return float(low) / 1000, float(high or low) / 1000


def schedule(think: tuple[float, float]) -> str:
    return "lockstep" if think[0] == think[1] else "jittered"


def spread(xs) -> dict:
    return {"median": statistics.median(xs), "min": min(xs), "max": max(xs)}


# 1 agent


def agent(n: int, client, rounds: int, think: tuple[float, float], seed: int, start_at: float) -> dict:
    """Read, think, write, for each round. A refused write reads again and retries.

    Think times come from their own RNG, so jitter doesn't change which keys an agent picks.
    """
    rng, think_rng = random.Random(f"{seed}/{n}"), random.Random(f"{seed}/{n}/think")
    writes, empty_reads, errors = [], 0, []
    lag = time.time() - start_at
    time.sleep(max(0.0, -lag))
    for r in range(rounds):
        key, tag = rng.choice(KEYS), f"a{n}-{r}"
        outcome, after, read, conflicts, tries = None, None, [], 0, 0
        while tries < MAX_TRIES:
            tries += 1
            try:
                parsed = [p for p in map(parse_value, client.read(key)) if p]
            except Exception as e:  # noqa: BLE001 - a failed read is retried, and reported.
                errors.append(f"read: {type(e).__name__}: {e}")
                parsed = []
            if not parsed:
                empty_reads += 1
                time.sleep(EMPTY_READ_PAUSE)
                continue
            after = parsed[-1][0]
            read += [p[0] for p in parsed if p[0] not in read]
            time.sleep(think_rng.uniform(*think))
            try:
                outcome = client.write(key, value(tag, after))
            except Exception as e:  # noqa: BLE001 - not acked, and reported.
                errors.append(f"write: {type(e).__name__}: {e}")
                outcome = ERROR
            if outcome != CONFLICT:
                break
            conflicts += 1
        writes.append({"key": key, "tag": tag, "after": after, "acked": outcome == OK,
                       "seen": [t for t in read if t != after],
                       "conflicts": conflicts})
    return {"writes": writes, "empty_reads": empty_reads, "errors": errors[:5], "error_count": len(errors),
            "start_lag": max(0.0, lag)}


def in_threads(clients: list, rounds: int, think: tuple[float, float], seed: int,
               timeout: float = CHILD_TIMEOUT) -> list[dict]:
    """1 thread per agent. A thread can't be killed, so on timeout each agent's backend child is.
    Its blocked calls then fail fast, the threads end, and this raises TimeoutError."""
    start_at = time.time() + 0.2
    with ThreadPoolExecutor(len(clients)) as pool:
        futures = [pool.submit(agent, n, c, rounds, think, seed, start_at) for n, c in enumerate(clients)]
        _, running = wait(futures, timeout)
        if running:
            for c in clients:
                if hasattr(c, "mcp"):
                    c.mcp.proc.kill()
            raise TimeoutError(f"{len(running)} agents still ran after {timeout} s. Their backends were killed")
        return [f.result() for f in futures]


def process_agent(arm: str, path: str, n: int, rounds: int, think: tuple[float, float], seed: int,
                  start_at: float) -> dict:
    client = {"markdown-rewrite": lambda: MarkdownFile(path), "markdown-edit": lambda: MarkdownFile(path, edit=True),
              "sqlite-upsert": lambda: SqliteUpsert(path), "sqlite-cas": lambda: SqliteCas(path)}[arm]()
    return agent(n, client, rounds, think, seed, start_at)


def in_processes(arm: str, path: Path, k: int, rounds: int, think: tuple[float, float], seed: int,
                 worker=process_agent, timeout: float = CHILD_TIMEOUT) -> list[dict]:
    """1 spawned process per agent, as separate apps would be. On timeout, kills them and raises."""
    start_at = time.time() + PROCESS_START
    pool = multiprocessing.get_context("spawn").Pool(k)
    try:
        jobs = pool.starmap_async(worker, [(arm, str(path), n, rounds, think, seed, start_at) for n in range(k)],
                                  chunksize=1)
        return jobs.get(timeout)
    except multiprocessing.TimeoutError:
        raise TimeoutError(f"{arm} agents still ran after {timeout} s. They were killed") from None
    finally:
        pool.terminate()
        pool.join()


# Backends. read(key) returns every value the key holds. write(key, text) returns OK or CONFLICT.
# Both raise on a backend error, so the agent counts it.


class MarkdownFile:
    """1 agent's MEMORY.md. A write swaps the key's line it read and writes the whole file. No lock.

    edit=False, a write tool: the file it writes is the text it read before thinking.
    edit=True, an exact-text edit tool: at write time it reads the file again and swaps the line
    it read for the new one. If that line is gone, the edit fails. Another write can still land
    between this 2nd read and the write.
    """

    def __init__(self, path: str, edit: bool = False):
        self.path, self.edit, self.text, self.line = path, edit, "", ""

    def read(self, key):
        with open(self.path, encoding="utf-8") as f:
            self.text = f.read()
        values = parse_markdown(self.text, KEYS)["values"][key]
        self.line = f"- {key}: {values[-1]}" if values else ""
        return values

    def write(self, key, text):
        if self.edit:
            with open(self.path, encoding="utf-8") as f:
                self.text = f.read()
        lines = self.text.split("\n")
        if self.line not in lines:
            return CONFLICT
        lines[lines.index(self.line)] = f"- {key}: {text}"
        with open(self.path, "w", encoding="utf-8") as f:
            f.write("\n".join(lines))
        return OK


class SqliteUpsert:
    def __init__(self, path: str):
        self.db = sqlite3.connect(path, timeout=30, isolation_level=None)

    def read(self, key):
        row = self.db.execute("SELECT value FROM decisions WHERE key = ?", (key,)).fetchone()
        return [row[0]] if row else []

    def write(self, key, text):
        self.db.execute("INSERT INTO decisions (key, value) VALUES (?, ?) "
                        "ON CONFLICT(key) DO UPDATE SET value = excluded.value", (key, text))
        return OK


class SqliteCas(SqliteUpsert):
    """Writes only if the row still holds the value this agent read."""

    def read(self, key):
        self.seen = super().read(key)
        return self.seen

    def write(self, key, text):
        changed = self.db.execute("UPDATE decisions SET value = ? WHERE key = ? AND value = ?",
                                  (text, key, self.seen[-1])).rowcount
        return OK if changed == 1 else CONFLICT


class Reference:
    """Replaces the decision: deletes the observations it read, then adds the new one."""

    def __init__(self, entry: str, env: dict, cwd: str):
        self.mcp, self.values = Mcp(["node", entry], env, cwd), []

    def read(self, key):
        result = self.mcp.call("open_nodes", {"names": [key]})
        if result.get("isError"):
            raise RuntimeError(f"open_nodes: {result['content']}")
        entities = result.get("structuredContent", {}).get("entities", [])
        self.values = list(entities[0]["observations"]) if entities else []
        return self.values

    def write(self, key, text):
        for tool, args in (("delete_observations", {"deletions": [{"entityName": key, "observations": self.values}]}),
                           ("add_observations", {"observations": [{"entityName": key, "contents": [text]}]})):
            result = self.mcp.call(tool, args)
            if result.get("isError"):
                raise RuntimeError(f"{tool}: {result['content']}")
        return OK


class Atticdb:
    """`fact_set` in `atticdb mcp` is conditional on the LSN this child last read (D107)."""

    def __init__(self, argv: list[str], env: dict, cwd: str):
        self.mcp = Mcp(argv, env, cwd)

    def read(self, key):
        result = self.mcp.call("fact_get", {"key": key})
        if result.get("isError"):
            raise RuntimeError(f"fact_get: {result['content']}")
        fact = result["structuredContent"]["fact"]
        return [fact["content"]] if fact else []

    def write(self, key, text):
        result = self.mcp.call("fact_set", {"key": key, "content": text})
        if not result.get("isError"):
            return OK
        if result["content"][0]["text"].startswith("conflict:"):
            return CONFLICT
        raise RuntimeError(f"fact_set: {result['content']}")


class Mem0Shared:
    """1 agent's handle on a Memory object shared by every agent thread."""

    def __init__(self, memory, ids: dict[str, str]):
        self.memory, self.ids = memory, ids

    def read(self, key):
        found = self.memory.get(self.ids[key])
        return [found["memory"]] if found else []

    def write(self, key, text):
        self.memory.update(self.ids[key], text=text)
        return OK


# 1 cell: a fresh store, K agents, the final state


def markdown_cell(arm, root: Path, k, rounds, think, seed):
    path = root / "MEMORY.md"
    path.write_text(render_markdown({key: SEED for key in KEYS}), encoding="utf-8")
    agents = in_processes(arm, path, k, rounds, think, seed)
    parsed = parse_markdown(path.read_text(encoding="utf-8"), KEYS)
    return agents, parsed["values"], parsed["bad_lines"]


def create_sqlite(path: Path) -> None:
    db = sqlite3.connect(path, isolation_level=None)
    try:
        db.execute("PRAGMA journal_mode=WAL")
        db.execute("CREATE TABLE decisions (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        db.executemany("INSERT INTO decisions VALUES (?, ?)", [(key, SEED) for key in KEYS])
    finally:
        db.close()


def sqlite_cell(arm, root: Path, k, rounds, think, seed):
    path = root / "decisions.db"
    create_sqlite(path)
    agents = in_processes(arm, path, k, rounds, think, seed)
    db = sqlite3.connect(path)
    try:
        final = dict(db.execute("SELECT key, value FROM decisions").fetchall())
    finally:
        db.close()
    return agents, {key: [final[key]] if key in final else [] for key in KEYS}, 0


def reference_cell(root: Path, k, rounds, think, seed, entry):
    memory = root / "memory.jsonl"
    env = {"PATH": os.environ["PATH"], "HOME": str(root), "MEMORY_FILE_PATH": str(memory)}
    clients = [Reference(entry, env, str(root)) for _ in range(k)]
    try:
        clients[0].mcp.call("create_entities", {"entities": [
            {"name": key, "entityType": "decision", "observations": [SEED]} for key in KEYS]})
        agents = in_threads(clients, rounds, think, seed)
    finally:
        for c in clients:
            c.mcp.close()
    values, bad = {key: [] for key in KEYS}, 0
    for line in memory.read_text(encoding="utf-8").splitlines():
        try:
            item = json.loads(line)
        except ValueError:
            bad += 1
            continue
        if item.get("type") == "entity" and item.get("name") in values:
            values[item["name"]] += item["observations"]
    return agents, values, bad


def atticdb_cell(k, rounds, think, seed, binary):
    with Store(binary) as store:
        home = str(Path(store.root) / "zh")
        env = child_env(home)
        env["ATTICDB_TOKEN"] = Store._token(str(Path(home) / "atticdb.json"))

        def client(name):
            return Atticdb([binary, "mcp", "--url", f"unix://{store.sock}", "--agent", name, "--session", "team"],
                           env, store.root)

        seeder = client("seed")
        try:
            for key in KEYS:
                seeder.read(key)
                if seeder.write(key, SEED) != OK:
                    raise RuntimeError(f"could not seed {key}")
        finally:
            seeder.mcp.close()
        clients = [client(f"a{n}") for n in range(k)]
        try:
            agents = in_threads(clients, rounds, think, seed)
        finally:
            for c in clients:
                c.mcp.close()
        reader = client("audit")
        try:
            return agents, {key: reader.read(key) for key in KEYS}, 0
        finally:
            reader.mcp.close()


def mem0_child(k: int, rounds: int, think: tuple[float, float], seed: int, root: str) -> dict:
    """Runs in the Mem0 interpreter. Local Qdrant allows 1 process per path, so agents are threads."""
    os.environ.update({"MEM0_DIR": root, "MEM0_TELEMETRY": "false"})
    from mem0 import Memory

    memory = Memory.from_config({
        "history_db_path": f"{root}/history.db",
        "llm": {"provider": "ollama", "config": {"model": MEM0_LLM, "ollama_base_url": OLLAMA}},
        "embedder": {"provider": "ollama", "config": {"model": MEM0_EMBEDDER, "ollama_base_url": OLLAMA,
                                                    "embedding_dims": 768}},
        "vector_store": {"provider": "qdrant", "config": {"path": f"{root}/qdrant", "embedding_model_dims": 768}},
    })
    try:
        ids = {key: memory.add([{"role": "user", "content": SEED}], user_id="team", metadata={"key": key},
                               infer=False)["results"][0]["id"] for key in KEYS}
        if len(set(ids.values())) != len(KEYS):
            raise RuntimeError("Mem0 merged the seed memories")
        agents = in_threads([Mem0Shared(memory, ids) for _ in range(k)], rounds, think, seed)
        values = {}
        for key, memory_id in ids.items():
            found = memory.get(memory_id)
            values[key] = [found["memory"]] if found else []
        return {"agents": agents, "values": values}
    finally:
        memory.close()
        memory.vector_store.client.close()


def mem0_cell(root: Path, k, rounds, think, seed, python):
    argv = [python, "-m", "research.team_memory_eval", "--mem0-child", str(k), str(rounds),
            f"{think[0] * 1000:g}-{think[1] * 1000:g}", str(seed), str(root)]
    r = subprocess.run(argv, cwd=Path(__file__).resolve().parent.parent, capture_output=True, text=True,
                       stdin=subprocess.DEVNULL, timeout=CHILD_TIMEOUT, check=False)
    if r.returncode != 0:
        raise RuntimeError(f"Mem0 child exited {r.returncode}: {r.stderr[-2000:]}")
    out = json.loads(r.stdout.strip().splitlines()[-1])
    return out["agents"], out["values"], 0


def run_cell(arm: str, k: int, rounds: int, think: tuple[float, float], seed: int, args) -> dict:
    started = time.monotonic()
    with TemporaryDirectory(prefix="tm-") as root:
        root = Path(root)
        if arm.startswith("markdown"):
            agents, values, bad = markdown_cell(arm, root, k, rounds, think, seed)
        elif arm.startswith("sqlite"):
            agents, values, bad = sqlite_cell(arm, root, k, rounds, think, seed)
        elif arm == "mcp-reference":
            agents, values, bad = reference_cell(root, k, rounds, think, seed, args.reference)
        elif arm == "mem0":
            agents, values, bad = mem0_cell(root, k, rounds, think, seed, args.mem0_python)
        else:
            agents, values, bad = atticdb_cell(k, rounds, think, seed, args.atticdb)
    writes = [w for a in agents for w in a["writes"]]
    lost = losses(writes, values)
    return {
        "arm": arm, "agents": k, "seed": seed, "rounds": rounds, "schedule": schedule(think),
        "think_ms": [think[0] * 1000, think[1] * 1000], **lost,
        **{f"{f}_pct": round(100 * lost[f] / lost["acked"], 1) if lost["acked"] else 0.0
           for f in ("silent", "lost_seen", "lost")},
        "attempted": len(writes), "gave_up": sum(not w["acked"] for w in writes),
        "conflicts": sum(w["conflicts"] for w in writes), "retried": sum(w["conflicts"] > 0 for w in writes),
        "empty_reads": sum(a["empty_reads"] for a in agents),
        "error_count": sum(a["error_count"] for a in agents), "errors": [e for a in agents for e in a["errors"]][:5],
        "max_start_lag": round(max(a["start_lag"] for a in agents), 3),
        **integrity(values, bad), "final": values, "writes": compact(writes),
        "seconds": round(time.monotonic() - started, 2),
    }


# Summary


def summarize(rows: list[dict]) -> list[dict]:
    cells = []
    for plan in ("jittered", "lockstep"):
        for arm in ARMS:
            for k in sorted({r["agents"] for r in rows}):
                mine = [r for r in rows if r["schedule"] == plan and r["arm"] == arm and r["agents"] == k]
                if mine:
                    cells.append(cell(plan, arm, k, mine))
    return cells


def cell(plan: str, arm: str, k: int, mine: list[dict]) -> dict:
    return {"schedule": plan, "arm": arm, "agents": k, "runs": len(mine),
            **{f: spread([r[f] for r in mine]) for f in
               ("acked", "silent", "silent_pct", "lost_seen", "lost_seen_pct", "lost", "lost_pct",
                "conflicts", "retried", "gave_up")},
            "intact": f"{sum(r['intact'] for r in mine)}/{len(mine)}",
            "multi_value_runs": sum(r["multi_value_keys"] > 0 for r in mine),
            "bad_line_runs": sum(r["bad_lines"] > 0 for r in mine),
            "empty_reads": sum(r["empty_reads"] for r in mine),
            "errors": sum(r["error_count"] for r in mine)}


def fmt(s: dict, unit: str = "") -> str:
    if s["min"] == s["max"]:
        return f"{s['median']:g}{unit}"
    return f"{s['median']:g}{unit} ({s['min']:g} to {s['max']:g})"


def markdown(cells: list[dict]) -> str:
    """1 headline table and 1 detail table per think schedule."""
    return "\n".join(tables(plan, [c for c in cells if c["schedule"] == plan])
                     for plan in ("jittered", "lockstep") if any(c["schedule"] == plan for c in cells))


def tables(plan: str, cells: list[dict]) -> str:
    """Silent loss %, lost-after-read %, then the counts per cell."""
    out = pct_table(f"Silently lost, {plan}", "silent_pct", cells) + [""]
    out += pct_table(f"Lost after a writer read it, {plan}", "lost_seen_pct", cells) + [""]
    out += [(f"| Backend, {plan} | Agents | Acked writes | Silently lost | Lost after a writer read it | All lost "
             "| Writes refused | Rounds retried | Rounds given up | Store intact |"),
            "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|"]
    for c in cells:
        out.append(f"| {LABELS[c['arm']]} | {c['agents']} | {fmt(c['acked'])} | {fmt(c['silent'])} "
                   f"| {fmt(c['lost_seen'])} | {fmt(c['lost'])} | {fmt(c['conflicts'])} | {fmt(c['retried'])} "
                   f"| {fmt(c['gave_up'])} | {c['intact']} |")
    return "\n".join(out) + "\n"


def pct_table(title: str, field: str, cells: list[dict]) -> list[str]:
    ks = sorted({c["agents"] for c in cells})
    out = [f"| {title}, median % (min to max) | " + " | ".join(f"{k} agents" for k in ks) + " |",
           "|---|" + "---:|" * len(ks)]
    for arm in ARMS:
        mine = {c["agents"]: c for c in cells if c["arm"] == arm}
        if mine:
            out.append(f"| {LABELS[arm]} | " + " | ".join(fmt(mine[k][field], "%") if k in mine else "-"
                                                         for k in ks) + " |")
    return out


def ollama_up() -> bool:
    try:
        with urllib.request.urlopen(f"{OLLAMA}/api/version", timeout=5):
            return True
    except OSError:
        return False


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--atticdb")
    parser.add_argument("--commit", help="the AtticDB commit the binary was built from")
    parser.add_argument("--reference", help="the reference server's dist/index.js. Skipped when absent")
    parser.add_argument("--mem0-python", help="a Python with mem0ai==2.2.1. Skipped when absent")
    parser.add_argument("--agents", default="2,4,8")
    parser.add_argument("--rounds", type=int, default=25)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--think-ms", default="10-30,20",
                        help="think schedules in ms, comma separated. A range is drawn per round")
    parser.add_argument("--arms", default=",".join(ARMS))
    parser.add_argument("--out", type=Path, help="write the raw rows and summary JSON here")
    parser.add_argument("--mem0-child", nargs=5, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    thinks = [parse_think(t) for t in args.think_ms.split(",")]
    if len(thinks) != len({schedule(t) for t in thinks}):
        parser.error("--think-ms takes at most 1 fixed think time and 1 range. Each is its own workload")
    arms = [a for a in args.arms.split(",") if a]
    for arm in arms:
        if arm not in ARMS:
            parser.error(f"unknown arm: {arm}. Known: {', '.join(ARMS)}")
    if args.mem0_child:
        k, rounds, think, seed, root = args.mem0_child
        print(json.dumps(mem0_child(int(k), int(rounds), parse_think(think), int(seed), root)))
        return
    if not args.atticdb:
        parser.error("--atticdb is required")
    args.atticdb = str(Path(args.atticdb).resolve(strict=True))
    if "mcp-reference" in arms and not args.reference:
        print("note: no --reference, so the MCP reference server is skipped", file=sys.stderr)
        arms.remove("mcp-reference")
    if args.reference:
        args.reference = check_reference(args.reference)
    if "mem0" in arms and not (args.mem0_python and ollama_up()):
        print("note: no --mem0-python or no Ollama, so Mem0 is skipped", file=sys.stderr)
        arms.remove("mem0")
        args.mem0_python = None
    rows = []
    for think, k, run in itertools.product(thinks, [int(x) for x in args.agents.split(",")], range(args.runs)):
        for arm in arms:
            rows.append(run_cell(arm, k, args.rounds, think, run + 1, args))
            r = rows[-1]
            print(f"{r['schedule']} {arm} K={k} seed={run + 1}: acked={r['acked']} lost={r['lost']} "
                  f"conflicts={r['conflicts']} intact={r['intact']} errors={r['error_count']} {r['seconds']}s",
                  file=sys.stderr, flush=True)
    meta = versions(argparse.Namespace(runs=args.runs, atticdb=args.atticdb, commit=args.commit,
                                       reference=args.reference, mem0_python=args.mem0_python))
    meta.update({"journal_mode": "wal", "keys": list(KEYS), "rounds": args.rounds, "think_ms": args.think_ms,
                 "max_tries": MAX_TRIES, "arms": arms,
                 "writes": "per row: [key index into keys, tag, after, acked, conflicts, seen if any]. "
                           "losses(expand(row['writes']), row['final']) recomputes the counts"})
    cells = summarize(rows)
    if args.out:
        args.out.write_text(json.dumps({"meta": meta, "summary": cells, "rows": rows}, separators=(",", ":"))
                            + "\n", encoding="utf-8")
    print(json.dumps(meta, indent=2))
    print(markdown(cells))


if __name__ == "__main__":
    main()
