"""Retry after a lost answer, and bytes left on disk after a delete, per memory system.

Eval 1, retry: a write commits, the caller drops the answer, and then retries the same write.
Eval 2, residue: records with unique markers are deleted through each system's own API.
The system is stopped, and every file under its folder is scanned for the marker bytes.

Systems: AtticDB over `atticdb mcp`, the MCP reference memory server 2.0.0, SQLite from
Python's stdlib, and Mem0 OSS with local Ollama embeddings and local Qdrant. Each cell gets
a fresh store per run. Nothing here calls the network, except Mem0's embedder on localhost.
"""

from __future__ import annotations

import argparse
import asyncio
import contextlib
import hashlib
import json
import os
import platform
import secrets
import sqlite3
import subprocess
import sys
import urllib.request
import zlib
from pathlib import Path
from tempfile import TemporaryDirectory

from research.correction_eval import session
from research.locomo_retrieval.run import Store, child_env

RUNS = 9
REFERENCE = ("@modelcontextprotocol/server-memory", "2.0.0")
FILLER = "The build runner is Ninja and the tests use the large fixture. " * 10
OLLAMA = "http://127.0.0.1:11434"
MEM0_EMBEDDER = "nomic-embed-text:v1.5"
MEM0_LLM = "qwen2.5:3b"  # Mem0 wants an LLM in its config. infer=False never calls it.
CHILD_TIMEOUT = 60
INFLATE_WINDOW = 4096
INFLATE_LIMIT = 32 << 20

RETRY_CELLS = (
    ("atticdb", "memory_append with op_id"),
    ("atticdb", "memory_append without op_id"),
    ("atticdb", "fact_set with op_id"),
    ("atticdb", "fact_set without op_id"),
    ("reference", "add_observations"),
    ("reference", "create_entities"),
    ("sqlite", "INSERT"),
    ("sqlite", "INSERT, UNIQUE op_id"),
    ("mem0", "add, infer=False"),
)
SHORT = ("short_a", "short_b")
RESIDUE_STEPS = {
    "atticdb": ("written", "forget", "purge"),
    "reference": ("written", "delete"),
    "sqlite": ("written", "DELETE", "VACUUM"),
    "mem0": ("written", "delete"),
}


def marker() -> str:
    """A short ASCII token no file holds by chance. No secret pattern matches it."""
    return f"rrmark{secrets.token_hex(8)}"


def texts() -> dict:
    """Short records stay under AtticDB's 256-byte compression floor. The long one doesn't."""
    a, b, long = marker(), marker(), marker()
    return {"short_a": f"note {a}", "short_b": f"rule {b}", "long": f"{long} {FILLER}",
            "markers": {"short_a": a, "short_b": b, "long": long}}


def scan(root: Path, markers: dict[str, str]) -> dict[str, list[str]]:
    """For each marker, the files under root whose raw bytes hold it. Sockets and links are skipped."""
    hits: dict[str, list[str]] = {name: [] for name in markers}
    for path in files(root):
        data = path.read_bytes()
        for name, value in markers.items():
            if value.encode() in data:
                hits[name].append(str(path.relative_to(root)))
    return hits


def files(root: Path) -> list[Path]:
    return [p for p in sorted(Path(root).rglob("*")) if p.is_file() and not p.is_symlink()]


def inflates_to(data: bytes, needle: bytes) -> bool:
    """Whether a raw deflate stream starting at any offset of data inflates to text holding needle.

    AtticDB stores turns of 256 bytes or more as raw deflate, so a plain byte scan can't see them.
    Trailing zeros, such as a preallocated segment's free space, are skipped.
    """
    end = len(data.rstrip(b"\0"))
    if end > INFLATE_LIMIT:
        raise ValueError(f"{end} bytes to inflate-scan is over the {INFLATE_LIMIT} byte limit")
    for start in range(end):
        try:
            text = zlib.decompressobj(-15).decompress(data[start:start + INFLATE_WINDOW], INFLATE_WINDOW)
        except zlib.error:
            continue
        if needle in text:
            return True
    return False


def inflate_scan(root: Path, markers: dict[str, str]) -> dict[str, list[str]]:
    """Like scan, but finds markers only inside raw deflate streams."""
    hits: dict[str, list[str]] = {name: [] for name in markers}
    for path in files(root):
        data = path.read_bytes()
        for name, value in markers.items():
            if inflates_to(data, value.encode()):
                hits[name].append(str(path.relative_to(root)))
    return hits


