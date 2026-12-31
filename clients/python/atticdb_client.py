"""An atticdb client. Standard library only.

Writes follow the outcome rule: a call returns a `committed` receipt, raises
`NotCommitted` when nothing was written, or raises `OutcomeUnknown` when the write may
be saved. Only `committed` replaces `unknown`, as in `crates/atticdb/src/outcome.rs`.
"""

import http.client
import io
import ipaddress
import json
import random
import re
import secrets
import socket
import ssl
import threading
import time
import urllib.parse
from email.utils import parsedate_to_datetime

FIRST_BACKOFF = 0.05
MAX_BACKOFF = 2.0
# Time kept for the request itself: no attempt connects or sends with less left.
MIN_ATTEMPT = 2.0
# A page holds up to 8 MiB of keys, agents, content and meta, and JSON escapes a byte
# to at most 6. Fixed fields of up to 4,096 items and a 6 KiB `next` fit in 1 MiB.
MAX_RESPONSE = 6 * (8 << 20) + (1 << 20)
# Receipt fields per write. The last one is missing when the server had no receipt.
RECEIPT = ("deduplicated", "txn", "first_lsn", "last_lsn", "seqs")
FACT_RECEIPT = ("deduplicated", "lsn", "txn")


class Error(Exception):
    """A request failed. Messages never hold the token."""


class NotCommitted(Error):
    """Nothing was written. Calling again is safe."""


class Conflict(NotCommitted):
    """A fact write's `if_lsn` did not match the key's current LSN. Nothing was written."""


class Unauthorized(NotCommitted):
    """Check the bearer token."""


class HTTP402(NotCommitted):
    """The server refused this request with HTTP 402."""


class TooLarge(NotCommitted):
    """The server refused this request with HTTP 413."""


class RateLimited(NotCommitted):
    """The next attempt would exceed the retry deadline."""


REFUSALS = {401: Unauthorized, 402: HTTP402, 413: TooLarge, 429: RateLimited}


class OutcomeUnknown(Error):
    """The write may be saved. Call again with `resume=` this error to settle it."""


def _query(**params):
    return urllib.parse.urlencode({k: v for k, v in params.items() if v is not None})


def _left(deadline):
    left = deadline - time.monotonic()
    if left <= 0:
        raise TimeoutError("deadline passed")
    return left


def _connect(family, address, deadline):
    sock = socket.socket(family, socket.SOCK_STREAM)
    try:
        sock.settimeout(_left(deadline))
        sock.connect(address)
    except BaseException:
        sock.close()
        raise
    return sock


def _connect_tcp(host, port, deadline, tls=None):
    """Share the connect budget across addresses and the TLS handshake."""
    error = OSError(f"{host} has no address")
    infos = socket.getaddrinfo(host, port, type=socket.SOCK_STREAM)
    for *_, address in infos:
        if tls is None and not ipaddress.ip_address(address[0]).is_loopback:
            raise OSError(f"{address[0]} is not loopback; http sends the token in cleartext")
    for family, _, _, _, address in infos:
        try:
            sock = _connect(family, address, deadline)
        except OSError as failed:
            error = failed
            continue
        if tls is None:
            return sock
        with sock:
            sock.settimeout(_left(deadline))
            return tls.wrap_socket(sock, server_hostname=host)
    raise error


def _retry_after(value):
    if not value:
        return 0
    if value.isascii() and value.isdigit():
        return float(value)
    # Older email parsers can raise non-parse exceptions on malformed dates.
    if not re.fullmatch(r"[A-Za-z]{3}, \d\d [A-Za-z]{3} \d{4} \d\d:\d\d:\d\d GMT", value):
        return 0
    try:
        return max(0, parsedate_to_datetime(value).timestamp() - time.time())
    except (TypeError, ValueError, OverflowError, OSError):
        return 0


class _Reader(io.RawIOBase):
    """Bound each socket read inside HTTPResponse by the original deadline."""

    def __init__(self, sock, deadline):
        self.sock, self.deadline = sock, deadline

    def makefile(self, mode):
        return io.BufferedReader(self, 1 << 16)

    def readable(self):
        return True

    def readinto(self, buffer):
        self.sock.settimeout(_left(self.deadline))
        return self.sock.recv_into(buffer)


