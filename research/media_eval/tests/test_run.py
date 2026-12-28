import csv
import datetime
import json
import os
import signal
import subprocess
import sys
import time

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


@pytest.mark.parametrize("image,index,good,wrong", [
    ("whiteboard", 0, "175", ["1175", "1750", "175.5", "1.175", "175,000", "1,175", "1-175", "175-2",
                             "1/175"]),
    ("slack", 2, "4", ["14", "40", "4.5", "1.4", "4,000", "1,4"]),
    ("chart", 1, "210", ["1210", "2100", "210.5", "1.210", "210,000", "1,210"]),
    ("receipt", 0, "1,284.50", ["11,284.50", "1,284.500", "1,284.50.5", "0.1,284.50",
                                "1,284.50-2", "1,284.50_2"]),
    ("receipt", 1, "5%", ["15%", "12.5%", "5.5%", "5,000%", "1,5%"]),
    ("receipt", 1, "5 percent", ["15 percent", "12.5 percent", "5.5 percent", "5,000 percent"]),
    ("error", 0, "503", ["1503", "5030", "503.5", "1.503", "503,000", "1,503"]),
    ("oncall", 1, "2", ["12", "20", "2.5", "1.2", "2,000", "1,2"]),
])
def test_numeric_answers_match_a_complete_number(image, index, good, wrong):
    question = IMAGES[image][index]
    assert run.right(good, question)
    assert run.right(good + ".", question)
    assert run.right(good + ",", question)
    for answer in wrong:
        assert not run.right(answer, question), answer


def test_numeric_answer_alternatives_still_match():
    assert run.right("₹1,284.50", IMAGES["receipt"][0])
    assert run.right("1284.50", IMAGES["receipt"][0])
    assert run.right("four", IMAGES["slack"][2])
    assert run.right("two", IMAGES["oncall"][1])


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


def fake_run(tmp_path, monkeypatch, responses):
    calls = []
    pending = iter(responses)

    def session(prompt, files, model, timeout):
        calls.append((prompt, files))
        return next(pending)

    monkeypatch.setattr(run, "run_session", session)
    code = run.main(["--model", "m", "--images", "chart", "--max-sessions", "3", "--out", str(tmp_path)])
    return code, calls, next(tmp_path.iterdir())


def read_rows(path):
    with path.open() as f:
        return list(csv.DictReader(f))


def test_failed_answer_is_not_scored(tmp_path, monkeypatch):
    good = run.Session(reply="1. eu-west\n2. 210\n3. Orange")
    failed = run.Session(reply="1. eu-west\n2. 210\n3. Orange", error="answer failed")
    code, calls, path = fake_run(tmp_path, monkeypatch, [run.Session(reply="note"), failed, good])
    assert len(calls) == 3
    assert [(r["arm"], r["correct"]) for r in read_rows(path / "answers.csv")] == [
        ("note", "1"), ("note", "1"), ("note", "1")]
    assert [(r["arm"], r["error"]) for r in read_rows(path / "sessions.csv")] == [
        ("describe", ""), ("image", "answer failed"), ("note", "")]
    text = (path / "README.md").read_text()
    assert "| image | n/a | n/a | n/a |" in text
    assert "| note | 2/2 | 1/1 | 3/3 |" in text
    assert "Skipped: 1" in text and "Errored answer sessions excluded from scoring: 1" in text
    assert code == 1


def test_failed_describe_skips_the_note_arm(tmp_path, monkeypatch):
    good = run.Session(reply="1. eu-west\n2. 210\n3. Orange")
    code, calls, path = fake_run(tmp_path, monkeypatch, [run.Session(error="describe failed"), good])
    assert len(calls) == 2 and "chart.md" not in calls[1][1]
    assert not (path / "chart.md").exists()
    assert [(r["arm"], r["correct"]) for r in read_rows(path / "answers.csv")] == [
        ("image", "1"), ("image", "1"), ("image", "1")]
    assert [(r["arm"], r["error"]) for r in read_rows(path / "sessions.csv")] == [
        ("describe", "describe failed"), ("image", "")]
    text = (path / "README.md").read_text()
    assert "| note | n/a | n/a | n/a |" in text
    assert "Skipped: 1" in text and "Note sessions not run: 1" in text
    assert code == 1


def test_main_exits_nonzero_when_any_recorded_session_errored(tmp_path, monkeypatch):
    good = run.Session(reply="1. eu-west\n2. 210\n3. Orange")
    failed = run.Session(reply="1. eu-west\n2. 210\n3. Orange", error="note failed")
    code, calls, path = fake_run(tmp_path, monkeypatch, [run.Session(reply="note"), good, failed])
    assert code == 1
    assert len(calls) == 3
    assert [r["arm"] for r in read_rows(path / "answers.csv")] == ["image"] * 3


def test_main_exits_zero_when_no_session_errored(tmp_path, monkeypatch):
    good = run.Session(reply="1. eu-west\n2. 210\n3. Orange")
    code, calls, path = fake_run(tmp_path, monkeypatch, [run.Session(reply="note"), good, good])
    assert code == 0 and len(calls) == 3
    assert "Skipped: 0" in (path / "README.md").read_text()


def test_summary_reports_break_even_from_input_tokens_only(tmp_path):
    a = run.parse(["--model", "m", "--images", "chart,slack", "--max-sessions", "6"])
    rows = []
    for image, cost, note in (("chart", 476, 106), ("slack", 217, 155)):
        for arm, tokens in (("describe", cost), ("image", cost), ("note", note)):
            rows.append({"image": image, "arm": arm, "content_tokens": tokens, "premium": 1, "error": ""})
    text = run.summary("run", a, [], rows)
    assert "Break-even: 2-4 note reads" in text
    assert "input tokens only" in text and "excludes note-writing output and session overhead" in text


def running(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    status = subprocess.run(["ps", "-o", "stat=", "-p", str(pid)], capture_output=True, text=True)
    return bool(status.stdout.strip()) and not status.stdout.strip().startswith("Z")


def test_timeout_kills_the_copilot_process_group(tmp_path, monkeypatch):
    marker = tmp_path / "child"
    binary = tmp_path / "copilot"
    binary.write_text(f"""#!{sys.executable}
import subprocess, sys, time
from pathlib import Path
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
Path({str(marker)!r}).write_text(str(child.pid))
time.sleep(30)
""")
    binary.chmod(0o755)
    monkeypatch.setenv("PATH", str(tmp_path) + os.pathsep + os.environ.get("PATH", ""))
    try:
        s = run.run_session("prompt", {}, "fake", 1.0)
        assert s.error == "timed out" and marker.exists()
        pid = int(marker.read_text())
        assert not running(pid), f"child {pid} survived the timeout"
    finally:
        if marker.exists():
            pid = int(marker.read_text())
            if running(pid):
                os.kill(pid, signal.SIGKILL)