def step(name: str, markers: dict[str, str], visible: str, root: Path) -> dict:
    """1 residue observation: what the read API shows and what the files hold.

    Only the long marker gets the slower inflate scan. Short records are never compressed.
    """
    return {"step": name, "api": {k: v in visible for k, v in markers.items()},
            "disk": scan(root, markers), "inflated": inflate_scan(root, {"long": markers["long"]})}


def retry_row(stored: int, said_duplicate: bool, history: int | None = None,
              deliberate: int | None = None) -> dict:
    return {"stored": stored, "said_duplicate": said_duplicate, "history": history,
            "deliberate": deliberate}


# AtticDB


@contextlib.contextmanager
def atticdb_home(binary: str):
    """A fresh store and its server. Yields the `atticdb mcp` argv for agent `a` in session `rr`."""
    with TemporaryDirectory(prefix="rr-") as root, Store(binary) as store:
        token = Path(root) / "token"
        token.touch(mode=0o600)
        config = Path(store.root) / "zh" / "atticdb.json"
        token.write_text(Store._token(str(config)), encoding="utf-8")
        url = f"unix://{store.root}/s"
        env = {"PATH": os.environ["PATH"], "HOME": root, "ATTICDB_HOME": str(config.parent),
               "ATTICDB_NO_UPDATE_CHECK": "1"}
        connect = ["--url", url, "--token-file", str(token)]

        def cli(*args):
            r = subprocess.run([binary, *args], env=env, cwd=root, capture_output=True, text=True,
                               stdin=subprocess.DEVNULL, timeout=CHILD_TIMEOUT)
            if r.returncode != 0:
                raise RuntimeError(f"atticdb {args[0]} exited {r.returncode}: {r.stderr.strip()}")
            return r.stdout

        mcp = ([binary, "mcp", *connect, "--agent", "a", "--session", "rr"], root, env)
        yield store, mcp, cli, connect


async def atticdb_retry(binary: str, tool: str, with_op_id: bool) -> dict:
    content = f"decided {marker()}"

    def args(text, op):
        out = {"content": text}
        if tool == "fact_set":
            out["key"] = "repo/demo/build/runner"
        if with_op_id:
            out["op_id"] = op
        return out

    with atticdb_home(binary) as (_, argv, _, _):
        async with session(*argv) as mcp:
            # The 1st call commits. The caller never reads its answer, as after a client timeout.
            await mcp.tool(tool, args(content, "op-1"))
            retry = await mcp.tool(tool, args(content, "op-1"))
            said = retry["structuredContent"].get("deduplicated") is True
            if tool == "memory_append":
                turns = (await mcp.tool("memory_recent", {"n": 50}))["structuredContent"]["turns"]
                stored = sum(t["content"] == content for t in turns)
                again = f"standup {marker()}"
                await mcp.tool(tool, args(again, "op-2"))
                await mcp.tool(tool, args(again, "op-3"))
                turns = (await mcp.tool("memory_recent", {"n": 50}))["structuredContent"]["turns"]
                return retry_row(stored, said, deliberate=sum(t["content"] == again for t in turns))
            revisions = (await mcp.tool("fact_history", {"key": "repo/demo/build/runner"}))[
                "structuredContent"]["revisions"]
            stored = sum(r["content"] == content for r in revisions)
            return retry_row(stored, said, history=len(revisions))


async def atticdb_residue(binary: str) -> list[dict]:
    t = texts()
    m = t["markers"]
    with atticdb_home(binary) as (store, argv, cli, connect):
        root = Path(store.root)
        async with session(*argv) as mcp:
            await mcp.tool("memory_append", {"content": t["short_a"]})
            await mcp.tool("fact_set", {"key": "repo/demo/deploy", "content": t["short_b"]})
            await mcp.tool("memory_append", {"content": t["long"]})
            steps = [step("written", m, await visible_in(mcp), root)]
            cli("forget", "session", *connect, "--agent", "a", "--session", "rr")
            cli("forget", "key", *connect, "--key", "repo/demo/deploy")
            shown = await visible_in(mcp)
        # The adapter has exited. Stop the server, as purge needs, and keep the store's files.
        store.process.terminate()
        store.process.wait(30)
        steps.append(step("forget", m, shown, root))
        cli("purge", "--data-dir", str(root / "zh" / "data"), "--yes")
        steps.append(step("purge", m, "", root))
        # Read again through a fresh server, after the scan, so its start can't touch what was scanned.
        restart(store)
        async with session(*argv) as mcp:
            shown = await visible_in(mcp)
        steps[-1]["api"] = {k: v in shown for k, v in m.items()}
        return steps


