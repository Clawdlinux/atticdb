"""AtticDB's local memory provider for Hermes Agent."""

from contextlib import contextmanager, suppress
import json
import logging
import os
from pathlib import Path
import queue
import shutil
import signal
import subprocess
import threading
import time

from hermes_sdk import Plugin
from hermes_sdk.memory import MemoryProvider

_LOG = logging.getLogger(__name__)
_VERSION = "0.1.0"
_HOOK_TIMEOUT = 5
_LIST_TIMEOUT = 5
_CALL_TIMEOUT = 15
_CREATE_NO_WINDOW = getattr(subprocess, "CREATE_NO_WINDOW", 0)
_WRITES = {"memory_append", "fact_set", "file_ref"}
_NAMES = ("fact_get", "fact_history", "fact_list", "fact_set", "file_get",
          "file_ref", "memory_append", "memory_recent", "memory_search")
_INSTALL = "Install AtticDB: https://github.com/Clawdlinux/atticdb#install"


def _binary():
    found = shutil.which("atticdb")
    if found:
        # A relative PATH entry would name another file once the child runs in the workspace.
        return os.path.abspath(found)
    local = Path.home() / ".local" / "bin" / "atticdb"
    if os.name == "nt" and not local.is_file():
        local = local.with_suffix(".exe")
    return str(local) if local.is_file() and os.access(local, os.X_OK) else None


def _workspace():
    # Hermes documents this resolver for memory providers but doesn't expose it through the SDK.
    from agent.runtime_cwd import resolve_agent_cwd

    return str(resolve_agent_cwd())


class _RPCError(RuntimeError):
    pass


class _MCP:
    def __init__(self, binary, cwd):
        command = [binary, "mcp", "--retry-deadline", "10s"]
        if not Path(cwd).is_dir():
            command.extend(["--session", Path(cwd).name])
            cwd = None
        self.process = subprocess.Popen(
            command, cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, text=True, encoding="utf-8", errors="replace",
            creationflags=_CREATE_NO_WINDOW, start_new_session=os.name == "posix",
        )
        self.lines = queue.Queue()
        self.id = 0
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        try:
            with self.process.stdout as stream:
                for line in stream:
                    self.lines.put(line)
        finally:
            self.lines.put(None)

    def kill(self):
        # The whole group: a wrapper script's child could keep the stdin pipe open,
        # even after the script itself exits.
        # AtticDB's shared server runs in a group of its own.
        if os.name == "posix":
            with suppress(ProcessLookupError, PermissionError):  # macOS says EPERM for a zombie group.
                os.killpg(self.process.pid, signal.SIGKILL)
        else:
            self.process.kill()

    def send(self, message):
        if self.process.poll() is not None:
            raise RuntimeError("AtticDB MCP child exited")
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()

    def request(self, method, params, deadline):
        self.sent = False
        self.id += 1
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("AtticDB MCP timed out")
        # A full stdin pipe can block before we start waiting for the reply.
        timer = threading.Timer(remaining, self.kill)
        timer.start()
        try:
            self.send({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params})
            self.sent = True
            result = self._receive(deadline)
            if method == "initialize":
                self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
            return result
        finally:
            timer.cancel()

    def _receive(self, deadline):
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError("AtticDB MCP timed out")
            try:
                line = self.lines.get(timeout=left)
            except queue.Empty:
                raise TimeoutError("AtticDB MCP timed out") from None
            if line is None:
                raise RuntimeError("AtticDB MCP child exited")
            message = json.loads(line)
            if not isinstance(message, dict):
                raise RuntimeError("invalid AtticDB MCP response")
            if message.get("id") != self.id or "method" in message:
                continue
            if "error" in message:
                error = message["error"]
                raise _RPCError(error.get("message", str(error)) if isinstance(error, dict) else str(error))
            if "result" not in message:
                raise RuntimeError("invalid AtticDB MCP response")
            return message["result"]

    def close(self, grace=2):
        if self.process.stdin:
            with suppress(OSError):
                self.process.stdin.close()
        try:
            self.process.wait(timeout=grace)
        except subprocess.TimeoutExpired:
            if grace:
                self.process.terminate()
            else:
                self.kill()
            try:
                self.process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                self.kill()
                self.process.wait()


