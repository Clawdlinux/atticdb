"""Unit tests for the team memory eval. No servers, no network."""

import os
import threading
import time
from types import SimpleNamespace

import pytest

from research import team_memory_eval as tm

KEYS = ["repo/demo/deploy/region", "repo/demo/build/runner"]
REGION, RUNNER = KEYS


def write(key, tag, after, acked=True, seen=()):
    return {"key": key, "tag": tag, "after": after, "acked": acked, "seen": list(seen)}


def test_value_round_trips_and_rejects_garbage():
    assert tm.value("a3-7", "a1-2") == "a3-7 after a1-2"
    assert tm.parse_value("a3-7 after a1-2") == ("a3-7", "a1-2")
    assert tm.parse_value("seed") == ("seed", None)
    assert tm.parse_value("a3-7 after a1-") is None
    assert tm.parse_value("ter a1-2") is None


def test_a_chain_back_to_the_seed_loses_nothing():
    writes = [write(REGION, "a0-0", "seed"), write(REGION, "a1-0", "a0-0"), write(RUNNER, "a0-1", "seed")]
    finals = {REGION: ["a1-0 after a0-0"], RUNNER: ["a0-1 after seed"]}
    assert tm.losses(writes, finals) == {"acked": 3, "lost": 0, "silent": 0, "lost_seen": 0}


def test_a_write_built_on_a_stale_read_loses_the_one_it_replaced():
    # a0-0 and a1-0 both read the seed. a1-0 saved last, so nobody built on a0-0.
    writes = [write(REGION, "a0-0", "seed"), write(REGION, "a1-0", "seed"), write(REGION, "a1-1", "a1-0")]
    finals = {REGION: ["a1-1 after a1-0"]}
    assert [w["tag"] for w in tm.lost_writes(writes, finals)] == ["a0-0"]
    # Nobody read a0-0, so its loss was silent.
    assert tm.losses(writes, finals) == {"acked": 3, "lost": 1, "silent": 1, "lost_seen": 0}


def test_unacked_writes_are_not_counted():
    writes = [write(REGION, "a0-0", "seed"), write(REGION, "a1-0", "seed", acked=False)]
    assert tm.losses(writes, {REGION: ["a0-0 after seed"]}) == {
        "acked": 1, "lost": 0, "silent": 0, "lost_seen": 0}


def test_every_value_left_in_the_store_keeps_its_chain():
    # The reference server can end with 2 observations on 1 entity. Both are still stored.
    writes = [write(REGION, "a0-0", "seed"), write(REGION, "a1-0", "seed")]
    assert tm.losses(writes, {REGION: ["a0-0 after seed", "a1-0 after seed"]})["lost"] == 0


def test_a_lost_write_a_writer_saw_and_discarded_is_not_silent():
    # a2-0 read a0-0 and a1-0 as 2 values, built on a1-0 and deleted both.
    writes = [write(REGION, "a0-0", "seed"), write(REGION, "a1-0", "seed"),
              write(REGION, "a2-0", "a1-0", seen=["a0-0"])]
    assert tm.losses(writes, {REGION: ["a2-0 after a1-0"]}) == {
        "acked": 3, "lost": 1, "silent": 0, "lost_seen": 1}


def test_a_write_outside_the_final_history_is_lost_even_if_built_on():
    # A after seed, B after A, final C after seed. A and B are both outside C's history.
    # B's writer read A, so only B was silently lost.
    writes = [write(REGION, "a0-0", "seed"), write(REGION, "a1-0", "a0-0"), write(REGION, "a2-0", "seed")]
    assert [w["tag"] for w in tm.lost_writes(writes, {REGION: ["a2-0 after seed"]})] == ["a0-0", "a1-0"]
    assert tm.losses(writes, {REGION: ["a2-0 after seed"]}) == {
        "acked": 3, "lost": 2, "silent": 1, "lost_seen": 1}


def test_silent_and_seen_losses_add_up():
    writes = [write(REGION, "a0-0", "seed"), write(REGION, "a1-0", "seed"), write(REGION, "a3-0", "seed"),
              write(REGION, "a2-0", "a1-0", seen=["a0-0"])]
    result = tm.losses(writes, {REGION: ["a2-0 after a1-0"]})
    assert (result["lost"], result["silent"], result["lost_seen"]) == (2, 1, 1)


def test_compact_write_records_recompute_the_same_losses():
    writes = [{**write(REGION, "a0-0", "seed"), "conflicts": 0},
              {**write(RUNNER, "a1-0", "seed", acked=False), "conflicts": 2},
              {**write(REGION, "a2-0", "a0-0", seen=["a1-1"]), "conflicts": 1}]
    records = tm.compact(writes)
    assert records == [[0, "a0-0", "seed", 1, 0], [1, "a1-0", "seed", 0, 2], [0, "a2-0", "a0-0", 1, 1, ["a1-1"]]]
    assert tm.expand(records) == writes


