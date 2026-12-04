"""Concurrent read-then-write agents on a few fact keys, to prove no update is lost.

Run from the repo root:
  TMPDIR=/tmp PYTHONPATH=. python bench/contention.py <atticdb bin> --path http|mcp \\
      [--agents 8] [--keys 4] [--rounds 200]

It starts a fresh `atticdb serve`. Each agent commits --rounds updates. An update reads a
random key, then writes it only at the LSN it read. A refused write reads again and retries.
- http: each agent is a thread with its own client. It writes with `fact_put(if_lsn=...)`
  and retries on `Conflict`.
- mcp: 2 `atticdb mcp` children over stdio JSON-RPC, with agents split between them. Each
  child is 1 chat, so an agent holds its child for a whole read and write. The child makes
  `fact_set` conditional on the LSN it last read (D107). A conflict is an error result.

Each write's content names its writer and the LSN it read. At the end it reads every key's
`fact_history` and counts lost updates. It also checks each key holds 1 revision per commit,
and that its oldest revision read no value. It prints commits, conflicts, retries (updates
that needed more than 1 write) and lost updates. It exits 1 on any lost update or failed
check. It also exits 1 when no write conflicted, since then nothing was tested.
"""

from __future__ import annotations

import argparse
import json
import os
import random
import re
import subprocess
import sys
import threading
import time
import urllib.parse

CHILDREN = 2
HISTORY_BYTES = 8 << 20
AFTER = re.compile(r" after (\d+)$")


def content(tag: str, base: int) -> str:
    """A write's content: who wrote it, and the LSN it read, 0 for no value."""
    return f"{tag} after {base}"


def lost_updates(history: list[dict], commits: dict[str, int]) -> int:
    """Counts commits the history doesn't keep, or that a later write never saw.

    `history` holds revisions as `{"key", "lsn", "content"}`, in any order. `commits` maps
    each committed write's tag to its LSN. A commit is lost when no revision at its LSN has
    its content's tag. It is also lost when the next revision of its key read an older LSN:
    that write replaced it unseen.
    """
    tags = {}
    by_key: dict[str, list[tuple[int, str, int]]] = {}
    for revision in history:
        text = revision["content"]
        found = AFTER.search(text)
        tag, base = (text[:found.start()], int(found.group(1))) if found else (text, -1)
        tags[revision["lsn"]] = tag
        by_key.setdefault(revision["key"], []).append((revision["lsn"], tag, base))
    lost = {tag for tag, lsn in commits.items() if tags.get(lsn) != tag}
    for revisions in by_key.values():
        revisions.sort()
        for (lsn, tag, _), (_, _, base) in zip(revisions, revisions[1:]):
            if base != lsn:
                lost.add(tag)
    return len(lost)


def audit(history: list[dict], keys: dict[str, str]) -> list[str]:
    """Per key, checks history holds exactly as many revisions as commits, and that the
    oldest read no value. `keys` maps each commit's tag to its key. Returns the problems."""
    problems, by_key = [], {}
    for revision in history:
        by_key.setdefault(revision["key"], []).append(revision)
    for key in sorted(set(by_key) | set(keys.values())):
        revisions = sorted(by_key.get(key, []), key=lambda r: r["lsn"])
        commits = sum(1 for k in keys.values() if k == key)
        if len(revisions) != commits:
            problems.append(f"{key}: {len(revisions)} revisions for {commits} commits")
        found = AFTER.search(revisions[0]["content"]) if revisions else None
        if revisions and (not found or found.group(1) != "0"):
            read = found.group(1) if found else "nothing"
            problems.append(f"{key}: the oldest revision read LSN {read}, not 0")
    return problems


class Http:
    """1 agent's view of the store over the HTTP API."""

    def __init__(self, client, conflict):
        self.client, self.conflict = client, conflict

    def get(self, key: str) -> int:
        fact = self.client.fact_get(key)
        return fact["lsn"] if fact else 0

    def set(self, key: str, text: str, base: int, agent: str) -> int | None:
        try:
            return self.client.fact_put(key, text, agent=agent, if_lsn=base)["lsn"]
        except self.conflict:
            return None

    def history(self, key: str) -> list[dict]:
        revisions, before = [], None
        while True:
            # Client.fact_history takes no `before`, so later pages go by the raw read.
            query = urllib.parse.urlencode({"key": key, "max_bytes": HISTORY_BYTES}
                                           | ({} if before is None else {"before": before}))
            page = self.client._read(f"/v1/facts/history?{query}", (200,))
            revisions += page["revisions"]
            before = page.get("next")
            if before is None:
                if page["truncated"]:
                    raise RuntimeError(f"history of {key} was cut at {HISTORY_BYTES} bytes")
                return revisions


