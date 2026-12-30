# Retry after a lost answer, and delete residue, 2026-12-03

2 local tests of things agents and users hit. 9 runs per cell, each with a fresh store.
Raw rows: [2026-12-03-retry-residue.json](2026-12-03-retry-residue.json). Harness: [retry_residue_eval.py](../retry_residue_eval.py).

## Systems and versions

| System | Version | How it ran |
|---|---|---|
| AtticDB | commit `17288ee471f4ecd70cc280594e6dba1b2c18d6cd`, binary sha256 `11ecb337...65cd` | `atticdb serve` on a Unix socket, `atticdb mcp` over stdio as agent `a`, session `rr` |
| MCP reference memory server | `@modelcontextprotocol/server-memory@2.0.0` on Node 22.23.4 | stdio, `MEMORY_FILE_PATH` in a fresh folder |
| SQLite | 3.54.1, Python 3.14.6 `sqlite3` | 1 file DB, default rollback journal, `secure_delete=0` |
| Mem0 OSS | `mem0ai` 2.2.1, set up as in the LongMemEval runner, `qdrant-client` 1.20.0, Python 3.12.12 | `infer=False`, local Qdrant at a path, Ollama 0.17.0 `nomic-embed-text:v1.5` on 127.0.0.1 |

The machine was an Apple M4 on macOS. Mem0's config names `qwen2.5:3b` as its LLM, as the LongMemEval runner does. With `infer=False` it never calls it.
Mem0 ran with `MEM0_TELEMETRY=false` and `MEM0_DIR` inside each run's folder. Nothing called a remote host. Package installs did.

The MCP reference memory server is a reference implementation, not a product. SQLite is a database, not a memory server.

## Retry after a lost answer

Each run writes 1 record, with a known operation id where the system takes one. The write commits. The harness reads the reply and throws it away, as a client that timed out would.
Then it retries the same write with the same id, and reads the store through the system's own read API.

- AtticDB: `memory_append` and `fact_set`, with and without `op_id`. Reads use `memory_recent` and `fact_history`.
- Reference server: `add_observations` on 1 entity, and `create_entities` with the record as the name. Reads use `read_graph`. It has no operation id field.
- SQLite: `INSERT` into `notes(id, op_id, content)`, and the same with `op_id UNIQUE`. The retry of the second raises `UNIQUE constraint failed`.
- Mem0: `add([{role: user, content}], user_id, infer=False)`. Reads use `get_all` and `history`. It has no operation id field.

After the retry, each run also writes a 2nd text twice on purpose, with a new id each time. That shows whether the system can tell a retry from a deliberate repeat.

| System and write | 1 copy after retry | Retry reply said duplicate | History shows 1 revision | 2 deliberate same-text writes kept 2 |
|---|---:|---:|---:|---:|
| AtticDB `memory_append` with `op_id` | 9/9 | 9/9 | - | 9/9 |
| AtticDB `memory_append` without `op_id` | 0/9 | 0/9 | - | 9/9 |
| AtticDB `fact_set` with `op_id` | 9/9 | 9/9 | 9/9 | - |
| AtticDB `fact_set` without `op_id` | 0/9 | 0/9 | 0/9 | - |
| Reference server `add_observations` | 9/9 | 9/9 | - | 0/9 |
| Reference server `create_entities` | 9/9 | 9/9 | - | - |
| SQLite `INSERT` | 0/9 | 0/9 | - | 9/9 |
| SQLite `INSERT`, `UNIQUE` op_id | 9/9 | 9/9 | - | 9/9 |
| Mem0 `add`, `infer=False` | 0/9 | 0/9 | 0/9 | 9/9 |

A dash means the system has no such tool, or the check doesn't apply. A fact key has 1 current value, so the deliberate repeat isn't run for `fact_set`.
Every 0/9 in "1 copy" was 2 copies, in every run.

How each "said duplicate" shows:
- AtticDB: `"deduplicated": true` and the text `(deduplicated: it was already saved)`.
- Reference server: `add_observations` listed no added observations. `create_entities` returned `skipped` with the name.
- SQLite: the `UNIQUE` error.
- Mem0: both calls returned an `ADD` event. Its 2 memories each have 1 `ADD` in `history`, so "1 revision" counts 2 events.

What this shows:
- With `op_id`, AtticDB saved a retried write once and said so. Without `op_id`, it saved it twice. So did a plain SQLite `INSERT` and Mem0.
- The reference server never stored a copy twice, because it skips text it already holds. That same rule merged 2 deliberate writes of the same text, 9/9.
- `fact_set` without `op_id` retried in the same `atticdb mcp` process. That process had seen the 1st write, so the retry passed its stale-write check and saved a 2nd revision.

What this doesn't measure:
- A crash mid-write. The 1st write always committed, and only its reply was dropped.
- A retry from a new `atticdb mcp` process. Its docs say `fact_set` without `op_id` would then get a conflict, not save twice. Not run here.
- A retry after AtticDB's dedup window, the tenant's last 1,000,000 retry keys.
- Mem0 with `infer=True`. Its LLM may merge or skip memories. That needs a model and is not deterministic.
- Speed.

## Delete residue

Each run saves 3 records with unique markers, `rrmark` and 16 hex digits:
- `short_a`: `note <marker>`, 27 bytes.
- `short_b`: `rule <marker>`, 27 bytes.
- `long`: the marker and 640 bytes of repeated text, 663 bytes.

