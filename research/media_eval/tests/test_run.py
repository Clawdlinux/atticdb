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


def test_numbered_and_right():
    got = run.numbered("**1.** eu-west\n2) 210 ms\n3: **Orange**\n1. ignored repeat")
    assert got == {1: "** eu-west", 2: "210 ms", 3: "**Orange**"}
    assert run.right(got[3], Question("color?", (r"\borange\b",)))
    assert not run.right("eu-west-2", Question("region?", (r"\beu-west\b(?!-)",)))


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