class Mcp:
    """1 `atticdb mcp` child over stdio. Calls run 1 at a time, under `lock`."""

    def __init__(self, argv: list[str], env: dict, cwd: str):
        self.proc = subprocess.Popen(argv, env=env, cwd=cwd, stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        self.lock, self.next_id = threading.Lock(), 0
        info = {"name": "contention", "version": "1"}
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": info})
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def send(self, message: dict) -> None:
        self.proc.stdin.write(json.dumps(message) + "\n")
        self.proc.stdin.flush()

    def rpc(self, method: str, params: dict) -> dict:
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params})
        while True:
            line = self.proc.stdout.readline()
            if not line:
                raise RuntimeError(f"atticdb mcp exited with code {self.proc.wait()}")
            reply = json.loads(line)
            if reply.get("id") == self.next_id and "method" not in reply:
                if "error" in reply:
                    raise RuntimeError(f"{method}: {reply['error']}")
                return reply["result"]

    def call(self, tool: str, arguments: dict) -> dict:
        return self.rpc("tools/call", {"name": tool, "arguments": arguments})

    def get(self, key: str) -> int:
        result = self.call("fact_get", {"key": key})
        if result.get("isError"):
            raise RuntimeError(f"fact_get {key}: {result['content']}")
        fact = result["structuredContent"]["fact"]
        return fact["lsn"] if fact else 0

    def set(self, key: str, text: str, base: int, agent: str) -> int | None:
        result = self.call("fact_set", {"key": key, "content": text})
        if result.get("isError"):
            message = result["content"][0]["text"]
            if message.startswith("conflict:"):
                return None
            raise RuntimeError(f"fact_set {key}: {message}")
        return result["structuredContent"]["lsn"]

    def history(self, key: str) -> list[dict]:
        revisions, before = [], None
        while True:
            args = {"key": key, "max_bytes": HISTORY_BYTES}
            if before is not None:
                args["before"] = before
            result = self.call("fact_history", args)
            if result.get("isError"):
                raise RuntimeError(f"fact_history {key}: {result['content']}")
            page = result["structuredContent"]
            revisions += page["revisions"]
            before = page.get("next")
            if before is None:
                if page["truncated"]:
                    raise RuntimeError(f"history of {key} was cut at {HISTORY_BYTES} bytes")
                return revisions

    def close(self) -> None:
        self.proc.stdin.close()
        try:
            self.proc.wait(5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()


class Tally:
    def __init__(self):
        self.lock = threading.Lock()
        self.commits: dict[str, int] = {}
        self.keys: dict[str, str] = {}
        self.conflicts = self.retries = 0
        self.errors: list[str] = []


def agent(n: int, view, guard: threading.Lock, keys: list[str], rounds: int, seed: int,
          tally: Tally) -> None:
    rng, name = random.Random(seed * 1000 + n), f"a{n}"
    try:
        for r in range(rounds):
            key, tag, attempts = rng.choice(keys), f"{name}/{r}", 0
            while True:
                attempts += 1
                with guard:
                    base = view.get(key)
                    lsn = view.set(key, content(tag, base), base, name)
                if lsn is not None:
                    break
                with tally.lock:
                    tally.conflicts += 1
            with tally.lock:
                tally.commits[tag] = lsn
                tally.keys[tag] = key
                tally.retries += attempts > 1
    except Exception as error:  # noqa: BLE001
        with tally.lock:
            tally.errors.append(f"{name}: {type(error).__name__}: {error}")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument("atticdb")
    ap.add_argument("--path", choices=("http", "mcp"), required=True)
    ap.add_argument("--agents", type=int, default=8)
    ap.add_argument("--keys", type=int, default=4)
    ap.add_argument("--rounds", type=int, default=200)
    ap.add_argument("--seed", type=int, default=1)
    args = ap.parse_args()
    # The server runs from a temp dir, so a relative path would break there.
    args.atticdb = os.path.abspath(args.atticdb)

    from research.locomo_retrieval import run as lr

    atticdb_client = lr.arms.atticdb_client

    keys = [f"contention/k{i}" for i in range(args.keys)]
    tally, children = Tally(), []
    with lr.Store(args.atticdb) as store:
        if args.path == "http":
            url = f"unix://{store.sock}"
            token = lr.Store._token(os.path.join(store.root, "zh", "atticdb.json"))
            views = [Http(atticdb_client.Client(url, token), atticdb_client.Conflict)
                     for _ in range(args.agents)]
            guards = [threading.Lock() for _ in range(args.agents)]
        else:
            env = lr.child_env(os.path.join(store.root, "zh"))
            env["ATTICDB_TOKEN"] = lr.Store._token(os.path.join(store.root, "zh", "atticdb.json"))
            for c in range(CHILDREN):
                argv = [args.atticdb, "mcp", "--url", f"unix://{store.sock}", "--agent", f"mcp{c}",
                        "--session", "contention"]
                children.append(Mcp(argv, env, store.root))
            views = [children[n % CHILDREN] for n in range(args.agents)]
            guards = [child.lock for child in children]
            guards = [guards[n % CHILDREN] for n in range(args.agents)]
        try:
            started = time.monotonic()
            threads = [threading.Thread(target=agent, args=(n, views[n], guards[n], keys,
                                                            args.rounds, args.seed, tally))
                       for n in range(args.agents)]
            for t in threads:
                t.start()
            for t in threads:
                t.join()
            seconds = time.monotonic() - started
            history = []
            for key in keys:
                with guards[0]:
                    history += [{**rev, "key": key} for rev in views[0].history(key)]
        finally:
            for child in children:
                child.close()
    for error in tally.errors:
        print(f"error: {error}", file=sys.stderr)
    lost = lost_updates(history, tally.commits)
    problems = audit(history, tally.keys)
    for problem in problems:
        print(f"audit: {problem}", file=sys.stderr)
    print(f"path={args.path} agents={args.agents} keys={args.keys} rounds={args.rounds} "
          f"commits={len(tally.commits)} conflicts={tally.conflicts} retries={tally.retries} "
          f"lost_updates={lost} revisions={len(history)} seconds={seconds:.1f}")
    if tally.errors or lost or problems:
        return 1
    if tally.conflicts == 0:
        print("no write conflicted, so contention was not tested", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
