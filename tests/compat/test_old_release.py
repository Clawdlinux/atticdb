"""The last release before purge refuses a store that `atticdb purge` erased from.

Purge raises the MANIFEST to version 4 (design 0011, D124). v0.4.0 reads versions 2 and 3,
so it must refuse a purged store at open, before it reads a frame, and change no file.
The old release writes the store and forgets a record. This build purges it. Then the old
release must refuse it, and this build must still open it.

The old binary comes from the release page, pinned by URL and SHA256. It is cached in
`target/old-release`.

    ATTICDB_BIN=target/release/atticdb python3 -m pytest tests/compat
"""

import hashlib
import io
import json
import os
import platform
import shutil
import subprocess
import tarfile
import tempfile
import time
import urllib.request

import pytest

ROOT = os.path.join(os.path.dirname(__file__), "..", "..")
RELEASE = "v0.4.0"
URL = "https://github.com/Clawdlinux/atticdb/releases/download/{tag}/{asset}"
# From the release's SHA256SUMS.
ASSETS = {
    ("Linux", "x86_64"): ("atticdb-x86_64-unknown-linux-musl.tar.gz",
                          "d76b3affbbb3df964e73205b935ffa4fdd3accca7404f795075cc4a4d240bd17"),
    ("Linux", "aarch64"): ("atticdb-aarch64-unknown-linux-musl.tar.gz",
                           "2c8bd3c0aa213914a2f3e391fa0d338aaa0e4b933896c0c8d9d1de9495b48d96"),
    ("Darwin", "arm64"): ("atticdb-aarch64-apple-darwin.tar.gz",
                          "fbd89b3d98b2e93a9d83e30eec641d2797cd1890be2d7b1b2b1229ec3a6ee880"),
    ("Darwin", "x86_64"): ("atticdb-x86_64-apple-darwin.tar.gz",
                           "a2a26bbab9934356cb34b9c637748901baf8624b9d50a8433b7f40132571c4a6"),
}
TOKEN = "token-a-0123456789abcdefghijklmnopqrstuv"
SECRET = "secret-7f3e9a1c5b2d8e4f"


def old_release():
    """The old binary, downloaded once and checked against its pinned SHA256."""
    key = (platform.system(), platform.machine())
    if key not in ASSETS:
        pytest.skip(f"no {RELEASE} build for {key}")
    asset, digest = ASSETS[key]
    cache = os.path.join(ROOT, "target", "old-release", RELEASE)
    binary = os.path.join(cache, "atticdb")
    if os.path.exists(binary):
        return binary
    url = URL.format(tag=RELEASE, asset=asset)
    for attempt in range(3):
        try:
            with urllib.request.urlopen(url, timeout=60) as response:
                data = response.read()
            break
        except OSError as error:
            if attempt == 2:
                raise AssertionError(f"cannot download {url}: {error}") from error
            time.sleep(2 * (attempt + 1))
    got = hashlib.sha256(data).hexdigest()
    assert got == digest, f"{asset}: SHA256 {got}, want {digest}"
    os.makedirs(cache, exist_ok=True)
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        with archive.extractfile("atticdb") as source, open(binary + ".tmp", "wb") as out:
            out.write(source.read())
    os.chmod(binary + ".tmp", 0o755)
    os.replace(binary + ".tmp", binary)
    return binary


def run(*args, check=True):
    done = subprocess.run([str(arg) for arg in args], capture_output=True, text=True, timeout=120)
    if check:
        assert done.returncode == 0, f"{args}: {done.stderr}{done.stdout}"
    return done


def files(data):
    """Every file of `data`: its bytes and its modification time."""
    out = {}
    for name in sorted(os.listdir(data)):
        path = os.path.join(data, name)
        with open(path, "rb") as f:
            out[name] = (f.read(), os.stat(path).st_mtime_ns)
    return out


def found(data, text):
    return [name for name, (body, _) in files(data).items() if text.encode() in body]


@pytest.fixture
def short():
    """A folder for sockets: macOS caps a socket path at 104 bytes, and tmp_path is longer."""
    path = tempfile.mkdtemp(prefix="atticdb-old-", dir="/tmp")
    yield path
    shutil.rmtree(path, ignore_errors=True)


def test_the_last_release_before_purge_refuses_a_purged_store(tmp_path, short):
    old = old_release()
    new = os.path.abspath(os.environ.get("ATTICDB_BIN", os.path.join(ROOT, "target/release/atticdb")))
    assert run(old, "--version").stdout.strip() == "atticdb 0.4.0"
    config, token, data = tmp_path / "c.json", tmp_path / "token", tmp_path / "d"
    for path, body in [(config, json.dumps({"tenants": [{"name": "a", "token": TOKEN}]})), (token, TOKEN)]:
        path.write_text(body)
        path.chmod(0o600)
    data.mkdir(mode=0o700)

    # The old release writes the store, as a user's would be before the upgrade.
    socket = os.path.join(short, "s.sock")
    server = subprocess.Popen([old, "serve", "--config", config, "--data-dir", data, "--listen", "none",
                               "--unix-socket", socket], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    try:
        deadline = time.monotonic() + 30
        while not os.path.exists(socket):
            assert server.poll() is None, f"old serve exited: {server.stderr.read()}"
            assert time.monotonic() < deadline, "old serve never made its socket"
            time.sleep(0.05)
        flags = ["--url", f"unix://{socket}", "--token-file", token, "--agent", "a", "--session", "s"]
        run(old, "append", *flags, "--content", "kept")
        appended = json.loads(run(old, "append", *flags, "--content", SECRET).stdout)
        run(old, "forget", "lsns", *flags[:4], "--lsns", appended["lsn"])
    finally:
        server.terminate()
        server.wait(timeout=30)
    assert found(data, SECRET), "the forget left the bytes"

    purged = run(new, "purge", "--data-dir", data)
    assert "purged 1 record in 1 segment." in purged.stdout, purged.stdout
    assert not found(data, SECRET), "the purge erased them"

    # The old release refuses the store at open, and changes no file.
    before = files(data)
    for args in (["verify", "--data-dir", data], ["dump", "--data-dir", data],
                 ["serve", "--config", config, "--data-dir", data, "--listen", "none",
                  "--unix-socket", os.path.join(short, "old.sock")]):
        refused = run(old, *args, check=False)
        message = refused.stderr + refused.stdout
        assert refused.returncode != 0, f"{args[0]}: the old release opened a purged store: {message}"
        assert "invalid metadata magic, version, or CRC" in message, f"{args[0]}: {message}"
        assert files(data) == before, f"{args[0]}: the old release changed the store"
    # This build still opens it.
    assert "manifest_version=4" in run(new, "verify", "--data-dir", data).stdout.splitlines()
