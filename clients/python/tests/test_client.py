import json
import os
import socket
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest
from helpers import TOKEN, replies, send_without_reading, trickle, turns, wait_for
from atticdb_client import Client, Conflict, Error, NotCommitted, OutcomeUnknown


def contents(client, session):
    return [turn["content"] for turn in client.window("a", session, last=100)["turns"]]


@pytest.mark.parametrize("listener", ["http", "unix"])
def test_append_retry_and_window(server, listener, monkeypatch):
    monkeypatch.setenv("HTTP_PROXY", "http://127.0.0.1:1")
    monkeypatch.setenv("NO_PROXY", "")
    client = Client(server.url[listener], TOKEN)
    health = client.health()
    assert {"status": health["status"], "instance": health["instance"]} == {
        "status": "ok",
        "instance": server.instance,
    }
    assert isinstance(health["version"], str) and health["version"]
    batch = turns("one", "two" * 10, "three" * 10)
    first = client.append("a", "s", batch, idem_key="k1")
    assert first["outcome"] == "committed" and first["deduplicated"] is False
    assert first["receipt_missing"] is False and len(first["seqs"]) == 3
    again = client.append("a", "s", batch, idem_key="k1")
    assert again["deduplicated"] is True
    assert [again[k] for k in ("txn", "seqs")] == [first[k] for k in ("txn", "seqs")]
    with pytest.raises(NotCommitted, match="idempotency_conflict") as conflict:
        client.append("a", "s", turns("changed"), idem_key="k1")
    assert TOKEN not in str(conflict.value) and TOKEN not in repr(client)

    window = client.window("a", "s", last=10)
    assert [t["seq"] for t in window["turns"]] == first["seqs"] and not window["truncated"]
    for max_bytes, expect, truncated in [
        (1 << 20, ["one", "two" * 10, "three" * 10], False),
        (80, ["two" * 10, "three" * 10], True),
    ]:
        window = client.window("a", "s", last=10, max_bytes=max_bytes)
        assert [t["content"] for t in window["turns"]] == expect, max_bytes
        assert window["truncated"] is truncated, max_bytes
    # Only None makes a key. An empty one reaches the server, which refuses it.
    with pytest.raises(NotCommitted, match="idem_key must be 1 to 128 bytes"):
        client.append("a", "empty-key", turns("x"), idem_key="")
    assert contents(client, "empty-key") == []
    with pytest.raises(NotCommitted) as invalid:
        client.append("a", "s", turns("\ud800"), idem_key="invalid")
    assert invalid.value.idem_key == "invalid"
    with pytest.raises(Error, match="max_bytes"):
        client.window("a", "s", last=10, max_bytes=10)
    since = client.window("a", "s", since_seq=first["seqs"][1], limit=1)
    assert [t["seq"] for t in since["turns"]] == first["seqs"][1:2] and since["next"] == 3
    page = client.window("a", "s", since_seq=1, max_bytes=50)
    assert page["truncated"] and page["next"] == 3
    tail = client.window("a", "s", since_seq=page["next"])
    assert [t["seq"] for t in tail["turns"]] == [3] and tail["next"] is None
    Client("https://example.org", TOKEN)
    with pytest.raises(ValueError, match="path"):
        Client("https://example.org/v1", TOKEN)
    for url in ("http://10.0.0.1:80", "http://127.0.0.1.evil:1"):
        with pytest.raises(ValueError, match="cleartext"):
            Client(url, TOKEN)
    # vsock CIDs and ports are 32 bits, past TCP's 65535.
    for url in ("vsock://2:4294967296", "vsock://x:1", "vsock://2"):
        with pytest.raises(ValueError, match="each 0 to 2"):
            Client(url, TOKEN)
    if hasattr(socket, "AF_VSOCK"):
        Client("vsock://4294967295:4294967295", TOKEN)

    # JSON escapes each NUL to 6 bytes, so a 2 MiB window is a 12 MiB response.
    nul = "\0" * (1 << 20)
    for _ in range(2):
        client.append("a", "nul", turns(nul))
    window = client.window("a", "nul", last=2, max_bytes=2 << 20)
    assert [turn["content"] for turn in window["turns"]] == [nul, nul]
    client.append("a", "big", turns("x" * (1500 << 10)))
    with pytest.raises(Error, match="max_bytes"):
        client.window("a", "big", since_seq=1)
    # The 2 s reserve holds for the first attempt too: nothing is sent.
    with pytest.raises(NotCommitted, match="less than 2 s left"):
        Client(server.url[listener], TOKEN, retry_deadline=1).append("a", "late", turns("x"))
    assert contents(client, "late") == []

    page = client.export(max_bytes=65536)
    assert page["next"] and page["chunks"]
    more = client.export(after=page["next"], max_bytes=65536)
    assert more["at"] == page["at"] and more["chunks"][0]["offset"] == page["next"]["offset"] > 0


