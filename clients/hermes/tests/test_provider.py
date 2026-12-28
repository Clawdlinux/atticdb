import json
import logging
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import threading
import time

import pytest

try:
    import hermes_sdk
except ImportError:
    hermes_sdk = None

if hermes_sdk is not None:
    from clients.hermes import AtticDBProvider, plugin

pytestmark = pytest.mark.skipif(hermes_sdk is None, reason="Hermes Agent 1.1+ SDK is not importable")


BIN = Path(os.environ.get("ATTICDB_BIN", "target/release/atticdb")).resolve()
GIT = shutil.which("git")
ROOT = Path(__file__).resolve().parents[3]
NAMES = {
    "fact_get", "fact_history", "fact_list", "fact_set", "file_get",
    "file_ref", "memory_append", "memory_recent", "memory_search",
}


@pytest.fixture
def home(monkeypatch):
    base = ROOT / "target"
    base.mkdir(parents=True, exist_ok=True)
    for name in "0123456789abcdefghijklmnopqrstuvwxyz":
        path = base / name
        try:
            path.mkdir(mode=0o700)
            break
        except FileExistsError:
            continue
    else:
        pytest.fail("no short temporary HOME available")
    monkeypatch.setenv("HOME", str(path))
    monkeypatch.setenv("USERPROFILE", str(path))
    monkeypatch.setenv("LOCALAPPDATA", str(path))
    monkeypatch.delenv("ATTICDB_HOME", raising=False)
    monkeypatch.delenv("XDG_DATA_HOME", raising=False)
    monkeypatch.delenv("ATTICDB_TOKEN", raising=False)
    monkeypatch.setenv("PATH", str(BIN.parent))
    yield path
    for lock in path.glob("**/data/LOCK"):
        try:
            pid = int(lock.read_text().split()[0].removeprefix("pid="))
            os.kill(pid, signal.SIGTERM)
            for _ in range(100):
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    break
                time.sleep(0.02)
        except (FileNotFoundError, ProcessLookupError):
            pass
    shutil.rmtree(path)


def repo(tmp_path, name):
    path = tmp_path / name
    path.mkdir()
    subprocess.run([GIT, "init", "-q", str(path)], check=True)
    return path


def provider(home, workspace):
    p = AtticDBProvider()
    p.initialize("session", cwd=str(workspace), hermes_home=str(home))
    return p


def call(p, name, **args):
    return json.loads(p.handle_tool_call(name, args))


def shell(tmp_path, monkeypatch, body):
    path = tmp_path / "bin"
    path.mkdir(exist_ok=True)
    binary = path / "atticdb"
    binary.write_text("#!/bin/sh\n" + body)
    binary.chmod(0o700)
    monkeypatch.setenv("PATH", str(path))
    return binary


def real_binary():
    if not BIN.is_file():
        pytest.skip(f"real AtticDB binary missing: {BIN}; set ATTICDB_BIN")


def test_factory_and_missing_binary_are_quiet(home, tmp_path, monkeypatch, caplog):
    monkeypatch.setenv("PATH", str(tmp_path))
    p = plugin.memory_factory()
    assert p is not plugin.memory_factory()
    assert not p.is_available()
    assert "install" in p.unavailable_reason().lower()
    assert p.get_config_schema() == []
    assert p.get_tool_schemas()
    p.initialize("session", cwd=str(tmp_path))
    assert p.system_prompt_block() == ""
    assert not p.get_tool_schemas()
    assert set(call(p, "fact_get", key="repo/a/x")) == {"error"}
    assert all(record.levelname in {"DEBUG", "WARNING"} for record in caplog.records)
    p.shutdown()


def test_fallback_binary_is_checked_without_starting_it(home, tmp_path, monkeypatch):
    monkeypatch.setenv("PATH", str(tmp_path))
    local = home / ".local" / "bin"
    local.mkdir(parents=True)
    fake = local / "atticdb"
    marker = tmp_path / "started"
    fake.write_text(f"#!/bin/sh\n/usr/bin/touch {marker}\n")
    fake.chmod(0o700)
    assert AtticDBProvider().is_available()
    assert not marker.exists()


def test_real_repo_facts_and_fixed_block(home, tmp_path):
    real_binary()
    a, b = repo(tmp_path, "alpha"), repo(tmp_path, "beta")
    subprocess.run([str(BIN), "fact", "set", "--key", "repo/alpha/x", "--content", "alpha-only"],
                   cwd=a, check=True, capture_output=True)
    subprocess.run([str(BIN), "fact", "set", "--key", "repo/beta/x", "--content", "beta-only"],
                   cwd=b, check=True, capture_output=True)
    p = provider(home, a)
    try:
        assert "alpha-only" in p.system_prompt_block()
        assert "beta-only" not in p.system_prompt_block()
        assert "repo/alpha/x" in p.system_prompt_block()
        original = p.system_prompt_block()
        assert "result" in call(p, "fact_set", key="repo/alpha/new", content="added")
        assert p.system_prompt_block() == original
        schemas = p.get_tool_schemas()
        assert {schema["name"] for schema in schemas} == NAMES
        from tools.toolsets import _HERMES_CORE_TOOLS
        assert NAMES.isdisjoint(_HERMES_CORE_TOOLS)
        assert all(set(schema) == {"name", "description", "parameters"} for schema in schemas)
        assert next(s for s in schemas if s["name"] == "fact_set")["parameters"]["required"] == ["key"]
        assert call(p, "fact_get", key="repo/alpha/x")["result"].find("alpha-only") >= 0
    finally:
        p.shutdown()


