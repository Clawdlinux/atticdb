"""Tests for the pure parts of bench/contention.py. Run: python3 -m pytest -q bench/test_contention.py"""

import os
import sys

sys.path.insert(0, os.path.dirname(__file__))

import contention  # noqa: E402


def rev(key, lsn, tag, base):
    return {"key": key, "lsn": lsn, "content": contention.content(tag, base)}


def test_lost_updates_is_zero_when_every_commit_is_in_history():
    history = [rev("k0", 3, "a/0", 0), rev("k0", 5, "b/0", 3), rev("k1", 4, "a/1", 0)]
    commits = {"a/0": 3, "b/0": 5, "a/1": 4}
    assert contention.lost_updates(history, commits) == 0


def test_lost_updates_counts_a_commit_missing_from_history():
    history = [rev("k0", 3, "a/0", 0)]
    assert contention.lost_updates(history, {"a/0": 3, "b/0": 5}) == 1
    # A revision at the commit's LSN with other content is not that commit.
    assert contention.lost_updates([rev("k0", 3, "x/9", 0)], {"a/0": 3}) == 1


def test_lost_updates_counts_a_write_that_did_not_see_the_one_before():
    # b/0 read k0 at LSN 3, but a/1 landed at 4 first. b/0 overwrote it unseen.
    history = [rev("k0", 3, "a/0", 0), rev("k0", 4, "a/1", 3), rev("k0", 6, "b/0", 3)]
    commits = {"a/0": 3, "a/1": 4, "b/0": 6}
    assert contention.lost_updates(history, commits) == 1


def test_audit_passes_a_full_history_that_starts_from_no_value():
    history = [rev("k0", 3, "a/0", 0), rev("k0", 5, "b/0", 3), rev("k1", 4, "a/1", 0)]
    assert contention.audit(history, {"a/0": "k0", "b/0": "k0", "a/1": "k1"}) == []


def test_audit_reports_a_count_mismatch_and_a_first_write_that_read_a_value():
    history = [rev("k0", 3, "a/0", 2), rev("k0", 5, "b/0", 3), rev("k0", 7, "x/0", 5)]
    problems = contention.audit(history, {"a/0": "k0", "b/0": "k0"})
    assert problems == ["k0: 3 revisions for 2 commits", "k0: the oldest revision read LSN 2, not 0"]
