from concurrent.futures import ThreadPoolExecutor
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
    from clients import hermes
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
    monkeypatch.setenv("HERMES_HOME", str(path / ".hermes"))
    monkeypatch.setenv("ATTICDB_NO_UPDATE_CHECK", "1")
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
        failed = call(p, "fact_set", key="repo/killed/x", content="never sent")
        assert failed["error"] == "AtticDB MCP child exited"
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
    assert [p.system_prompt_block() for _ in range(2)] == ["", ""]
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
    remote = tmp_path / "missing"
    p.initialize("session", cwd=str(remote))
    assert json.loads(path.read_text()) == {"cwd": str(remote)}
    assert binary.is_file()
    p.shutdown()


def stalled_provider(home, tmp_path, monkeypatch, after_list):
    shell(tmp_path, monkeypatch, """
if [ "$1" = hook ]; then
    exit 0
fi
read -r init
printf '%s\\n' '{"id":1,"result":{}}'
read -r initialized
read -r list
printf '%s\\n' '{"id":2,"result":{"tools":[]}}'
""" + after_list)
    p = provider(home, tmp_path)
    p.get_tool_schemas()
    return p


def test_stalled_stdin_bounds_large_note(home, tmp_path, monkeypatch):
    monkeypatch.setattr(hermes, "_CALL_TIMEOUT", 0.5, raising=False)
    p = stalled_provider(home, tmp_path, monkeypatch, "exec /bin/sleep 6")
    try:
        child = p._child.process
        start = time.monotonic()
        result = call(p, "memory_append", content="a" * 1_000_000)
        assert time.monotonic() - start < 3
        assert "error" in result
        assert child.poll() is not None
    finally:
        p.shutdown()


def test_concurrent_calls_share_time_with_lock_wait(home, tmp_path, monkeypatch):
    timeout = 0.6
    monkeypatch.setattr(hermes, "_CALL_TIMEOUT", timeout)
    shell(tmp_path, monkeypatch, """
if [ "$1" = hook ]; then
    exit 0
fi
read -r init
printf '%s\\n' '{"id":1,"result":{}}'
read -r initialized
read -r call || exit 1
printf '%s\\n' "$call" >> calls
exec /bin/sleep 6
""")
    p = provider(home, tmp_path)
    ready = threading.Barrier(3)

    def request():
        ready.wait(timeout=2)
        return call(p, "memory_recent")

    try:
        start = time.monotonic()
        with ThreadPoolExecutor(max_workers=3) as pool:
            futures = [pool.submit(request) for _ in range(3)]
        assert time.monotonic() - start < timeout + 0.4
        calls = (tmp_path / "calls").read_text().splitlines()
        assert [json.loads(line)["method"] for line in calls] == ["tools/call"]
        assert all("error" in future.result() for future in futures)
    finally:
        p.shutdown()


def test_busy_provider_rejects_calls_and_discovery(home, tmp_path, monkeypatch, caplog):
    monkeypatch.setattr(hermes, "_CALL_TIMEOUT", 0.1)
    monkeypatch.setattr(hermes, "_LIST_TIMEOUT", 0.1)
    p = provider(home, tmp_path)
    try:
        with ThreadPoolExecutor(max_workers=2) as pool:
            with p._lock:
                tools = pool.submit(p.get_tool_schemas)
                note = pool.submit(call, p, "memory_append", content="not sent")
                assert tools.result(timeout=1) == []
                assert note.result(timeout=1) == {"error": "AtticDB is busy with another call. Nothing was sent."}
        warnings = [r for r in caplog.records if r.levelno == logging.WARNING]
        assert len(warnings) == 1 and "tools/list" in warnings[0].message
        assert p._child is None
    finally:
        p.shutdown()


def test_shutdown_interrupts_active_and_queued_calls(home, tmp_path, monkeypatch):
    p = stalled_provider(home, tmp_path, monkeypatch, """
read -r call
echo called >> calls
exec /bin/sleep 6
""")
    child = p._child.process
    results = []
    threads = [threading.Thread(target=lambda: results.append(call(p, "memory_recent")))
               for _ in range(3)]
    for thread in threads:
        thread.start()
    try:
        marker = tmp_path / "calls"
        deadline = time.monotonic() + 3
        while not marker.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        assert marker.exists()
        start = time.monotonic()
        p.shutdown()
        for thread in threads:
            thread.join(1)
        assert time.monotonic() - start < 5
        assert len(results) == 3 and all("error" in r for r in results)
        assert marker.read_text().splitlines() == ["called"]
        assert child.poll() is not None and p._child is None
    finally:
        p.shutdown()


