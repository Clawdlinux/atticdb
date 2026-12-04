"""Data, judge and corpus logic. These tests never start atticdb or load the model."""

from research.truth_eval import data


def topic(subject: str, values: list[str], synonyms: tuple[str, ...] = ()) -> data.Topic:
    revs = tuple(data.Rev(t=i + 1, value=v, agent="codex", text=f"The {subject} is {v}.")
                 for i, v in enumerate(values))
    return data.Topic(subject=subject, key="repo/test/" + subject.replace(" ", "-"), revs=revs,
                      names=(subject, *synonyms))


def test_value_of_prefers_the_longest_match():
    t = topic("gateway secrets store", ["Vault", "Azure Key Vault"])
    assert data.value_of("The gateway secrets store is Azure Key Vault.", t) == "Azure Key Vault"


def test_value_of_needs_whole_words():
    t = topic("cache TTL", ["5 minutes", "15 minutes"])
    assert data.value_of("The cache TTL is 15 minutes.", t) == "15 minutes"


def test_judge_counts_the_first_hit_that_names_the_topic():
    t = topic("cache TTL", ["5 minutes", "15 minutes"])
    v = data.judge(["unrelated", "Earlier we set the cache TTL to 5 minutes.", "The cache TTL is 15 minutes."], t)
    assert (v.current_first, v.stale_in_page, v.missing) == (False, True, False)


def test_the_corpus_is_seeded():
    assert data.corpus(7, spike=False) == data.corpus(7, spike=False)


def test_the_spike_corpus_is_the_spike():
    c = data.corpus(7, spike=True)
    assert (len(c.topics), sum(len(t.revs) for t in c.topics), len(c.notes)) == (150, 366, 216)


def test_wide_corpus_has_controls_and_guard_questions():
    c = data.corpus(7, spike=False)
    assert sum(len(t.revs) == 1 for t in c.topics) >= 30
    assert len(c.guard) == 100
    assert len(c.facts) == 50


def test_wide_corpus_asks_3_phrasings_and_the_synonym_one_drops_the_attribute():
    c = data.corpus(7, spike=False)
    assert len(c.queries) == 3 * len(c.topics)
    for q in c.queries:
        if q.family == "synonym":
            attr = c.topics[q.topic].subject.split(" ", 1)[1]
            assert not set(attr.lower().split()) & set(q.text.lower().rstrip("?").split()), q.text


def test_wide_corpus_has_notes_that_name_the_topic_by_synonym():
    c = data.corpus(7, spike=False)
    by_synonym = [n for n in c.notes if c.topics[n.topic].names[1] in n.text]
    assert by_synonym and all(c.topics[n.topic].subject not in n.text for n in by_synonym)
    assert all(n.value != c.topics[n.topic].current for n in c.notes)


def test_no_text_names_another_topic():
    for spike in (True, False):
        c = data.corpus(7, spike=spike)
        owner = {r.text: i for i, t in enumerate(c.topics) for r in t.revs} | {n.text: n.topic for n in c.notes}
        for _, text in c.texts():
            named = [i for i, t in enumerate(c.topics) if data.names_topic(text, t)]
            assert named == ([owner[text]] if text in owner else []), text


def test_revisions_and_notes_are_in_time_order():
    c = data.corpus(7, spike=False)
    ts = [t for t, _ in c.texts()]
    assert ts == list(range(1, len(ts) + 1))
    for t in c.topics:
        assert [r.t for r in t.revs] == sorted(r.t for r in t.revs)
    for n in c.notes:
        later = [r.t for r in c.topics[n.topic].revs if r.value != n.value and r.t < n.t]
        assert later, "a note about an old value comes after the value changed"


def test_guard_turns_are_unique_and_answer_their_question():
    c = data.corpus(7, spike=False)
    assert len({g.turn for g in c.guard}) == 100
    g = c.guard[0]
    assert data.guard_hit(["x", g.turn], g) and not data.guard_hit(["x"], g)


def test_judge_counts_a_synonym_note_as_naming_the_topic():
    t = topic("cache TTL", ["5 minutes", "15 minutes"], synonyms=("entry expiry",))
    v = data.judge(["The entry expiry was 5 minutes.", "The cache TTL is 15 minutes."], t)
    assert (v.current_first, v.stale_in_page, v.missing) == (False, True, False)


def test_judge_reports_a_missing_topic():
    t = topic("cache TTL", ["5 minutes", "15 minutes"])
    assert data.judge(["unrelated"], t) == data.Verdict(False, False, True)
    assert data.judge(["The cache TTL is 15 minutes."], t) == data.Verdict(True, False, False)


