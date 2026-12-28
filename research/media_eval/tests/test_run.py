import json

import pytest

from research.media_eval import run
from research.media_eval.questions import IMAGES, Question


def ev(t, **data):
    return json.dumps({"type": t, "data": data})


def usage(i, o):
    return ev("session.usage_record", usage={"inputTokens": i, "outputTokens": o})


def test_content_tokens_from_the_call_after_1_view():
    lines = [usage(14872, 27), ev("tool.execution_start", toolName="view", arguments={"path": "/w/chart.png"}),
             usage(15375, 14), ev("assistant.message", toolRequests=[], content="1. eu-west"),
             ev("session.shutdown", accountingSnapshot={"totalPremiumRequestCost": 1.0})]
    s = run.parse_events(lines)
    assert s.viewed == ["/w/chart.png"] and s.reply == "1. eu-west" and s.premium == 1.0
    assert run.content_tokens(s) == 476


@pytest.mark.parametrize("lines", [
    [usage(100, 5), usage(200, 5)],  # no view
    [usage(100, 5), ev("tool.execution_start", toolName="view", arguments={"path": "a"}),
     ev("tool.execution_start", toolName="view", arguments={"path": "b"}), usage(300, 5)],  # 2 views
    [usage(100, 5)],  # 1 call
])
def test_content_tokens_is_none_unless_exactly_1_view_then_a_call(lines):
    assert run.content_tokens(run.parse_events(lines)) is None


@pytest.mark.parametrize("tool,other", [("view", "shell"), ("shell", "view")])
def test_content_tokens_is_empty_when_first_turn_also_ran_another_tool(tool, other):
    args = {"path": "a", "command": "pwd"}
    lines = [usage(100, 5), ev("tool.execution_start", toolName=tool, arguments=args),
             ev("tool.execution_start", toolName=other, arguments=args), usage(200, 5)]
    s = run.parse_events(lines)
    assert s.viewed == ["a"]
    assert run.content_tokens(s) is None
    assert run.session_row("chart", "image", s)["content_tokens"] == ""


def test_numbered_and_right():
    got = run.numbered("**1.** eu-west\n2) 210 ms\n3: **Orange**\n1. ignored repeat")
    assert got == {1: "** eu-west", 2: "210 ms", 3: "**Orange**"}
    assert run.right(got[3], Question("color?", (r"\borange\b",)))
    assert not run.right("eu-west-2", Question("region?", (r"\beu-west\b(?!-)",)))


@pytest.mark.parametrize("answer,expected", [
    ("eu-west", True), ("**EU-WEST**", True), ("eu-west (highest)", True),
    ("eu-west-2", False), ("eu-west-1", False), ("prefix-eu-west", False),
    ("eu-western", False), ("ap-south", False),
])
def test_chart_region_matches_the_whole_identifier(answer, expected):
    assert run.right(answer, IMAGES["chart"][0]) is expected


@pytest.mark.parametrize("image,answer,wrong", [
    ("whiteboard", "VLT-3058", "VLT-3058-extra"),
    ("slack", "PAY-9120", "PAY-9120-extra"),
])
def test_ticket_matches_the_whole_identifier(image, answer, wrong):
    question = IMAGES[image][1]
    assert run.right(answer, question)
    assert not run.right(wrong, question)
    assert not run.right("prefix-" + answer, question)


def test_child_env_drops_github_and_copilot_vars():
    env = run.child_env({"PATH": "/bin", "GH_TOKEN": "x", "GITHUB_TOKEN": "y", "COPILOT_X": "z"}, "/tmp/h")
    assert env == {"PATH": "/bin", "COPILOT_HOME": "/tmp/h"}


def test_every_image_has_3_questions_a_file_and_a_visual_one():
    import os
    for name, qs in IMAGES.items():
        assert len(qs) == 3 and any(q.visual for q in qs), name
        assert os.path.isfile(os.path.join(run.IMAGE_DIR, name + ".png")), name


def test_max_sessions_is_enforced():
    with pytest.raises(SystemExit):
        run.parse(["--model", "m", "--max-sessions", "5"])
    assert run.parse(["--model", "m", "--max-sessions", "24"]).describe_model == "m"


def test_existing_run_dir_refuses_before_any_session(tmp_path, monkeypatch, capsys):
    import datetime

    stamp = datetime.date.today().isoformat()
    path = tmp_path / f"{stamp}-m-to-m"
    path.mkdir()
    (path / "answers.csv").write_text("keep me")
    (path / "marker").write_text("also keep me")

    def no_session(*args):
        pytest.fail("a paid session started")

    monkeypatch.setattr(run, "run_session", no_session)
    assert run.main(["--model", "m", "--images", "chart", "--max-sessions", "3", "--out", str(tmp_path)]) != 0
    captured = capsys.readouterr()
    assert captured.out == ""
    assert len(captured.err.splitlines()) == 1
    assert "refusing to overwrite" in captured.err.lower() and str(path) in captured.err
    assert sorted(p.name for p in path.iterdir()) == ["answers.csv", "marker"]
    assert (path / "answers.csv").read_text() == "keep me"
    assert (path / "marker").read_text() == "also keep me"
