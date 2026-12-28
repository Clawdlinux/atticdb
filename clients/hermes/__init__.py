"""AtticDB's local memory provider for Hermes Agent."""

import contextvars
from contextlib import suppress
import json
import logging
import os
from pathlib import Path
import queue
import shutil
import subprocess
import threading
import time

from hermes_sdk import Plugin
from hermes_sdk.memory import MemoryProvider

_LOG = logging.getLogger(__name__)
_NAMES = ("fact_get", "fact_history", "fact_list", "fact_set", "file_get",
          "file_ref", "memory_append", "memory_recent", "memory_search")
_INSTALL = "Install AtticDB: https://github.com/Clawdlinux/atticdb#install"

def _binary():
    found = shutil.which("atticdb")
    if found:
        return found
    local = Path.home() / ".local" / "bin" / "atticdb"
    if os.name == "nt" and not local.is_file():
        local = local.with_suffix(".exe")
    return str(local) if local.is_file() and os.access(local, os.X_OK) else None

def _workspace():
    context = {var.name: value for var, value in contextvars.copy_context().items()}
    session = context.get("HERMES_SESSION_CWD")
    if isinstance(session, str) and session.strip():
        candidate = Path(session.strip()).expanduser()
        if candidate.is_dir():
            return str(candidate)
    state = context.get("hermes_scope_state")
    policy = getattr(getattr(state, "state", None), "terminal", None)
    if policy is not None and not isinstance(policy, dict):
        policy = policy.resolve() if callable(getattr(policy, "resolve", None)) else None
    terminal = os.environ.get("TERMINAL_CWD", "") if policy is None else policy.get("TERMINAL_CWD", "")
    if isinstance(terminal, str) and terminal.strip():
        candidate = Path(terminal.strip()).expanduser()
        if candidate.is_dir():
            return str(candidate)
    return os.getcwd()

def _read(pipe, output=None):
    try:
        for line in iter(pipe.readline if output is not None else lambda: pipe.read(65536), ""):
            if output is not None: output.put(line)
    finally:
        if output is not None: output.put(None)
        pipe.close()

class _RPCError(RuntimeError): pass

class _MCP:
    def __init__(self, binary, cwd):
        self.process = subprocess.Popen(
            [binary, "mcp"], cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, encoding="utf-8", errors="replace", bufsize=1,
        )
        self.lines = queue.Queue()
        self.id = 0
        threading.Thread(target=_read, args=(self.process.stdout, self.lines), daemon=True).start()
        threading.Thread(target=_read, args=(self.process.stderr,), daemon=True).start()

    def send(self, message):
        if self.process.poll() is not None:
            raise RuntimeError("AtticDB MCP child exited")
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()

    def request(self, method, params, deadline):
        self.id += 1
        ident = self.id
        self.send({"jsonrpc": "2.0", "id": ident, "method": method, "params": params})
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
            if not isinstance(message, dict): raise RuntimeError("invalid AtticDB MCP response")
            if message.get("id") != ident or "method" in message:
                continue
            if "error" in message:
                error = message["error"]
                raise _RPCError(error.get("message", str(error)) if isinstance(error, dict) else str(error))
            if "result" not in message: raise RuntimeError("invalid AtticDB MCP response")
            return message["result"]

    def close(self, grace=2):
        if self.process.stdin:
            with suppress(OSError):
                self.process.stdin.close()
        try:
            self.process.wait(timeout=grace)
        except subprocess.TimeoutExpired:
            self.process.terminate()
            try:
                self.process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                self.process.kill()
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
        if self._child is not None: self.shutdown()
        self._closed = False
        self._initialized = True
        self._block = ""
        try:
            self._workspace = str(kwargs.get("cwd") or _workspace())
            binary = _binary()
            if not binary: raise RuntimeError("atticdb not found")
            hook = subprocess.run(
                [binary, "hook", "session-start"], input=json.dumps({"cwd": self._workspace}),
                capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=5,
            )
            if hook.returncode: raise RuntimeError("session-start exited nonzero")
            line = next((line for line in hook.stdout.splitlines() if line.strip()), "")
            data = json.loads(line)
            block = data.get("additionalContext") if isinstance(data, dict) else None
            if not isinstance(block, str) or not block: raise RuntimeError("session-start returned no block")
            self._block = block
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
            _LOG.debug("AtticDB session-start: %s", exc)

    def system_prompt_block(self):
        return self._block

    def _connect(self, deadline):
        if self._child is not None:
            if self._child.process.poll() is not None: raise RuntimeError("AtticDB MCP child exited")
            return self._child
        binary = _binary()
        if not binary: raise RuntimeError("atticdb not found")
        self._child = _MCP(binary, self._workspace or _workspace())
        self._child.request("initialize", {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "hermes", "version": "1.1.2"},
        }, deadline)
        self._child.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        return self._child

    def _failed(self, grace=0):
        if self._child is not None:
            self._child.close(grace)
            self._child = None

    def get_tool_schemas(self):
        if not self._initialized:
            # Hermes discovers capability names before it initializes a session.
            return [{"name": n, "description": n.replace("_", " "),
                     "parameters": {"type": "object", "properties": {}}} for n in _NAMES]
        if self._closed: return []
        with self._lock:
            try:
                deadline = time.monotonic() + 30
                child = self._connect(deadline)
                result = child.request("tools/list", {}, deadline)
                if not isinstance(result, dict) or not isinstance(result.get("tools"), list):
                    raise RuntimeError("invalid AtticDB tools/list response")
                return [{"name": tool["name"], "description": tool.get("description", ""),
                         "parameters": tool.get("inputSchema", {})} for tool in result["tools"]]
            except (OSError, ValueError, RuntimeError, KeyError, TypeError) as exc:
                _LOG.debug("AtticDB tools/list: %s", exc)
                self._failed()
                return []

    def handle_tool_call(self, tool_name, args, **kwargs):
        with self._lock:
            try:
                deadline = time.monotonic() + 30
                child = self._connect(deadline)
                result = child.request("tools/call", {"name": tool_name, "arguments": args}, deadline)
                if not isinstance(result, dict): raise RuntimeError("invalid AtticDB tool response")
                content = result.get("content", [])
                text = "\n".join(part["text"] for part in content
                                 if isinstance(part, dict) and isinstance(part.get("text"), str))
                if not text and "structuredContent" in result: text = json.dumps(result["structuredContent"])
                return json.dumps({("error" if result.get("isError") else "result"): text})
            except _RPCError as exc:
                return json.dumps({"error": str(exc)})
            except (OSError, ValueError, RuntimeError, TypeError) as exc:
                _LOG.debug("AtticDB tool %s: %s", tool_name, exc)
                self._failed()
                return json.dumps({"error": str(exc)})

    def get_config_schema(self):
        return []

    def shutdown(self):
        self._closed = True
        with self._lock:
            self._failed(2)
plugin = Plugin()
plugin.memory(AtticDBProvider)