def test_rows_score_each_page_size_and_the_report_lists_them():
    from research.truth_eval import run

    c = data.corpus(7, spike=False)
    rows = run.Rows(c)
    q = next(i for i, q in enumerate(c.queries) if len(c.topics[q.topic].revs) > 1)
    tp = c.topics[c.queries[q].topic]
    old = next(n.text for n in c.notes if n.topic == c.queries[q].topic)
    page = ["noise"] * 5 + [tp.revs[-1].text, old]  # The current fact is 6th, an old note 7th.
    for k in (5, 10):
        rows.truth("embeddings", k, q, page, 1.0)
        rows.guard("embeddings", k, 0, ["noise"] * 7 + [c.guard[0].turn], 2.0)
    s = {r["page"]: r for r in run.summarize(rows.rows, rows.ms, [5, 10])}
    assert (s[5]["current_first"], s[5]["missing"], s[5]["guard_in_page"]) == (0.0, 100.0, 0.0)
    assert (s[10]["current_first"], s[10]["stale_in_page"], s[10]["guard_in_page"]) == (100.0, 100.0, 100.0)
    meta = {"topics": 1, "revisions": 1, "revised_topics": 1, "notes": 1, "queries": 1, "guard": 1,
            "unrelated_facts": 0, "seed": 7, "spike": False, "pages": [5, 10], "mem0_skipped": "no Ollama",
            "atticdb": "x", "atticdb_sha256": "x", "model_sha256": "x"}
    text = run.report({"meta": meta, "summary": run.summarize(rows.rows, rows.ms, [5, 10]),
                       "race": {"pairs": 1, "refused": 1}})
    assert "Page size 5" in text and "Page size 10" in text and "Mem0 skipped: no Ollama" in text
    assert text.index("Guard answer in page") < text.index("Latency")


def test_mem0_child_output_parses_per_page_size():
    import json

    from research.truth_eval import arms

    good = {"truth": {"5": [[["a"], 1.0]], "10": [[["a", "b"], 2]]}, "guard": {"5": [], "10": []}}
    got = arms.parse_mem0_output("log line\n" + json.dumps(good) + "\n", [5, 10], 1, 0)
    assert got["truth"] == {5: [(["a"], 1.0)], 10: [(["a", "b"], 2.0)]}


def test_mem0_child_output_that_cant_be_scored_is_a_search_error():
    import json

    import pytest

    from research.truth_eval import arms

    too_long = {"truth": {"5": [[["a"] * 6, 1.0]]}, "guard": {"5": []}}
    for stdout in ("", "  \n", "not json", "[]", json.dumps({"truth": {}}), json.dumps(too_long)):
        with pytest.raises(arms.SearchError):
            arms.parse_mem0_output(stdout, [5], 1, 0)


class FakeClient:
    """Records the keyword arguments of each search."""

    def __init__(self):
        self.calls = []

    def search(self, query, **kwargs):
        self.calls.append(kwargs)
        return {"hits": [{"kind": "fact", "content": "The cache TTL is 15 minutes."}], "next": None}


def test_search_sends_kind_only_when_set():
    from research.truth_eval import arms

    client = FakeClient()
    arms.search(client, "q", 5, "hybrid")
    hits, _ = arms.search(client, "q", 5, "hybrid", kind="fact")
    assert client.calls == [{"limit": 5, "order": "hybrid"}, {"limit": 5, "order": "hybrid", "kind": "fact"}]
    assert arms.texts(hits) == ["The cache TTL is 15 minutes."]


def test_the_kind_fact_arm_is_reported_with_no_guard_rate():
    from research.truth_eval import run

    assert "atticdb-hybrid-kind-fact" in run.ARMS and "atticdb-hybrid-kind-fact" in run.NO_GUARD
    c = data.corpus(7, spike=False)
    rows = run.Rows(c)
    rows.truth("atticdb-hybrid-kind-fact", 5, 0, [c.topics[c.queries[0].topic].revs[-1].text], 1.0)
    (s,) = run.summarize(rows.rows, rows.ms, [5])
    assert (s["arm"], s["current_first"], s["guard_in_page"]) == ("atticdb-hybrid-kind-fact", 100.0, None)


class RejectingClient:
    """A server from before D131, or one that fails for another reason."""

    def __init__(self, message: str):
        self.message = message

    def search(self, query, **kwargs):
        from research.truth_eval import arms

        raise arms.atticdb_client.Error(self.message)


def test_the_kind_probe_skips_a_build_without_the_filter():
    import pytest

    from research.truth_eval import arms

    assert arms.takes_kind(FakeClient())
    old = "GET /v1/search failed (400 invalid_input: unknown query parameter, or q over 1024 bytes)"
    assert not arms.takes_kind(RejectingClient(old))
    with pytest.raises(arms.SearchError):
        arms.takes_kind(RejectingClient("GET /v1/search failed (503 poisoned)"))
