"""Unit tests for the team memory eval. No servers, no network."""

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
    assert tm.losses(writes, finals) == {"acked": 3, "lost": 0, "lost_seen": 0, "lost_tags": []}


def test_a_write_built_on_a_stale_read_loses_the_one_it_replaced():
    # a0-0 and a1-0 both read the seed. a1-0 saved last, so nobody built on a0-0.
    writes = [write(REGION, "a0-0", "seed"), write(REGION, "a1-0", "seed"), write(REGION, "a1-1", "a1-0")]
    finals = {REGION: ["a1-1 after a1-0"]}
    assert tm.losses(writes, finals)["lost_tags"] == ["a0-0"]


def test_unacked_writes_are_not_counted():
    writes = [write(REGION, "a0-0", "seed"), write(REGION, "a1-0", "seed", acked=False)]
    assert tm.losses(writes, {REGION: ["a0-0 after seed"]}) == {
        "acked": 1, "lost": 0, "lost_seen": 0, "lost_tags": []}


def test_every_value_left_in_the_store_keeps_its_chain():
    # The reference server can end with 2 observations on 1 entity. Both are still stored.
    writes = [write(REGION, "a0-0", "seed"), write(REGION, "a1-0", "seed")]
    assert tm.losses(writes, {REGION: ["a0-0 after seed", "a1-0 after seed"]})["lost"] == 0


def test_a_lost_write_a_writer_saw_as_a_2nd_value_is_counted_apart():
    writes = [write(REGION, "a0-0", "seed"), write(REGION, "a1-0", "seed"),
              write(REGION, "a2-0", "a1-0", seen=["a0-0"])]
    result = tm.losses(writes, {REGION: ["a2-0 after a1-0"]})
    assert (result["lost"], result["lost_seen"]) == (1, 1)


def test_a_corrupted_markdown_file_drops_a_key_and_its_chain():
    # 2 whole-file writers raced. The shorter write left the longer one's tail behind.
    text = "# Team memory\n- repo/demo/deploy/region: a1-0 after seed\nter a0-0\n"
    parsed = tm.parse_markdown(text, KEYS)
    assert parsed == {"values": {REGION: ["a1-0 after seed"], RUNNER: []}, "bad_lines": 1}
    assert tm.integrity(parsed["values"], parsed["bad_lines"]) == {
        "keys_ok": 1, "bad_lines": 1, "multi_value_keys": 0, "intact": False}
    writes = [write(REGION, "a1-0", "seed"), write(RUNNER, "a0-0", "seed")]
    assert tm.losses(writes, parsed["values"])["lost_tags"] == ["a0-0"]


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


def test_an_unchecked_markdown_write_overwrites_a_newer_file(tmp_path):
    path = tmp_path / "MEMORY.md"
    path.write_text(tm.render_markdown({k: tm.SEED for k in tm.KEYS}))
    a, b = tm.MarkdownFile(str(path)), tm.MarkdownFile(str(path))
    a.read(REGION)
    b.read(RUNNER)
    assert b.write(RUNNER, "a1-0 after seed") == tm.OK
    assert a.write(REGION, "a0-0 after seed") == tm.OK
    assert tm.parse_markdown(path.read_text(), tm.KEYS)["values"][RUNNER] == [tm.SEED]


def test_a_checked_markdown_write_refuses_a_file_changed_since_read(tmp_path):
    path = tmp_path / "MEMORY.md"
    path.write_text(tm.render_markdown({k: tm.SEED for k in tm.KEYS}))
    a, b = tm.MarkdownFile(str(path), checked=True), tm.MarkdownFile(str(path), checked=True)
    a.read(REGION)
    b.read(RUNNER)
    assert b.write(RUNNER, "a1-0 after seed") == tm.OK
    assert a.write(REGION, "a0-0 after seed") == tm.CONFLICT
    assert tm.parse_markdown(path.read_text(), tm.KEYS)["values"][RUNNER] == ["a1-0 after seed"]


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