def restart(store: Store) -> None:
    """Starts `atticdb serve` again on the stopped store, as Store.start does, with its own log."""
    home = os.path.join(store.root, "zh")
    log = os.path.join(store.root, "serve-again.log")
    argv = [store.atticdb, "serve", "--config", os.path.join(home, "atticdb.json"), "--data-dir",
            os.path.join(home, "data"), "--listen", "none", "--unix-socket", store.sock]
    with open(log, "ab") as out:
        store.process = subprocess.Popen(argv, cwd=store.root, env=child_env(home), stdin=subprocess.DEVNULL,
                                         stdout=out, stderr=out, start_new_session=True)
    store._wait_serving(log, store.sock)


async def visible_in(mcp) -> str:
    recent = await mcp.tool("memory_recent", {"n": 50})
    fact = await mcp.tool("fact_get", {"key": "repo/demo/deploy"}, allow_error=True)
    history = await mcp.tool("fact_history", {"key": "repo/demo/deploy"})
    return json.dumps([recent, fact, history])


# MCP reference memory server


@contextlib.contextmanager
def reference_home(entry: str):
    with TemporaryDirectory(prefix="rr-ref-") as root:
        env = {"PATH": os.environ["PATH"], "HOME": root, "MEMORY_FILE_PATH": str(Path(root) / "memory.jsonl")}
        yield Path(root), (["node", entry], root, env)


async def reference_retry(entry: str, tool: str) -> dict:
    content = f"decided {marker()}"
    with reference_home(entry) as (_, argv):
        async with session(*argv) as mcp:
            if tool == "create_entities":
                def call():
                    return mcp.tool(tool, {"entities": [{"name": content, "entityType": "note",
                                                         "observations": []}]})
            else:
                await mcp.tool("create_entities", {"entities": [{"name": "rr", "entityType": "session",
                                                                 "observations": []}]})

                def call():
                    return mcp.tool(tool, {"observations": [{"entityName": "rr", "contents": [content]}]})

            await call()
            retry = (await call())["structuredContent"]
            graph = (await mcp.tool("read_graph", {}))["structuredContent"]
            if tool == "create_entities":
                stored = sum(e["name"] == content for e in graph["entities"])
                return retry_row(stored, bool(retry.get("skipped")))
            [node] = graph["entities"]
            stored = node["observations"].count(content)
            said = retry["results"][0]["addedObservations"] == []
            again = f"standup {marker()}"
            for _ in range(2):
                await mcp.tool(tool, {"observations": [{"entityName": "rr", "contents": [again]}]})
            [node] = (await mcp.tool("read_graph", {}))["structuredContent"]["entities"]
            return retry_row(stored, said, deliberate=node["observations"].count(again))


async def reference_residue(entry: str) -> list[dict]:
    t = texts()
    m = t["markers"]
    with reference_home(entry) as (root, argv):
        async with session(*argv) as mcp:
            await mcp.tool("create_entities", {"entities": [
                {"name": "rr", "entityType": "session", "observations": ["kept note", t["short_a"], t["long"]]},
                {"name": "deploy", "entityType": "rule", "observations": [t["short_b"]]},
            ]})
            steps = [step("written", m, json.dumps(await mcp.tool("read_graph", {})), root)]
            await mcp.tool("delete_observations", {"deletions": [
                {"entityName": "rr", "observations": [t["short_a"], t["long"]]}]})
            await mcp.tool("delete_entities", {"entityNames": ["deploy"]})
            shown = json.dumps(await mcp.tool("read_graph", {}))
        # session() closed stdin and waited for node to exit.
        steps.append(step("delete", m, shown, root))
        return steps


# SQLite


