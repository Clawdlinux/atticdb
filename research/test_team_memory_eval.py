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