def test_a_corrupted_markdown_file_drops_a_key_and_its_chain():
    # 2 whole-file writers raced. The shorter write left the longer one's tail behind.
    text = "# Team memory\n- repo/demo/deploy/region: a1-0 after seed\nter a0-0\n"
    parsed = tm.parse_markdown(text, KEYS)
    assert parsed == {"values": {REGION: ["a1-0 after seed"], RUNNER: []}, "bad_lines": 1}
    assert tm.integrity(parsed["values"], parsed["bad_lines"]) == {
        "keys_ok": 1, "bad_lines": 1, "multi_value_keys": 0, "intact": False}
    writes = [write(REGION, "a1-0", "seed"), write(RUNNER, "a0-0", "seed")]
    assert [w["tag"] for w in tm.lost_writes(writes, parsed["values"])] == ["a0-0"]


def test_a_garbled_value_line_is_a_bad_line():
    text = tm.render_markdown({REGION: "a1-0 after seed", RUNNER: "seed"}).replace("a1-0 after", "a1-0 aft")
    parsed = tm.parse_markdown(text, KEYS)
    assert parsed == {"values": {REGION: [], RUNNER: ["seed"]}, "bad_lines": 1}


def test_a_clean_markdown_file_round_trips():
    text = tm.render_markdown({REGION: "a1-0 after seed", RUNNER: "seed"})
    parsed = tm.parse_markdown(text, KEYS)
    assert tm.integrity(parsed["values"], parsed["bad_lines"])["intact"] is True


def test_spread_is_median_and_range():
    assert tm.spread([3, 1, 2, 10, 0]) == {"median": 2, "min": 0, "max": 10}


def test_think_takes_a_fixed_time_or_a_range_in_ms():
    assert tm.parse_think("20") == (0.02, 0.02)
    assert tm.parse_think("10-30") == (0.01, 0.03)
    assert tm.schedule((0.02, 0.02)) == "lockstep"
    assert tm.schedule((0.01, 0.03)) == "jittered"


class Refuses:
    """A fake backend that refuses each key's 1st write."""

    def __init__(self):
        self.values, self.refused, self.reads = {k: tm.SEED for k in tm.KEYS}, set(), 0

    def read(self, key):
        self.reads += 1
        return [self.values[key]]

    def write(self, key, text):
        if key not in self.refused:
            self.refused.add(key)
            return tm.CONFLICT
        self.values[key] = text
        return tm.OK


def test_a_refused_write_reads_again_and_is_counted():
    client = Refuses()
    result = tm.agent(0, client, 3, (0, 0), seed=1, start_at=0)
    refusals = len(client.refused)
    assert sum(w["conflicts"] for w in result["writes"]) == refusals
    assert all(w["acked"] for w in result["writes"])
    assert client.reads == 3 + refusals


def test_jitter_does_not_change_which_keys_an_agent_picks():
    def keys(think):
        return [w["key"] for w in tm.agent(3, Refuses(), 8, think, seed=5, start_at=0)["writes"]]

    assert keys((0, 0)) == keys((0, 0.002))


def fresh_memory(tmp_path):
    path = tmp_path / "MEMORY.md"
    path.write_text(tm.render_markdown({k: tm.SEED for k in tm.KEYS}))
    return path


def values(path):
    return tm.parse_markdown(path.read_text(), tm.KEYS)["values"]


def test_a_rewrite_from_an_earlier_read_undoes_another_key(tmp_path):
    path = fresh_memory(tmp_path)
    a, b = tm.MarkdownFile(str(path)), tm.MarkdownFile(str(path))
    a.read(REGION)
    b.read(RUNNER)
    assert b.write(RUNNER, "a1-0 after seed") == tm.OK
    assert a.write(REGION, "a0-0 after seed") == tm.OK
    assert values(path)[RUNNER] == [tm.SEED]


def test_an_edit_rereads_the_file_and_keeps_another_key(tmp_path):
    path = fresh_memory(tmp_path)
    a, b = tm.MarkdownFile(str(path), edit=True), tm.MarkdownFile(str(path), edit=True)
    a.read(REGION)
    b.read(RUNNER)
    assert b.write(RUNNER, "a1-0 after seed") == tm.OK
    assert a.write(REGION, "a0-0 after seed") == tm.OK
    assert (values(path)[REGION], values(path)[RUNNER]) == (["a0-0 after seed"], ["a1-0 after seed"])