def test_round_trip_and_conflict_from_another_process(home, tmp_path):
    real_binary()
    workspace = repo(tmp_path, "roundtrip")
    p = provider(home, workspace)
    try:
        assert "result" in call(p, "fact_set", key="repo/roundtrip/x", content="first")
        assert "first" in call(p, "fact_get", key="repo/roundtrip/x")["result"]
        assert "result" in call(p, "fact_set", key="repo/roundtrip/x", content="second")
        assert "second" in call(p, "fact_get", key="repo/roundtrip/x")["result"]
        subprocess.run([str(BIN), "fact", "set", "--key", "repo/roundtrip/x", "--content", "outside"],
                       cwd=workspace, check=True, capture_output=True)
        conflict = call(p, "fact_set", key="repo/roundtrip/x", content="stale")
        assert "outside" in conflict["error"] and "Nothing was written" in conflict["error"]
        assert "outside" in call(p, "fact_get", key="repo/roundtrip/x")["result"]
        child = p._child
        assert "error" in call(p, "not_a_tool")
        assert p._child is child
        assert "outside" in call(p, "fact_get", key="repo/roundtrip/x")["result"]
    finally:
        p.shutdown()


def test_killed_child_errors_once_and_shutdown_reaps(home, tmp_path):
    real_binary()
    p = provider(home, repo(tmp_path, "killed"))
    try:
        assert "result" in call(p, "fact_set", key="repo/killed/x", content="saved")
        first = p._child.process
        first.kill()
        first.wait(timeout=2)
        assert "error" in call(p, "fact_get", key="repo/killed/x")
        assert "saved" in call(p, "fact_get", key="repo/killed/x")["result"]
        second = p._child.process
        assert second.pid != first.pid
        p.shutdown()
        assert second.poll() is not None
        p.shutdown()
    finally:
        p.shutdown()


@pytest.mark.parametrize("body", ["printf '{}\\n'", "printf 'bad json\\n'", "exit 3", "exec /bin/sleep 8"])
def test_failed_hook_is_quiet(home, tmp_path, monkeypatch, caplog, body):
    caplog.set_level(logging.DEBUG)
    shell(tmp_path, monkeypatch, body)
    p = AtticDBProvider()
    assert p.is_available()
    p.initialize("session", cwd=str(tmp_path))
    assert p.system_prompt_block() == ""
    assert len([r for r in caplog.records if r.levelname in {"DEBUG", "WARNING"}]) == 1
    p.shutdown()


def test_workspace_fallback_and_explicit_precedence(home, tmp_path, monkeypatch):
    path = tmp_path / "captured"
    binary = shell(tmp_path, monkeypatch, '/bin/cat > "$CAPTURE"\nprintf \'{}\\n\'\n')
    monkeypatch.setenv("CAPTURE", str(path))
    a, b = repo(tmp_path, "a"), repo(tmp_path, "b")
    monkeypatch.chdir(a)
    monkeypatch.setenv("TERMINAL_CWD", str(b))
    p = AtticDBProvider()
    p.initialize("session")
    assert json.loads(path.read_text()) == {"cwd": str(b)}
    from agent.runtime_cwd import reset_session_cwd, set_session_cwd
    token = set_session_cwd(str(a))
    try:
        p.initialize("session")
        assert json.loads(path.read_text()) == {"cwd": str(a)}
    finally:
        reset_session_cwd(token)
    p.initialize("session", cwd=str(a))
    assert json.loads(path.read_text()) == {"cwd": str(a)}
    assert binary.is_file()
    p.shutdown()


def test_stderr_is_drained_and_killed_write_is_not_resent(home, tmp_path, monkeypatch):
    real_binary()
    path = tmp_path / "bin"
    path.mkdir()
    calls = tmp_path / "calls"
    saved = tmp_path / "saved"
    fake = path / "atticdb"
    fake.write_text(f"""#!{sys.executable}
import json, os, subprocess, sys, time
if sys.argv[1:] == ["hook", "session-start"]:
    print('{{}}'); sys.exit()
child = subprocess.Popen([{str(BIN)!r}, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "tools/call" and request["params"]["name"] == "memory_append":
        with open({str(calls)!r}, "a") as log: log.write("write\\n")
        child.stdin.write(line.encode()); child.stdin.flush()
        response = child.stdout.readline()
        with open({str(saved)!r}, "w") as mark: mark.write("saved")
        time.sleep(10)
        print(response.decode(), end="", flush=True)
        continue
    if method == "tools/list":
        sys.stderr.write("x" * 200000); sys.stderr.flush()
    child.stdin.write(line.encode()); child.stdin.flush()
    if "id" in request:
        print(child.stdout.readline().decode(), end="", flush=True)
""")
    fake.chmod(0o700)
    monkeypatch.setenv("PATH", str(path))
    p = provider(home, repo(tmp_path, "once"))
    try:
        assert p.get_tool_schemas()
        result = []
        thread = threading.Thread(target=lambda: result.append(call(
            p, "memory_append", content="killed write", session="once")))
        thread.start()
        deadline = time.monotonic() + 8
        while not saved.exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        assert saved.exists()
        p._child.process.kill()
        thread.join(5)
        assert not thread.is_alive() and "error" in result[0]
        assert calls.read_text().splitlines() == ["write"]
        assert "killed write" in call(p, "memory_recent", session="once")["result"]
        assert calls.read_text().splitlines() == ["write"]
    finally:
        p.shutdown()