def sqlite_retry(root: Path, unique_op_id: bool) -> dict:
    content = f"decided {marker()}"
    db = sqlite3.connect(root / "notes.db")
    try:
        db.execute("CREATE TABLE notes (id INTEGER PRIMARY KEY, op_id TEXT"
                   + (" UNIQUE" if unique_op_id else "") + ", content TEXT)")

        def insert(op_id, text):
            try:
                with db:
                    db.execute("INSERT INTO notes (op_id, content) VALUES (?, ?)", (op_id, text))
                return False
            except sqlite3.IntegrityError as e:
                return "UNIQUE" in str(e)

        insert("op-1", content)
        said = insert("op-1", content)
        stored = db.execute("SELECT count(*) FROM notes WHERE content = ?", (content,)).fetchone()[0]
        again = f"standup {marker()}"
        insert("op-2", again)
        insert("op-3", again)
        deliberate = db.execute("SELECT count(*) FROM notes WHERE content = ?", (again,)).fetchone()[0]
        return retry_row(stored, said, deliberate=deliberate)
    finally:
        db.close()


def sqlite_residue(root: Path) -> list[dict]:
    t = texts()
    m = t["markers"]
    path = root / "notes.db"

    def dump(db):
        return json.dumps(db.execute("SELECT content FROM notes").fetchall())

    db = sqlite3.connect(path)
    try:
        with db:
            db.execute("CREATE TABLE notes (id INTEGER PRIMARY KEY, content TEXT)")
            db.executemany("INSERT INTO notes (content) VALUES (?)",
                           [("kept note",), (t["short_a"],), (t["short_b"],), (t["long"],)])
        steps = [step("written", m, dump(db), root)]
        with db:
            db.execute("DELETE FROM notes WHERE content != 'kept note'")
        shown = dump(db)
    finally:
        db.close()
    steps.append(step("DELETE", m, shown, root))
    db = sqlite3.connect(path)
    try:
        db.execute("VACUUM")
        shown = dump(db)
    finally:
        db.close()
    steps.append(step("VACUUM", m, shown, root))
    return steps


def sqlite_settings() -> dict:
    db = sqlite3.connect(":memory:")
    try:
        return {"sqlite": sqlite3.sqlite_version,
                "secure_delete": db.execute("PRAGMA secure_delete").fetchone()[0],
                "journal_mode": "delete (default, file database)"}
    finally:
        db.close()


# Mem0 OSS, in a child process so each store is fresh and fully stopped


def mem0_child(kind: str, root: str) -> dict | list:
    """Runs in the Mem0 interpreter. MEM0_DIR must point into root before mem0 is imported."""
    os.environ.update({"MEM0_DIR": root, "MEM0_TELEMETRY": "false"})
    from mem0 import Memory

    memory = Memory.from_config({
        "history_db_path": f"{root}/history.db",
        "llm": {"provider": "ollama", "config": {"model": MEM0_LLM, "ollama_base_url": OLLAMA}},
        "embedder": {"provider": "ollama", "config": {"model": MEM0_EMBEDDER, "ollama_base_url": OLLAMA,
                                                    "embedding_dims": 768}},
        "vector_store": {"provider": "qdrant", "config": {"path": f"{root}/qdrant", "embedding_model_dims": 768}},
    })

    def add(text):
        return memory.add([{"role": "user", "content": text}], user_id="rr", infer=False)["results"]

    def listed():
        return memory.get_all(filters={"user_id": "rr"}, top_k=100)["results"]

    try:
        if kind == "retry":
            content = f"decided {marker()}"
            add(content)
            retry = add(content)
            mine = [r for r in listed() if r["memory"] == content]
            history = sum(len(memory.history(r["id"])) for r in mine)
            again = f"standup {marker()}"
            add(again)
            add(again)
            deliberate = sum(r["memory"] == again for r in listed())
            return retry_row(len(mine), retry == [], history=history, deliberate=deliberate)
        t = texts()
        m = t["markers"]
        add("kept note")
        ids = [add(t[name])[0]["id"] for name in ("short_a", "short_b", "long")]
        steps = [step("written", m, json.dumps(listed()), Path(root))]
        for memory_id in ids:
            memory.delete(memory_id)
        shown = json.dumps(listed())
        history = json.dumps([memory.history(i) for i in ids])
        steps.append({"step": "delete", "api": {k: v in shown for k, v in m.items()},
                      "history_api": {k: v in history for k, v in m.items()}, "markers": m})
        return steps
    finally:
        memory.close()
        memory.vector_store.client.close()