class AtticDBProvider(MemoryProvider):
    name = "atticdb"

    def __init__(self):
        self._lock, self._child, self._workspace = threading.Lock(), None, None
        self._initialized, self._closed, self._block = False, False, ""

    def is_available(self):
        return bool(_binary())

    def unavailable_reason(self):
        return _INSTALL

    def initialize(self, session_id, **kwargs):
        with self._lock:
            if not self._closed:
                self._start(kwargs.get("cwd"))

    def _start(self, cwd):
        self._disconnect()
        self._initialized = True
        self._block = ""
        try:
            self._workspace = str(cwd or _workspace())
            binary = _binary()
            if not binary:
                raise RuntimeError("atticdb not found")
            hook = subprocess.run(
                [binary, "hook", "session-start"], input=json.dumps({"cwd": self._workspace}),
                capture_output=True, text=True, encoding="utf-8", errors="replace",
                timeout=_HOOK_TIMEOUT, creationflags=_CREATE_NO_WINDOW,
            )
            if hook.returncode:
                raise RuntimeError("session-start exited nonzero")
            line = next((line for line in hook.stdout.splitlines() if line.strip()), "")
            data = json.loads(line)
            block = data.get("additionalContext") if isinstance(data, dict) else None
            if not isinstance(block, str) or not block:
                raise RuntimeError("session-start returned no block")
            self._block = block
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
            _LOG.debug("AtticDB session-start: %s", exc)

    def on_session_switch(self, new_session_id, *, parent_session_id="", reset=False, rewound=False, **kwargs):
        with self._lock:
            if self._closed:
                return
            if reset:
                self._start(kwargs.get("cwd") or self._workspace)
            elif kwargs.get("reason") == "resume":
                # The CLI restores the target directory after this hook.
                self._disconnect()
                self._workspace = self._block = None

    def system_prompt_block(self):
        with self._lock:
            # None defers the hook until resume finishes. An empty string caches a failed start.
            if self._block is None and not self._closed:
                self._start(self._workspace)
            return self._block or ""

    def _connect(self, deadline):
        if self._child is not None:
            if self._child.process.poll() is not None:
                raise RuntimeError("AtticDB MCP child exited")
            return self._child
        binary = _binary()
        if not binary:
            raise RuntimeError("atticdb not found")
        if self._workspace is None:
            self._workspace = _workspace()
        if self._closed:
            raise RuntimeError("AtticDB provider closed")
        self._child = _MCP(binary, self._workspace)
        self._child.request("initialize", {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "hermes", "version": _VERSION},
        }, deadline)
        return self._child

    def _disconnect(self, grace=2):
        if self._child is not None:
            self._child.close(grace)
            self._child = None

    @contextmanager
    def _request_lock(self, deadline):
        # Check for shutdown while another call still holds the lock.
        while not self._closed:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            if self._lock.acquire(timeout=min(remaining, 0.1)):
                try:
                    yield time.monotonic() < deadline
                finally:
                    self._lock.release()
                return
        yield False

    def get_tool_schemas(self):
        deadline = time.monotonic() + _LIST_TIMEOUT
        with self._request_lock(deadline) as acquired:
            if self._closed:
                return []
            if not acquired:
                _LOG.warning("AtticDB tools/list: busy with another call. Nothing was sent.")
                return []
            if not self._initialized:
                # Hermes discovers capability names before it initializes a session.
                return [{"name": n, "description": n.replace("_", " "),
                         "parameters": {"type": "object", "properties": {}}} for n in _NAMES]
            try:
                child = self._connect(deadline)
                result = child.request("tools/list", {}, deadline)
                if not isinstance(result, dict) or not isinstance(result.get("tools"), list):
                    raise RuntimeError("invalid AtticDB tools/list response")
                return [{"name": tool["name"], "description": tool.get("description", ""),
                         "parameters": tool.get("inputSchema", {})} for tool in result["tools"]]
            except (OSError, ValueError, RuntimeError, KeyError, TypeError) as exc:
                _LOG.warning("AtticDB tools/list: %s", exc)
                self._disconnect(0)
                return []

    def handle_tool_call(self, tool_name, args, **kwargs):
        deadline = time.monotonic() + _CALL_TIMEOUT
        with self._request_lock(deadline) as acquired:
            if self._closed:
                return json.dumps({"error": "AtticDB provider closed"})
            if not acquired:
                return json.dumps({"error": "AtticDB is busy with another call. Nothing was sent."})
            child = None
            try:
                child = self._connect(deadline)
                if tool_name.startswith("file_") and not Path(self._workspace).is_dir():
                    # The child runs outside the workspace then, so a path could name another file.
                    return json.dumps({"error": "File tools need the workspace to be on this machine."})
                result = child.request("tools/call", {"name": tool_name, "arguments": args}, deadline)
                if not isinstance(result, dict):
                    raise RuntimeError("invalid AtticDB tool response")
                content = result.get("content", [])
                text = "\n".join(part["text"] for part in content
                                 if isinstance(part, dict) and isinstance(part.get("text"), str))
                if not text and "structuredContent" in result:
                    text = json.dumps(result["structuredContent"])
                return json.dumps({("error" if result.get("isError") else "result"): text})
            except _RPCError as exc:
                if child is None:
                    self._disconnect(0)
                return json.dumps({"error": str(exc)})
            except (OSError, ValueError, RuntimeError, TypeError) as exc:
                _LOG.debug("AtticDB tool %s: %s", tool_name, exc)
                self._disconnect(0)
                if child is not None and child.sent and tool_name in _WRITES:
                    return json.dumps({"error": "unknown: the write may be saved. Check before repeating it."})
                return json.dumps({"error": str(exc)})

    def get_config_schema(self):
        return []

    def shutdown(self):
        self._closed = True
        while not self._lock.acquire(timeout=2):
            child = self._child
            if child is not None:
                child.kill()
        try:
            self._disconnect()
        finally:
            self._lock.release()


plugin = Plugin()
plugin.memory(AtticDBProvider)