def test_an_edit_fails_when_the_line_it_read_is_gone(tmp_path):
    path = fresh_memory(tmp_path)
    a, b = tm.MarkdownFile(str(path), edit=True), tm.MarkdownFile(str(path), edit=True)
    a.read(REGION)
    b.read(REGION)
    assert b.write(REGION, "a1-0 after seed") == tm.OK
    assert a.write(REGION, "a0-0 after seed") == tm.CONFLICT
    assert values(path)[REGION] == ["a1-0 after seed"]


def test_sqlite_upsert_overwrites_and_compare_and_set_refuses(tmp_path):
    for client, outcome, final in ((tm.SqliteUpsert, tm.OK, "a0-0 after seed"),
                                   (tm.SqliteCas, tm.CONFLICT, "a1-0 after seed")):
        path = tmp_path / f"{client.__name__}.db"
        tm.create_sqlite(path)
        a, b = client(str(path)), client(str(path))
        assert a.read(REGION) == b.read(REGION) == [tm.SEED]
        assert b.write(REGION, "a1-0 after seed") == tm.OK
        assert a.write(REGION, "a0-0 after seed") == outcome
        assert a.read(REGION) == [final]


class Moves(Refuses):
    """Refuses each key's 1st write, after another writer changed the key."""

    def write(self, key, text):
        if key not in self.refused:
            self.values[key] = "a9-0 after seed"
        return super().write(key, text)


def test_every_value_read_on_any_try_is_recorded():
    [first] = tm.agent(0, Moves(), 1, (0, 0), seed=1, start_at=0)["writes"]
    assert (first["after"], first["seen"], first["conflicts"]) == ("a9-0", ["seed"], 1)


class FakeMcp:
    def __init__(self, reply):
        self.reply = reply

    def call(self, tool, args):
        return self.reply


def reference(reply):
    client = tm.Reference.__new__(tm.Reference)
    client.mcp, client.values = FakeMcp(reply), [tm.SEED]
    return client


def test_a_reference_read_error_raises_instead_of_reading_empty():
    with pytest.raises(RuntimeError, match="open_nodes"):
        reference({"isError": True, "content": [{"type": "text", "text": "boom"}]}).read(REGION)


def test_a_backend_write_error_is_counted():
    client = reference({"isError": True, "content": [{"type": "text", "text": "boom"}]})
    client.read = lambda key: [tm.SEED]
    result = tm.agent(0, client, 1, (0, 0), seed=1, start_at=0)
    assert (result["error_count"], result["writes"][0]["acked"]) == (1, False)


def test_unknown_arms_are_rejected_before_anything_runs(capsys):
    with pytest.raises(SystemExit) as exit:
        tm.main(["--atticdb", "/nonexistent/atticdb", "--arms", "sqlite-cas,nope"])
    assert exit.value.code == 2
    assert "unknown arm: nope" in capsys.readouterr().err


def test_more_than_1_think_time_per_schedule_is_rejected(capsys):
    for thinks in ("10,20", "10-30,5-15"):
        with pytest.raises(SystemExit) as exit:
            tm.main(["--atticdb", "/nonexistent/atticdb", "--think-ms", thinks])
        assert exit.value.code == 2
        assert "at most 1 fixed think time and 1 range" in capsys.readouterr().err


def stall(arm, path, n, *args):
    """A process agent that never finishes. Runs in a spawned child, so it lives at module level."""
    with open(os.path.join(path, f"{n}.pid"), "w") as f:
        f.write(str(os.getpid()))
    time.sleep(600)


def test_a_stalled_process_agent_is_killed_at_the_bound(tmp_path):
    started = time.monotonic()
    with pytest.raises(TimeoutError):
        tm.in_processes("markdown-edit", tmp_path, 2, 1, (0, 0), 1, worker=stall, timeout=5)
    assert time.monotonic() - started < 15
    pids = [int(p.read_text()) for p in tmp_path.glob("*.pid")]
    assert len(pids) == 2
    for pid in pids:
        with pytest.raises(ProcessLookupError):
            os.kill(pid, 0)


class Stalls:
    """A threaded agent's client whose reads block until its backend child is killed."""

    def __init__(self):
        self.killed = threading.Event()
        self.mcp = SimpleNamespace(proc=SimpleNamespace(kill=self.killed.set))

    def read(self, key):
        self.killed.wait(60)
        raise RuntimeError("the backend child exited")


def test_a_stalled_thread_agent_has_its_backend_killed_at_the_bound():
    clients = [Stalls(), Stalls()]
    started = time.monotonic()
    with pytest.raises(TimeoutError):
        tm.in_threads(clients, 1, (0, 0), 1, timeout=1)
    assert time.monotonic() - started < 10
    assert all(c.killed.is_set() for c in clients)