@pytest.mark.parametrize("listener", ["http", "unix"])
def test_fact_retry_conflict_and_list(server, listener):
    # Client wiring only. The HTTP tests cover history shapes and paging.
    client = Client(server.url[listener], TOKEN)
    key = "repo/a b+\u00e9"
    put = lambda: client.fact_put(key, "one", meta={"k": 1}, agent="py", idem_key="p1")
    first, again = put(), put()
    assert first["deduplicated"] is False and again["deduplicated"] is True
    assert first["receipt_missing"] is False and again["receipt_missing"] is False
    assert [again[k] for k in ("txn", "lsn")] == [first[k] for k in ("txn", "lsn")]
    with pytest.raises(Conflict, match=r"\(409 conflict\)"):
        client.fact_put(key, "two", if_lsn=first["lsn"] - 1)
    fact = client.fact_get(key)
    assert [fact[k] for k in ("key", "content", "meta", "agent")] == [key, "one", {"k": 1}, "py"]
    client.fact_delete(key, if_lsn=first["lsn"])
    assert client.fact_get(key) is None and client.fact_history(key)["revisions"][0]["deleted"]
    assert client.fact_list("repo/", limit=1) == {"facts": [], "next": None}


@pytest.mark.parametrize("listener", ["http", "unix"])
def test_search_pages_newest_first(server, listener):
    # Client wiring only. The HTTP tests cover matching and visit caps.
    client = Client(server.url[listener], TOKEN)
    client.append("a", "s", turns("alpha one", "beta two", "alpha three \u00e9"))
    client.fact_put("note/x", "alpha fact")
    hits = client.search("alpha")["hits"]
    assert [(h["kind"], h["content"]) for h in hits] == [
        ("fact", "alpha fact"), ("turn", "alpha three \u00e9"), ("turn", "alpha one")]
    assert [h["session"] for h in hits[1:]] == ["s", "s"]
    # Spaces and non-ASCII reach the server encoded: every word must match.
    assert [h["content"] for h in client.search("three \u00e9")["hits"]] == ["alpha three \u00e9"]
    first = client.search("alpha", limit=1)
    assert [h["content"] for h in first["hits"]] == ["alpha fact"] and first["next"]
    second = client.search("alpha", limit=1, before=first["next"])
    assert [h["content"] for h in second["hits"]] == ["alpha three \u00e9"]
    # The first hit always fits. The page stops before going over max_bytes.
    small = client.search("alpha", max_bytes=1)
    assert len(small["hits"]) == 1 and small["next"]
    assert [h["kind"] for h in client.search("alpha", kind="turn")["hits"]] == ["turn", "turn"]
    with pytest.raises(Error, match="GET /v1/search failed"):
        client.search(" ")


def test_escaped_fact_page_fits_the_response_cap(server):
    # Keys count toward max_bytes, so a page of escaped NULs fits MAX_RESPONSE.
    client, nul = Client(server.url["unix"], TOKEN), "\0"
    for i in range(200):
        client.fact_put(f"n/{nul * 1018}{i:04}", nul * 41_900, idem_key=f"n{i}")
    page = client.fact_list("n/", limit=200, max_bytes=8 << 20)
    assert len(page["facts"]) == 195 and page["next"] == f"n/{nul * 1018}0194"

def test_retry_survives_server_restart(server):
    # The turn is durable but the reply is never read when the server dies.
    client = Client(server.url["unix"], TOKEN)
    body = {"agent": "a", "session": "s", "idem_key": "fixed", "turns": turns("once")}
    with send_without_reading(server.socket, body):
        wait_for(lambda: contents(client, "s") == ["once"], "the turn in the window")
        server.kill()
    # Every connect fails, so nothing was sent: not_committed, and nothing appears later.
    with pytest.raises(NotCommitted, match="connect failed"):
        Client(server.url["unix"], TOKEN, retry_deadline=2.5).append("a", "s", turns("never"))

    with ThreadPoolExecutor(1) as pool:
        call = pool.submit(client.append, "a", "s", turns("once"), "fixed")
        server.start()
        receipt = call.result()
    assert receipt["deduplicated"] is True and len(receipt["seqs"]) == 1
    assert contents(client, "s") == ["once"]


CASES = json.loads((Path(__file__).resolve().parents[2] / "replies.json").read_text())