def _u32(text):
    if not (text.isascii() and text.isdigit() and int(text) < 1 << 32):
        raise ValueError("url must be vsock://<cid>:<port>, each 0 to 2^32 - 1")
    return int(text)


class Client:
    """Talks over HTTPS, loopback HTTP, a Unix socket or vsock."""

    def __init__(self, url, token, retry_deadline=30.0):
        if not (token.isascii() and token.isprintable()):
            raise ValueError("token must be printable ASCII")
        self._url, self._token, self.retry_deadline = url, token, retry_deadline
        # Each thread keeps its own read connection, so threads never share a socket.
        self._kept = threading.local()
        parts = urllib.parse.urlsplit(url)
        self._host = "localhost"
        if parts.scheme == "unix" and not parts.netloc and parts.path.startswith("/"):
            self._connect = lambda deadline: _connect(socket.AF_UNIX, parts.path, deadline)
        elif parts.scheme == "vsock":
            # vsock ports are 32 bits, so urlsplit's TCP port parsing does not apply.
            cid, _, port = parts.netloc.partition(":")
            address = (_u32(cid), _u32(port))
            if not hasattr(socket, "AF_VSOCK"):
                raise ValueError("vsock:// needs socket.AF_VSOCK, which this platform lacks")
            self._connect = lambda deadline: _connect(socket.AF_VSOCK, address, deadline)
        elif parts.scheme in ("https", "http") and parts.hostname:
            if parts.username is not None or parts.path not in ("", "/") or parts.query or parts.fragment:
                raise ValueError("use only the server origin, e.g. https://example.org, without a path or credentials")
            host = parts.hostname.encode("idna").decode()
            tls = ssl.create_default_context() if parts.scheme == "https" else None
            if tls is None and host not in ("127.0.0.1", "localhost", "::1"):
                raise ValueError("http sends the token in cleartext; use loopback or https")
            port = parts.port or (443 if tls else 80)
            self._host = f"[{host}]:{port}" if ":" in host else f"{host}:{port}"
            self._connect = lambda deadline: _connect_tcp(host, port, deadline, tls)
        else:
            raise ValueError("use https, loopback http, unix or vsock")

    def __repr__(self):
        return f"Client({self._url!r})"

    def append(self, agent, session, turns, idem_key=None, resume=None):
        """Appends turns as one batch. Returns the receipt, with `receipt_missing` true
        when the write is durable but the server could not rebuild its receipt.

        `resume` takes an `OutcomeUnknown` from an earlier call with the same turns. Its
        key replaces `idem_key`, and the call starts at unknown: only `committed`
        settles it, never `not_committed`."""
        body = {"agent": agent, "session": session, "turns": turns}
        return self._write("/v1/append", body, idem_key, resume, RECEIPT)

    def fact_put(self, key, content, meta=None, agent=None, if_lsn=None, idem_key=None,
                 resume=None):
        """Stores `content` as the key's current value. With `if_lsn` the write happens
        only if the key's current LSN matches, 0 meaning no current value. A mismatch
        raises `Conflict`. Retries and `resume` work as for `append`."""
        body = {"key": key, "content": content, "meta": meta, "agent": agent, "if_lsn": if_lsn}
        return self._write("/v1/facts/put", body, idem_key, resume, FACT_RECEIPT)

    def fact_delete(self, key, agent=None, if_lsn=None, idem_key=None, resume=None):
        """Writes a tombstone: the key then has no current value."""
        body = {"key": key, "agent": agent, "if_lsn": if_lsn}
        return self._write("/v1/facts/delete", body, idem_key, resume, FACT_RECEIPT)

    def _write(self, target, body, idem_key, resume, receipt):
        key = secrets.token_hex(16) if idem_key is None else idem_key
        key = resume.idem_key if resume else key
        body = {**{k: v for k, v in body.items() if v is not None}, "idem_key": key}
        try:
            body = json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode()
        except UnicodeEncodeError:
            if resume:
                raise resume from None
            error = NotCommitted("not_committed: request contains a lone surrogate")
            error.idem_key = key
            raise error from None
        deadline = time.monotonic() + self.retry_deadline
        state, backoff, reasons = "unknown" if resume else None, FIRST_BACKOFF, []
        while True:
            sent, status, reply, detail = self._attempt("POST", target, body, deadline)
            # Every distinct reason, in order: the last alone depends on timing.
            reasons += [] if detail in reasons else [detail]
            detail = "; ".join(reasons)
            # A failed connect sent nothing. A transport error or a malformed reply is unclear.
            outcome = (reply or {}).get("outcome") if sent else "not_committed"
            if outcome == "committed":
                missing = receipt[-1] not in reply
                return {**dict.fromkeys(receipt), **reply, "receipt_missing": missing}
            unclear = state == "unknown" or outcome != "not_committed"
            state = "unknown" if unclear else "not_committed"
            after = reply["retry_after"] if status == 429 else 0
            if (state == "not_committed" and sent and status != 429) or (
                time.monotonic() + max(after, backoff) + MIN_ATTEMPT > deadline
            ):
                if state == "unknown":
                    error = OutcomeUnknown(f"unknown: the write may be saved ({detail})")
                else:
                    kind = REFUSALS.get(status, NotCommitted)
                    if reply and reply.get("error") == "conflict":
                        kind = Conflict
                    error = kind(f"not_committed: nothing was written ({detail})")
                error.idem_key = key
                raise error
            time.sleep(max(after, random.uniform(backoff / 2, backoff)))
            backoff = min(backoff * 2, MAX_BACKOFF)

    def window(self, agent, session, last=None, since_seq=None, limit=None, max_bytes=None):
        """Reads a session window: pass `last`, or `since_seq` with an optional `limit`."""
        query = _query(agent=agent, session=session, last=last, since_seq=since_seq,
                       limit=limit, max_bytes=max_bytes)
        page = self._read(f"/v1/window?{query}", (200,))
        rows = page["turns"]
        if page["truncated"] and not rows:
            raise Error("No turn fits in this window. Increase max_bytes and retry.")
        full = len(rows) == min(limit if limit is not None else 1000, 1000)
        more = since_seq is not None and rows and (page["truncated"] or full)
        page["next"] = rows[-1]["seq"] + 1 if more else None
        return page

    def export(self, after=None, max_bytes=None):
        """Read 1 Markdown page. Pass `next` as `after` until it is None."""
        cursor = {k if k in ("at", "skip", "offset") else "after_" + k: v
                  for k, v in (after or {}).items()}
        query = _query(format="markdown", max_bytes=max_bytes, **cursor)
        return self._read(f"/v1/export?{query}", (200,))

    def fact_get(self, key):
        """Returns the key's current value, or None when it has none."""
        return self._read(f"/v1/facts/get?{_query(key=key)}", (200,))["fact"]

    def fact_history(self, key, max_bytes=None):
        """Returns `{"revisions", "truncated"}`, newest first, tombstones included."""
        return self._read(f"/v1/facts/history?{_query(key=key, max_bytes=max_bytes)}", (200,))

    def fact_list(self, prefix="", after=None, limit=None, max_bytes=None):
        """Returns `{"facts", "next"}` in key order. Pass `next` as `after` until it is None."""
        query = _query(prefix=prefix, after=after, limit=limit, max_bytes=max_bytes)
        return self._read(f"/v1/facts/list?{query}", (200,))

    def search(self, query, limit=None, before=None, max_bytes=None, order=None, kind=None):
        """Returns `{"hits", "next"}`: turns and current facts holding every word of
        `query`, newest first. Pass `next` as `before` for the next page.
        `order="relevance"` ranks hits instead, with `next` null. Unset sends no `order`.
        A ranked page puts current facts first. `kind="fact"` or `"turn"` keeps 1 kind."""
        query = _query(q=query, limit=limit, before=before, max_bytes=max_bytes, order=order, kind=kind)
        return self._read(f"/v1/search?{query}", (200,))

    def health(self):
        """Returns `{"status", "instance", "version"}`. A poisoned server answers too, with 503."""
        return self._read("/healthz", (200, 503))

    def _read(self, target, ok):
        deadline = time.monotonic() + self.retry_deadline
        backoff = FIRST_BACKOFF
        while True:
            status, reply, detail = self._read_kept(target, deadline)
            if status in ok:
                return reply
            delay = max(reply["retry_after"], backoff) if status == 429 else 0
            if not delay or time.monotonic() + delay + MIN_ATTEMPT > deadline:
                raise REFUSALS.get(status, Error)(f"GET {target.partition('?')[0]} failed ({detail})")
            time.sleep(delay)
            backoff = min(backoff * 2, MAX_BACKOFF)

    def _read_kept(self, target, deadline):
        """A GET on this thread's kept connection, opened on first use. Reads repeat safely,
        so if the server closed it, the request goes once more on a new one. Writes never
        use it: a write on a closed connection could not tell lost from landed.
        Returns (status, reply, detail)."""
        for fresh in (False, True):
            sock = getattr(self._kept, "sock", None)
            if sock is None or fresh:
                self.close()
                if time.monotonic() > deadline - MIN_ATTEMPT:
                    return None, None, "less than 2 s left before the deadline"
                try:
                    sock = self._kept.sock = self._connect(deadline - MIN_ATTEMPT)
                except OSError as error:
                    return None, None, f"connect failed: {error}"
            try:
                status, reply, keep = self._exchange(sock, "GET", target, None, deadline, True)
            except (OSError, ValueError, http.client.HTTPException) as error:
                self.close()
                if fresh:
                    return None, None, f"{type(error).__name__}: {error}"
                continue
            if not keep:
                self.close()
            if not isinstance(reply, dict):
                return None, None, "malformed response"
            error = ": ".join(str(reply[k]) for k in ("error", "message") if k in reply)
            return status, reply, f"{status} {error}".strip()
        return None, None, "unreachable"

    def close(self):
        """Closes this thread's kept read connection, if any."""
        sock = getattr(self._kept, "sock", None)
        self._kept.sock = None
        if sock is not None:
            sock.close()

    def _attempt(self, method, target, body, deadline):
        """One request on a new connection, all by `deadline`. Nothing is sent unless
        2 s are left before connecting and before sending. Returns
        (sent, status, reply, detail)."""
        late = False, None, None, "less than 2 s left before the deadline"
        if time.monotonic() > deadline - MIN_ATTEMPT:
            return late
        try:
            sock = self._connect(deadline - MIN_ATTEMPT)
        except OSError as error:
            return False, None, None, f"connect failed: {error}"
        with sock:
            if time.monotonic() > deadline - MIN_ATTEMPT:
                return late
            try:
                status, reply, _ = self._exchange(sock, method, target, body, deadline)
            except (OSError, ValueError, http.client.HTTPException) as error:
                return True, None, None, f"{type(error).__name__}: {error}"
        if not isinstance(reply, dict):
            return True, None, None, "malformed response"
        error = ": ".join(str(reply[k]) for k in ("error", "message") if k in reply)
        return True, status, reply, f"{status} {error}".strip()

    def _exchange(self, sock, method, target, body, deadline, keep=False):
        """Sends one request and reads a bounded response by `deadline`.
        Returns the status, the JSON reply, and whether the connection may be reused."""
        connection = "keep-alive" if keep else "close"
        head = f"{method} {target} HTTP/1.1\r\nHost: {self._host}\r\nConnection: {connection}\r\n"
        head += f"Authorization: Bearer {self._token}\r\n"
        if body is not None:
            head += f"Content-Type: application/json\r\nContent-Length: {len(body)}\r\n"
        sock.settimeout(_left(deadline))
        sock.sendall(head.encode() + b"\r\n" + (body or b""))
        with http.client.HTTPResponse(_Reader(sock, deadline), method=method) as response:
            response.begin()
            status = response.status
            keep = keep and not response.will_close
            if response.chunked:
                data = response.read(MAX_RESPONSE + 1)
                if len(data) > MAX_RESPONSE:
                    raise ValueError("response too large")
            else:
                lengths = response.headers.get_all("Content-Length", [])
                if len(lengths) != 1 or response.length is None or response.length > MAX_RESPONSE:
                    raise ValueError("response without one valid Content-Length")
                data = response.read()
            after = response.getheader("Retry-After")
        try:
            reply = json.loads(data)
        except ValueError:
            if status not in REFUSALS:
                raise
            reply = {"error": data.decode(errors="replace").strip()}
        # Some HTTP refusals arrive before the store sees the request.
        if status in REFUSALS and isinstance(reply, dict):
            reply.setdefault("outcome", "not_committed")
            if status == 429:
                reply["retry_after"] = _retry_after(after)
        return status, reply, keep