def test_no_calls_after_shutdown(home, tmp_path):
    real_binary()
    p = provider(home, tmp_path)
    p.shutdown()
    try:
        assert "error" in call(p, "memory_recent")
        assert p.get_tool_schemas() == []
        assert p._child is None
    finally:
        p.shutdown()


@pytest.mark.parametrize("name", ["memory_append", "fact_set", "file_ref"])
def test_only_sent_writes_are_unknown(home, tmp_path, monkeypatch, name):
    p = stalled_provider(home, tmp_path, monkeypatch, "read -r call\nexit 1")
    try:
        assert call(p, name)["error"] == "unknown: the write may be saved. Check before repeating it."
        monkeypatch.setenv("PATH", str(home))
        assert call(p, name)["error"] == "atticdb not found"
    finally:
        p.shutdown()


def test_new_refreshes_block_but_branch_and_compression_do_not(home, tmp_path):
    real_binary()
    p = provider(home, repo(tmp_path, "fresh"))
    try:
        original = p.system_prompt_block()
        assert "result" in call(p, "fact_set", key="repo/fresh/x", content="fresh fact")
        child = p._child
        for reason in ("branch", "compression"):
            p.on_session_switch("other", parent_session_id="session", reset=False, reason=reason)
            assert p.system_prompt_block() == original
            assert p._child is child
        p.on_session_switch("next", parent_session_id="other", reset=True, reason="new_session")
        assert "fresh fact" in p.system_prompt_block()
    finally:
        p.shutdown()


def test_prompt_waits_for_slow_new_session(home, tmp_path, monkeypatch):
    shell(tmp_path, monkeypatch, """printf '%s\\n' '{"additionalContext":"old block"}'""")
    p = provider(home, tmp_path)
    shell(tmp_path, monkeypatch, """printf '%s\\n' '{"additionalContext":"full block"}'""")
    started = threading.Event()
    release = threading.Event()
    run = subprocess.run

    def slow_hook(*args, **kwargs):
        started.set()
        assert release.wait(3)
        return run(*args, **kwargs)

    monkeypatch.setattr(subprocess, "run", slow_hook)
    try:
        with ThreadPoolExecutor(max_workers=2) as pool:
            switch = pool.submit(p.on_session_switch, "next", reset=True, reason="new_session")
            try:
                assert started.wait(2)
                block = pool.submit(p.system_prompt_block)
                with pytest.raises(TimeoutError):
                    block.result(timeout=0.1)
            finally:
                release.set()
            switch.result(timeout=2)
            assert block.result(timeout=2) == "full block"
    finally:
        p.shutdown()


def test_resume_rebuilds_prompt_for_target_repo(home, tmp_path, monkeypatch):
    real_binary()
    a, b = repo(tmp_path, "alpha"), repo(tmp_path, "beta")
    for path in (a, b):
        subprocess.run([str(BIN), "fact", "set", "--key", f"repo/{path.name}/x",
                        "--content", f"{path.name}-only"], cwd=path, check=True, capture_output=True)
    monkeypatch.chdir(a)
    monkeypatch.setenv("TERMINAL_CWD", str(a))
    p = provider(home, a)
    try:
        assert "alpha-only" in p.system_prompt_block()
        p.on_session_switch("next", parent_session_id="session", reason="resume")
        monkeypatch.chdir(b)
        monkeypatch.setenv("TERMINAL_CWD", str(b))
        p.on_session_switch("next", parent_session_id="next", reason="compression")
        block = p.system_prompt_block()
        assert "beta-only" in block
        assert "alpha-only" not in block
    finally:
        p.shutdown()