@pytest.mark.parametrize("case", CASES, ids=lambda case: case["name"])
def test_http_replies(case):
    rows = case["replies"]
    with replies(rows) as (url, calls):
        client = Client(url, TOKEN, retry_deadline=4)
        if "error" in case:
            with pytest.raises(Error) as caught:
                client.append("a", "s", turns("hello"))
            assert type(caught.value).__name__ == case["error"]
            assert case.get("message", "") in str(caught.value)
            assert caught.value.idem_key == json.loads(calls[0][1])["idem_key"]
        elif case.get("read"):
            assert client.search("hello") == rows[-1]["body"]
        else:
            assert client.append("a", "s", turns("hello"))["seqs"] == [1]
        assert len(calls) == len(rows)
        assert all(body == calls[0][1] for _, body in calls)
        if len(rows) > 1:
            assert calls[1][0] - calls[0][0] >= rows[0].get("retry_after", 0)


WRITES = {
    "append": ("/v1/append", lambda client, **kw: client.append("a", "s", turns("maybe"), **kw)),
    # A conditional put: after an unclear attempt it never reports Conflict either.
    "fact_put": ("/v1/facts/put", lambda c, **kw: c.fact_put("k", "maybe", if_lsn=0, **kw)),
}


@pytest.mark.parametrize("write", WRITES)
@pytest.mark.parametrize("restart", [True, False], ids=["restart after 1 s", "no restart"])
def test_unknown_outcome_never_downgrades(server, restart, write):
    # The first answer is unknown, retries get not_committed from the poisoned server.
    client = Client(server.url["unix"], TOKEN, retry_deadline=30 if restart else 3)
    route, call_write = WRITES[write]
    open(os.path.join(server.data, "FAULT-SYNC-ONCE"), "w").close()
    with ThreadPoolExecutor(1) as pool:
        call = pool.submit(call_write, client)
        wait_for(lambda: f"POST {route} 503" in server.log(), "a not_committed retry")
        assert f"POST {route} 500" in server.log(), "first answer unknown"
        if restart:
            time.sleep(1)
            server.kill()
            server.start()
            receipt = call.result()
        else:
            with pytest.raises(OutcomeUnknown, match="unknown: the write may be saved") as e:
                call.result()
            assert len(e.value.idem_key) == 32 and TOKEN not in str(e.value)
            # Resuming keeps the uncertainty: the poisoned server's not_committed cannot
            # clear it. After a restart the same key settles it, from any client.
            with pytest.raises(OutcomeUnknown):
                call_write(client, resume=e.value)
            server.kill()
            server.start()
            receipt = call_write(Client(server.url["unix"], TOKEN), resume=e.value)
    assert receipt["outcome"] == "committed" and receipt["deduplicated"] is True
    if write == "append":
        assert contents(client, "s") == ["maybe"]
    else:
        assert client.fact_get("k")["content"] == "maybe"


def test_deadline_bounds_a_slow_response(server):
    # The reply trickles in for 10 s. The call gives up at its deadline with unknown.
    path = os.path.join(server.dir, "slow")
    with trickle(path, 10):
        started = time.monotonic()
        with pytest.raises(OutcomeUnknown, match="unknown: the write may be saved"):
            Client(f"unix://{path}", TOKEN, retry_deadline=2.5).append("a", "s", turns("x"))
        assert time.monotonic() - started < 4


def test_connect_budget_spans_every_address(monkeypatch):
    # localhost resolves to two loopback addresses that never answer. Together they get
    # one connect budget: the deadline minus the 2 s reserve, 0.5 s here.
    waits = []

    class Blackhole:
        def __init__(self, *args):
            self.timeout = None

        def settimeout(self, timeout):
            self.timeout = timeout

        def connect(self, address):
            waits.append(self.timeout)
            time.sleep(self.timeout)
            raise TimeoutError("timed out")

        def close(self):
            pass

    addresses = [(socket.AF_INET, socket.SOCK_STREAM, 6, "", (f"127.0.0.{i}", 1)) for i in (2, 3)]
    monkeypatch.setattr(socket, "getaddrinfo", lambda *args, **kwargs: addresses)
    monkeypatch.setattr(socket, "socket", Blackhole)
    client = Client("http://localhost:1", TOKEN, retry_deadline=2.5)
    started = time.monotonic()
    with pytest.raises(NotCommitted, match="connect failed"):
        client.append("a", "s", turns("x"))
    assert time.monotonic() - started < 0.8 and sum(waits) <= 0.5, waits
    # One resolved address off loopback refuses the name before any connect.
    addresses[1] = (socket.AF_INET, socket.SOCK_STREAM, 6, "", ("10.0.0.1", 1))
    waits.clear()
    with pytest.raises(NotCommitted, match="10.0.0.1 is not loopback"):
        client.append("a", "s", turns("x"))
    assert waits == []