Then it deletes them through the system's own API and checks the read API. It stops the system and scans every regular file under its folder.

- AtticDB: `memory_append` for `short_a` and `long`, `fact_set` for `short_b`. Then `atticdb forget session` and `atticdb forget key`. The server is stopped with SIGTERM. Then `atticdb purge --data-dir <dir> --yes`. The scan covers the home, data dir and server log. After the purge scan, a fresh server answers the read check.
- Reference server: `create_entities`, then `delete_observations` for `short_a` and `long`, and `delete_entities` for `short_b`. Node exits when stdin closes.
- SQLite: 3 rows and a kept row, `DELETE`, close. Then reopen, `VACUUM`, close.
- Mem0: 3 memories and a kept one, `delete` per id. The child process exits before the scan.

AtticDB stores turns of 256 bytes or more as raw deflate. A raw byte scan can't see the marker inside. So the long marker gets 2 scans:
- Raw: the marker's bytes anywhere in a file.
- Inflate: raw deflate from every byte offset of each file, up to its last non-zero byte, checked for the marker.

The "written" rows are the positive control. They scan while the system runs, before any delete.

| System and step | Short markers via read API | Short markers on disk | Long marker via read API | Long marker on disk, raw scan | Long marker on disk, inflate scan |
|---|---:|---:|---:|---:|---:|
| AtticDB: written | 9/9 | 9/9 | 9/9 | 0/9 | 9/9 |
| AtticDB: forget | 0/9 | 9/9 | 0/9 | 0/9 | 9/9 |
| AtticDB: purge | 0/9 | 0/9 | 0/9 | 0/9 | 0/9 |
| Reference server: written | 9/9 | 9/9 | 9/9 | 9/9 | 0/9 |
| Reference server: delete | 0/9 | 0/9 | 0/9 | 0/9 | 0/9 |
| SQLite: written | 9/9 | 9/9 | 9/9 | 9/9 | 0/9 |
| SQLite: DELETE | 0/9 | 9/9 | 0/9 | 9/9 | 0/9 |
| SQLite: VACUUM | 0/9 | 0/9 | 0/9 | 0/9 | 0/9 |
| Mem0: written | 9/9 | 9/9 | 9/9 | 9/9 | 0/9 |
| Mem0: delete | 0/9 | 9/9 | 0/9 | 9/9 | 0/9 |

Each cell counts runs where any marker of that kind showed. Where markers sat:
- AtticDB: `zh/data/seg-0000000000000001.zdb`, until purge. No other file, log included, held one.
- Reference server: `memory.jsonl`, until the delete. It rewrites the whole file through a temp file on each change.
- SQLite: `notes.db`, until `VACUUM`. A `DELETE` frees the cells but leaves their bytes.
- Mem0: `history.db` and `qdrant/collection/mem0/storage.sqlite`, after the delete. Its `history(id)` call still returned the deleted text, 9/9.

What this shows:
- AtticDB's forget hid the records and left the bytes, 9/9, as documented. Purge erased them, 9/9, compressed turn included.
- Purge is a 2nd command, and it needs the server stopped. The reference server needed 1 delete call.
- A raw byte scan missed AtticDB's compressed turn even before the forget. A raw-scan 0 on its own proves nothing for long turns.

What this doesn't measure:
- The disk itself. Freed filesystem blocks, SSD remapping, snapshots, backups and exports are out of scope.
- Names, keys, LSNs, times and sizes. AtticDB purge keeps them. See "What purge erases and what it leaves" in docs/forget.md.
- SQLite with `secure_delete=1`, WAL mode, or auto-vacuum.
- Text other than the markers, such as Mem0's vectors of the deleted text.

## Commands

```sh
cd atticdb && git rev-parse HEAD   # 17288ee471f4ecd70cc280594e6dba1b2c18d6cd
CARGO_TARGET_DIR=<target> cargo build --release --locked -p atticdb
cd <deps> && npm init -y && npm install @modelcontextprotocol/server-memory@2.0.0
uv venv -p 3.12 <deps>/.venv && uv pip install -p <deps>/.venv/bin/python mem0ai==2.2.1 ollama==0.6.3 pytest
ollama pull nomic-embed-text:v1.5 && ollama pull qwen2.5:3b   # already present on this machine
TMPDIR=<short dir> python3 -m research.retry_residue_eval \
  --atticdb <target>/release/atticdb --commit "$(git rev-parse HEAD)" \
  --reference <deps>/node_modules/@modelcontextprotocol/server-memory/dist/index.js \
  --mem0-python <deps>/.venv/bin/python --runs 9 \
  --out research/results/2026-12-03-retry-residue.json
```

`TMPDIR` must be short, since the AtticDB socket path must fit in 104 bytes. Omit `--reference` or `--mem0-python` to skip that system.
The run took about 1 minute.

Tests: the unit tests need no baseline. The AtticDB test needs `ATTICDB_BIN`. The reference and Mem0 tests need `MCP_MEMORY_ENTRY` and `MEM0_PYTHON`.

```sh
ATTICDB_BIN=<target>/release/atticdb MCP_MEMORY_ENTRY=<entry> MEM0_PYTHON=<deps>/.venv/bin/python \
  python3 -m pytest -q research/test_retry_residue_eval.py
```