def test_resume_resolves_workspace_after_switch(home, tmp_path, monkeypatch):
    real_binary()
    a, b = repo(tmp_path, "before"), repo(tmp_path, "after")
    monkeypatch.chdir(a)
    monkeypatch.setenv("TERMINAL_CWD", str(a))
    p = provider(home, a)
    try:
        assert p.get_tool_schemas()
        child = p._child.process
        p.on_session_switch("next", parent_session_id="session", reset=False, reason="resume")
        monkeypatch.chdir(b)
        monkeypatch.setenv("TERMINAL_CWD", str(b))
        assert "result" in call(p, "memory_append", content="after resume")
        assert "after resume" in call(p, "memory_recent", session="after")["result"]
        assert "after resume" not in call(p, "memory_recent", session="before")["result"]
        assert child.poll() is not None
    finally:
        p.shutdown()


def test_missing_workspace_uses_remote_session(home, tmp_path):
    real_binary()
    workspace = tmp_path / "ssh" / "remote"
    p = provider(home, workspace)
    try:
        assert {tool["name"] for tool in p.get_tool_schemas()} == NAMES
        assert "result" in call(p, "memory_append", content="remote note")
        assert "remote note" in call(p, "memory_recent", session="remote")["result"]
        for tool in ("file_ref", "file_get"):
            assert "this machine" in call(p, tool, path="README.md", about="x")["error"]
        assert not workspace.exists()
    finally:
        p.shutdown()


def test_silent_child_bounds_chat_start(home, tmp_path, monkeypatch, caplog):
    shell(tmp_path, monkeypatch, "exec /bin/sleep 14")
    start = time.monotonic()
    p = provider(home, tmp_path)
    try:
        assert not p.get_tool_schemas()
        assert time.monotonic() - start < 12
        warnings = [r for r in caplog.records if r.levelno == logging.WARNING]
        assert len(warnings) == 1 and "tools/list" in warnings[0].message
    finally:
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
    print('{{}}')
    sys.exit()
child = subprocess.Popen([{str(BIN)!r}, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "tools/call" and request["params"]["name"] == "memory_append":
        with open({str(calls)!r}, "a") as log:
            log.write("write\\n")
        child.stdin.write(line.encode())
        child.stdin.flush()
        response = child.stdout.readline()
        with open({str(saved)!r}, "w") as mark:
            mark.write("saved")
        time.sleep(10)
        print(response.decode(), end="", flush=True)
        continue
    if method == "tools/list":
        sys.stderr.write("x" * 200000)
        sys.stderr.flush()
    child.stdin.write(line.encode())
    child.stdin.flush()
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
        assert not thread.is_alive()
        assert result[0]["error"] == "unknown: the write may be saved. Check before repeating it."
        assert calls.read_text().splitlines() == ["write"]
        assert "killed write" in call(p, "memory_recent", session="once")["result"]
        assert calls.read_text().splitlines() == ["write"]
    finally:
        p.shutdown()


def test_relative_path_entry_gives_an_absolute_binary(home, tmp_path, monkeypatch):
    shell(tmp_path, monkeypatch, "exit 0")
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("PATH", "bin")
    assert hermes._binary() == str(tmp_path / "bin" / "atticdb")


def test_failed_child_that_ignores_sigterm_is_killed_at_once(home, tmp_path, monkeypatch):
    binary = shell(tmp_path, monkeypatch, "trap '' TERM\nwhile :; do /bin/sleep 0.1; done")
    child = hermes._MCP(str(binary), str(tmp_path))
    time.sleep(0.3)
    start = time.monotonic()
    child.close(0)
    assert time.monotonic() - start < 1
    assert child.process.poll() is not None


@pytest.mark.skipif(os.name != "posix", reason="process groups are POSIX")
@pytest.mark.parametrize("end", ["wait", "/bin/sleep 0.4"])
def test_stalled_wrapper_child_cannot_hold_the_pipe(home, tmp_path, monkeypatch, end):
    binary = shell(tmp_path, monkeypatch, f"/bin/sleep 30 <&0 &\n{end}")
    child = hermes._MCP(str(binary), str(tmp_path))
    time.sleep(0.3)
    start = time.monotonic()
    with pytest.raises((OSError, RuntimeError)):
        child.request("tools/call", {"text": "x" * 1_000_000}, start + 0.5)
    child.close(0)
    assert time.monotonic() - start < 3