def mem0_run(python: str, kind: str) -> dict | list:
    with TemporaryDirectory(prefix="rr-mem0-") as root:
        r = subprocess.run([python, "-m", "research.retry_residue_eval", "--mem0-child", kind, root],
                           cwd=Path(__file__).resolve().parent.parent, capture_output=True, text=True,
                           stdin=subprocess.DEVNULL, timeout=CHILD_TIMEOUT * 5)
        if r.returncode != 0:
            raise RuntimeError(f"Mem0 child exited {r.returncode}: {r.stderr[-2000:]}")
        out = json.loads(r.stdout.strip().splitlines()[-1])
        if kind == "residue":
            # The child has exited, so Qdrant and the history DB are closed.
            last = out[-1]
            markers = last.pop("markers")
            last["disk"] = scan(Path(root), markers)
            last["inflated"] = inflate_scan(Path(root), {"long": markers["long"]})
        return out


# Runs and summaries


async def run_all(args) -> dict:
    rows = []
    for run in range(args.runs):
        for system, cell in RETRY_CELLS:
            if system == "atticdb":
                tool = cell.split()[0]
                row = await atticdb_retry(args.atticdb, tool, cell.endswith("with op_id"))
            elif system == "reference":
                if not args.reference:
                    continue
                row = await reference_retry(args.reference, cell)
            elif system == "sqlite":
                with TemporaryDirectory(prefix="rr-sql-") as root:
                    row = sqlite_retry(Path(root), "UNIQUE" in cell)
            else:
                if not args.mem0_python:
                    continue
                row = mem0_run(args.mem0_python, "retry")
            rows.append({"eval": "retry", "system": system, "cell": cell, "run": run, **row})
        residues = {"atticdb": lambda: atticdb_residue(args.atticdb)}
        if args.reference:
            residues["reference"] = lambda: reference_residue(args.reference)
        for system, steps in residues.items():
            for s in await steps():
                rows.append({"eval": "residue", "system": system, "run": run, **s})
        with TemporaryDirectory(prefix="rr-sql-") as root:
            for s in sqlite_residue(Path(root)):
                rows.append({"eval": "residue", "system": "sqlite", "run": run, **s})
        if args.mem0_python:
            for s in mem0_run(args.mem0_python, "residue"):
                rows.append({"eval": "residue", "system": "mem0", "run": run, **s})
        print(f"run {run + 1}/{args.runs} done", file=sys.stderr, flush=True)
    return {"meta": versions(args), "rows": rows}


def frac(rows, test) -> str:
    return f"{sum(1 for r in rows if test(r))}/{len(rows)}"


def summarize(rows: list[dict]) -> dict:
    """Counts per cell, as `k/n` strings. A dash means the system has no such tool."""
    retry, residue = [], []
    for system, cell in RETRY_CELLS:
        mine = [r for r in rows if r["eval"] == "retry" and r["system"] == system and r["cell"] == cell]
        if not mine:
            continue
        has_history = mine[0]["history"] is not None
        has_repeat = mine[0]["deliberate"] is not None
        retry.append({
            "system": system, "cell": cell,
            "one_copy": frac(mine, lambda r: r["stored"] == 1),
            "copies": sorted({r["stored"] for r in mine}),
            "said_duplicate": frac(mine, lambda r: r["said_duplicate"]),
            "history_one": frac(mine, lambda r: r["history"] == 1) if has_history else "-",
            "deliberate_two": frac(mine, lambda r: r["deliberate"] == 2) if has_repeat else "-",
        })
    for system, steps in RESIDUE_STEPS.items():
        for name in steps:
            mine = [r for r in rows if r["eval"] == "residue" and r["system"] == system and r["step"] == name]
            if not mine:
                continue
            entry = {"system": system, "step": name}
            entry["short_api"] = frac(mine, lambda r: any(r["api"][k] for k in SHORT))
            entry["short_disk"] = frac(mine, lambda r: any(r["disk"][k] for k in SHORT))
            entry["short_files"] = sorted({f for r in mine for k in SHORT for f in r["disk"][k]})
            entry["long_api"] = frac(mine, lambda r: r["api"]["long"])
            entry["long_raw"] = frac(mine, lambda r: bool(r["disk"]["long"]))
            entry["long_inflated"] = frac(mine, lambda r: bool(r["inflated"]["long"]))
            entry["long_disk"] = frac(mine, lambda r: bool(r["disk"]["long"] or r["inflated"]["long"]))
            entry["long_files"] = sorted({f for r in mine for f in r["disk"]["long"] + r["inflated"]["long"]})
            entry["any_disk"] = frac(mine, lambda r: any(r["disk"].values()) or bool(r["inflated"]["long"]))
            if "history_api" in mine[0]:
                entry["history_api"] = frac(mine, lambda r: any(r["history_api"].values()))
            residue.append(entry)
    return {"retry": retry, "residue": residue}


