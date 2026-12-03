import asyncio
import os
import sqlite3
import tempfile
import zlib
from pathlib import Path

import pytest

from research import retry_residue_eval as rr


@pytest.fixture
def short_tmp(monkeypatch):
    # The store's Unix socket path must fit in 104 bytes. macOS runners have a long TMPDIR.
    base = tempfile.gettempdir()
    if len(base) > 40:
        base = tempfile.mkdtemp(prefix="rr-t-", dir="/tmp")
    monkeypatch.setattr(tempfile, "tempdir", base)


def test_scans_see_raw_and_deflated_markers(tmp_path):
    mark = rr.marker()
    raw = tmp_path / "a" / "b.log"
    raw.parent.mkdir()
    raw.write_bytes(b"x" * 10 + mark.encode() + b"y")
    packer = zlib.compressobj(wbits=-15)
    deflated = packer.compress(f"{mark} {rr.FILLER}".encode()) + packer.flush()
    (tmp_path / "seg.zdb").write_bytes(os.urandom(300) + deflated + b"\0" * 4096)
    (tmp_path / "other").write_bytes(b"nothing here")
    assert rr.scan(tmp_path, {"m": mark}) == {"m": ["a/b.log"]}
    assert rr.inflate_scan(tmp_path, {"m": mark}) == {"m": ["seg.zdb"]}


def test_sqlite_retry_needs_a_unique_op_id():
    with tempfile.TemporaryDirectory() as root:
        plain = rr.sqlite_retry(Path(root), unique_op_id=False)
    with tempfile.TemporaryDirectory() as root:
        unique = rr.sqlite_retry(Path(root), unique_op_id=True)
    assert plain == {"stored": 2, "said_duplicate": False, "history": None, "deliberate": 2}
    assert unique == {"stored": 1, "said_duplicate": True, "history": None, "deliberate": 2}


def test_sqlite_vacuum_drops_deleted_bytes():
    with tempfile.TemporaryDirectory() as root:
        written, deleted, vacuumed = rr.sqlite_residue(Path(root))
    assert all(written["api"].values()) and all(written["disk"].values())
    assert not any(deleted["api"].values())
    secure = sqlite3.connect(":memory:").execute("PRAGMA secure_delete").fetchone()[0]
    if secure == 0:
        assert all(deleted["disk"].values())
    assert not any(vacuumed["disk"].values())


def test_summary_counts_runs_per_cell():
    retry = [{"eval": "retry", "system": "sqlite", "cell": "INSERT", "run": i,
              **rr.retry_row(1 + i % 2, False, deliberate=2)} for i in range(3)]
    files = {"short_a": ["f"], "short_b": [], "long": []}
    residue = [{"eval": "residue", "system": "sqlite", "step": "DELETE", "run": i,
                "api": {"short_a": False, "short_b": False, "long": False},
                "disk": files if i else {k: [] for k in files}, "inflated": {"long": []}} for i in range(3)]
    summary = rr.summarize(retry + residue)
    assert summary["retry"] == [{"system": "sqlite", "cell": "INSERT", "one_copy": "2/3", "copies": [1, 2],
                                 "said_duplicate": "0/3", "history_one": "-", "deliberate_two": "3/3"}]
    [row] = summary["residue"]
    assert (row["short_disk"], row["short_api"], row["long_disk"]) == ("2/3", "0/3", "0/3")
    assert "| sqlite: INSERT | 2/3 | 0/3 | - | 3/3 |" in rr.markdown(summary)


@pytest.mark.skipif(not os.getenv("ATTICDB_BIN"), reason="set ATTICDB_BIN to run AtticDB")
def test_atticdb_op_id_and_purge(short_tmp):
    binary = str(Path(os.environ["ATTICDB_BIN"]).resolve(strict=True))
    for tool in ("memory_append", "fact_set"):
        once = asyncio.run(rr.atticdb_retry(binary, tool, with_op_id=True))
        twice = asyncio.run(rr.atticdb_retry(binary, tool, with_op_id=False))
        assert (once["stored"], once["said_duplicate"]) == (1, True)
        assert (twice["stored"], twice["said_duplicate"]) == (2, False)
    written, forget, purge = asyncio.run(rr.atticdb_residue(binary))
    # Short turns are stored plain. The long one is deflated, so only the inflate scan sees it.
    assert all(written["disk"][k] for k in ("short_a", "short_b")) and not written["disk"]["long"]
    assert written["inflated"]["long"]
    assert not any(forget["api"].values())
    assert all(forget["disk"][k] for k in ("short_a", "short_b")) and forget["inflated"]["long"]
    assert not any(purge["api"].values())
    assert not any(purge["disk"].values()) and not purge["inflated"]["long"]


@pytest.mark.skipif(not os.getenv("MCP_MEMORY_ENTRY"), reason="set MCP_MEMORY_ENTRY to run the reference server")
def test_reference_server_dedups_by_text():
    entry = rr.check_reference(os.environ["MCP_MEMORY_ENTRY"])
    row = asyncio.run(rr.reference_retry(entry, "add_observations"))
    assert row == {"stored": 1, "said_duplicate": True, "history": None, "deliberate": 1}
    written, deleted = asyncio.run(rr.reference_residue(entry))
    assert all(written["disk"].values())
    assert not any(deleted["disk"].values())


@pytest.mark.skipif(not os.getenv("MEM0_PYTHON"), reason="set MEM0_PYTHON to a Python with mem0ai==2.2.1")
def test_mem0_runs_locally():
    row = rr.mem0_run(os.environ["MEM0_PYTHON"], "retry")
    assert row["stored"] == 2
    written, deleted = rr.mem0_run(os.environ["MEM0_PYTHON"], "residue")
    assert not any(deleted["api"].values())
