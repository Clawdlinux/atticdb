"""Trace records and the object model that every adapter shares.

The context window is a cache over the trajectory, which acts as the durable log.
Objects are what tool outputs put in context: a file version as shown, a URL, or
another output. An access is 1 tool output, or 1 later action that names an object.
README.md states the rules. This module is the only place that applies them.
"""

from __future__ import annotations

import hashlib
import json
from collections import Counter
from dataclasses import dataclass


def tokens(text: str) -> int:
    """Characters / 4, at least 1."""
    return max(1, len(text) // 4)


class Decimal(str):
    """A JSON decimal as it was written. A float would round 2 different values to 1."""


def canonical(value) -> str:
    """`value` as JSON with sorted keys and no spaces, and each decimal as written."""
    if isinstance(value, dict):
        return "{" + ",".join(f"{json.dumps(k)}:{canonical(value[k])}" for k in sorted(value)) + "}"
    if isinstance(value, list):
        return "[" + ",".join(map(canonical, value)) + "]"
    return str(value) if isinstance(value, Decimal) else json.dumps(value)


def normalize(text: str) -> str:
    """The form a key hashes under --normalize: canonical JSON when the text parses as
    JSON, else every run of whitespace as 1 space. See README.md."""
    try:
        return canonical(json.loads(text, parse_float=Decimal))
    except (ValueError, RecursionError):
        return " ".join(text.split())


# Why a reference counts as a use. *_span means the referenced view holds the exact text
# or lines the edit names. See README.md.
REF_KINDS = ("edit_span", "edit", "line_span", "line", "run", "git", "path")
EDITS = ("edit_span", "edit", "line_span", "line")


@dataclass(frozen=True)
class Access:
    obj: str  # hashed key
    tokens: int  # the object's size, fixed at its first access
    kind: str  # "file", "url" or "output"
    first: bool  # the first access to the object: a compulsory miss
    ref: bool  # a later action named the object. False for a tool output.
    sub: str = ""  # "first", "reread", or 1 of REF_KINDS for a reference


@dataclass
class View:
    obj: str
    lines: tuple[int, int] | None  # first and last line number shown
    text: str  # the shown text without line numbers, to match edit targets
    shown: str = ""  # the body as shown, kept only for labeling sheets


class TraceBuilder:
    """Turns 1 trajectory's tool outputs and actions into accesses."""

    def __init__(self, traj: str, salt: str = "ctxcache-v1", keep_text: bool = False, normalize: bool = False):
        self.traj, self.salt = traj, salt
        # Keys hash normalize(body) instead of body. Sizes still come from the body shown.
        self.norm = normalize
        # Labeling sheets need the text behind each reference. Off by default, so a
        # normal run never holds content past the access it hashes.
        self.keep_text = keep_text
        self.action = ""  # the action being processed, set by the adapter
        self.notes: dict[int, dict] = {}  # access index -> {"view", "action"}, when keep_text
        self.url_text: dict[str, str] = {}
        self.accesses: list[Access] = []
        self.version: dict[str, int] = {}  # path -> writes seen so far
        self.world = 0  # writes so far, over all paths
        self.views: dict[tuple[str, int], list[View]] = {}  # newest last
        self.urls: dict[str, str] = {}  # url -> newest object
        self.size: dict[str, int] = {}
        self.stats: Counter = Counter()

    def key(self, *parts) -> str:
        h = hashlib.sha256(self.salt.encode())
        for p in (self.traj, *parts):
            h.update(b"\0" + str(p).encode("utf-8", "surrogatepass"))
        return h.hexdigest()[:16]

    def _body(self, body: str) -> str:
        return normalize(body) if self.norm else body

    def _access(self, obj: str, kind: str, size: int, ref: bool, sub: str = "") -> None:
        first = obj not in self.size
        if first:
            self.size[obj] = size
        sub = "first" if first else (sub if ref else "reread")
        self.accesses.append(Access(obj, self.size[obj], kind, first, ref, sub))

    def read_file(self, path: str, body: str, lines=None, text: str | None = None) -> str:
        """A tool output that shows `path` at its current version. `body` is the shown
        text without tool chrome, so the same lines shown twice are the same object.
        The size comes from `body`, and so does the key, or from its normalized form."""
        v = self.version.setdefault(path, 0)
        obj = self.key("file", path, v, self._body(body))
        self._access(obj, "file", tokens(body), ref=False)
        views = [w for w in self.views.get((path, v), []) if w.obj != obj]
        views.append(View(obj, lines, body if text is None else text, body if self.keep_text else ""))
        self.views[(path, v)] = views
        return obj

    def read_url(self, url: str, request: str, body: str) -> str:
        obj = self.key("url", url, request, self._body(body))
        self._access(obj, "url", tokens(body), ref=False)
        self.urls[url] = obj
        if self.keep_text:
            self.url_text[obj] = body
        return obj

    def output(self, tool: str, request: str, body: str) -> str:
        """Any other tool output. The same request and text with no write in between
        is the same object, so an unchanged rerun counts as a re-read."""
        obj = self.key("output", tool, request, self._body(body), self.world)
        self._access(obj, "output", tokens(body), ref=False)
        return obj

    def use(self, path: str, how: str = "path", line: int | None = None, end: int | None = None,
            text: str | None = None) -> bool:
        """An action names `path` without reading it. That references a view of the current
        version: the newest that shows `line`, or else the newest that contains all of `text`,
        or else its longest line. Otherwise the newest view. With no view of the current
        version there is nothing to reference. `how` is "edit", "line", "run", "git" or
        "path". An edit or line reference whose view holds its exact span becomes *_span."""
        views = self.views.get((path, self.version.get(path, 0)))
        if not views:
            self.stats["refs_without_view"] += 1
            return False
        pick = _pick(views, line, text)
        sub = how
        if how == "edit" and text and text in pick.text:
            sub = "edit_span"
        elif how == "line" and line is not None and pick.lines:
            sub = "line_span" if pick.lines[0] <= line and (end or line) <= pick.lines[1] else "line"
        self._access(pick.obj, "file", 0, ref=True, sub=sub)
        if self.keep_text:
            self.notes[len(self.accesses) - 1] = {"view": pick.shown, "action": self.action}
        return True

    def use_url(self, url: str) -> bool:
        obj = self.urls.get(url)
        if obj is not None:
            self._access(obj, "url", 0, ref=True, sub="path")
            if self.keep_text:
                self.notes[len(self.accesses) - 1] = {"view": self.url_text.get(obj, ""), "action": self.action}
        return obj is not None

    def write(self, path: str) -> None:
        """An edit, create, delete or move. The old version is dead after it."""
        self.version[path] = self.version.get(path, 0) + 1
        self.world += 1
        self.stats["writes"] += 1

    def known(self) -> set[str]:
        return set(self.version)


def _pick(views: list[View], line: int | None, text: str | None) -> View:
    newest_first = views[::-1]
    if line is not None:
        return next((w for w in newest_first if w.lines and w.lines[0] <= line <= w.lines[1]), views[-1])
    if text:
        # An edit's old text appears verbatim in the file, so a view that shows it holds all of it.
        match = next((w for w in newest_first if text in w.text), None)
        longest = max((part.strip() for part in text.split("\n")), key=len)
        if match is None and len(longest) >= 4:
            match = next((w for w in newest_first if longest in w.text), None)
        if match is not None:
            return match
    return views[-1]


def check(accesses: list[Access]) -> None:
    """Raises ValueError unless first flags and sizes are consistent per object."""
    size: dict[str, int] = {}
    for t, a in enumerate(accesses):
        if (a.obj not in size) != a.first:
            raise ValueError(f"access {t}: first={a.first} does not match the object's history")
        if a.first and a.ref:
            raise ValueError(f"access {t}: a reference cannot be a first access")
        if size.setdefault(a.obj, a.tokens) != a.tokens:
            raise ValueError(f"access {t}: object size changed")
        if a.tokens < 1:
            raise ValueError(f"access {t}: tokens must be at least 1")
        want = ("first",) if a.first else (REF_KINDS if a.ref else ("reread",))
        if a.sub and a.sub not in want:
            raise ValueError(f"access {t}: subtype {a.sub!r} does not fit the access")


def dump(traj: str, accesses: list[Access], out) -> None:
    for t, a in enumerate(accesses):
        line = {"traj": traj, "t": t, "obj": a.obj, "tokens": a.tokens, "kind": a.kind, "first": a.first, "ref": a.ref,
                "sub": a.sub}
        out.write(json.dumps(line) + "\n")


def load(lines) -> dict[str, list[Access]]:
    """Reads trace lines, groups them by trajectory in `t` order, and checks them."""
    rows: dict[str, list[tuple[int, Access]]] = {}
    for line in lines:
        if not line.strip():
            continue
        o = json.loads(line)
        a = Access(o["obj"], int(o["tokens"]), o["kind"], bool(o["first"]), bool(o.get("ref", False)), o.get("sub", ""))
        rows.setdefault(str(o["traj"]), []).append((int(o["t"]), a))
    out = {}
    for traj, items in rows.items():
        items.sort(key=lambda x: x[0])
        out[traj] = [a for _, a in items]
        check(out[traj])
    return out