def markdown(summary: dict) -> str:
    out = ["| System and write | 1 copy after retry | Retry reply said duplicate | History shows 1 revision "
           "| 2 deliberate same-text writes kept 2 |", "|---|---:|---:|---:|---:|"]
    for r in summary["retry"]:
        out.append(f"| {r['system']}: {r['cell']} | {r['one_copy']} | {r['said_duplicate']} "
                   f"| {r['history_one']} | {r['deliberate_two']} |")
    out += ["", "| System and step | Short markers via read API | Short markers on disk "
                "| Long marker via read API | Long marker on disk, raw scan | Long marker on disk, inflate scan "
                "|", "|---|---:|---:|---:|---:|---:|"]
    for r in summary["residue"]:
        out.append(f"| {r['system']}: {r['step']} | {r['short_api']} | {r['short_disk']} "
                   f"| {r['long_api']} | {r['long_raw']} | {r['long_inflated']} |")
    return "\n".join(out) + "\n"


# Versions


def git_commit(binary: str) -> str | None:
    r = subprocess.run(["git", "rev-parse", "HEAD"], cwd=Path(binary).resolve().parent, capture_output=True,
                       text=True)
    return r.stdout.strip() or None


def versions(args) -> dict:
    with open(args.atticdb, "rb") as f:
        sha = hashlib.file_digest(f, "sha256").hexdigest()
    meta = {
        "runs": args.runs, "platform": platform.platform(), "python": platform.python_version(),
        "atticdb": subprocess.run([args.atticdb, "--version"], capture_output=True, text=True).stdout.strip(),
        "atticdb_sha256": sha, "atticdb_commit": args.commit or git_commit(args.atticdb),
        **sqlite_settings(),
    }
    if args.reference:
        package = json.loads((Path(args.reference).resolve().parent.parent / "package.json").read_text())
        meta["reference"] = f"{package['name']}@{package['version']}"
        meta["node"] = subprocess.run(["node", "--version"], capture_output=True, text=True).stdout.strip()
    if args.mem0_python:
        code = ("import importlib.metadata as m, json; print(json.dumps({p: m.version(p) for p in "
                "('mem0ai', 'qdrant-client', 'ollama')}))")
        r = subprocess.run([args.mem0_python, "-c", code], capture_output=True, text=True, check=True)
        meta["mem0"] = json.loads(r.stdout)
        with urllib.request.urlopen(f"{OLLAMA}/api/version", timeout=5) as v:
            meta["ollama"] = json.load(v)["version"]
        with urllib.request.urlopen(f"{OLLAMA}/api/tags", timeout=5) as v:
            meta["embedder"] = {m["name"]: m["digest"] for m in json.load(v)["models"]
                                if m["name"] == MEM0_EMBEDDER}
    return meta


def check_reference(entry: str) -> str:
    entry = str(Path(entry).resolve(strict=True))
    package = json.loads((Path(entry).parent.parent / "package.json").read_text(encoding="utf-8"))
    if (package["name"], package["version"]) != REFERENCE:
        raise ValueError("use @modelcontextprotocol/server-memory@2.0.0")
    return entry


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--atticdb")
    parser.add_argument("--reference", help="the reference server's dist/index.js. Skipped when absent")
    parser.add_argument("--mem0-python", help="a Python with mem0ai==2.2.1. Skipped when absent")
    parser.add_argument("--commit", help="the AtticDB commit the binary was built from")
    parser.add_argument("--runs", type=int, default=RUNS)
    parser.add_argument("--out", type=Path, help="write the raw rows and summary JSON here")
    parser.add_argument("--mem0-child", nargs=2, metavar=("KIND", "ROOT"), help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    if args.mem0_child:
        print(json.dumps(mem0_child(*args.mem0_child)))
        return
    if not args.atticdb:
        parser.error("--atticdb is required")
    args.atticdb = str(Path(args.atticdb).resolve(strict=True))
    if args.reference:
        args.reference = check_reference(args.reference)
    result = asyncio.run(run_all(args))
    result["summary"] = summarize(result["rows"])
    if args.out:
        args.out.write_text(json.dumps(result, indent=1) + "\n", encoding="utf-8")
    print(json.dumps(result["meta"], indent=2))
    print(markdown(result["summary"]))


if __name__ == "__main__":
    main()
