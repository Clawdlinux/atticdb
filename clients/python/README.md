# AtticDB for Python

```python
from os import environ
import atticdb
db = atticdb.Client(environ.get("ATTICDB_URL", "http://127.0.0.1:7425"), environ["ATTICDB_TOKEN"])
db.append("me", "notes", [{"role": "user", "content": "Water the orchid"}])
print(db.search("orchid")["hits"][0]["content"])
```

Delete old project copies of `atticdb_client.py`. They shadow the installed module.
Save `note.py` in the checkout root. With `atticdb` on `PATH`, run:

```sh
python3 -m venv target/py-demo
. target/py-demo/bin/activate
python -m pip install ./clients/python
[ -f target/py.json ] || atticdb init --config target/py.json --tenant me >/dev/null
export ATTICDB_TOKEN="$(python -c 'import json; print(json.load(open("target/py.json"))["tenants"][0]["token"])')"
atticdb serve --config target/py.json --data-dir target/py-notes &
server=$!
python note.py
kill "$server"
```

Proxy the required [`/v1/` routes](../../crates/atticdb/README.md#http-api) with `Host: 127.0.0.1`. The [hosting guide](../../docs/hosting.md) exposes only `/mcp`.
Use an HTTPS origin without a path for `ATTICDB_URL` and a tenant token for `ATTICDB_TOKEN`.
The client verifies certificates. Plain HTTP requires loopback.

## Facts

```python
put = db.fact_put("plants/orchid", "weekly")
db.fact_put("plants/orchid", "monthly", if_lsn=put["lsn"])
print(db.fact_get("plants/orchid"))  # None if absent
print(db.fact_list("plants/")["facts"])
db.fact_delete("plants/orchid")
```

Use `if_lsn=0` to create only. A stale `if_lsn` raises `Conflict`.

## Pages

- Start `window` with `since_seq=1`. Pass `next` as `since_seq`.
- `db.export()` returns Markdown chunks. Pass `next` as `after`. Append each chunk at its byte `offset` in `path`.
- For `search`, pass `next` as `before`. For `fact_list`, use `after`.
- Stop at `None`. If the newest turn cannot fit, `window(last=N)` raises `Error`. Increase `max_bytes`.

## Writes

A receipt means committed, even when `receipt_missing` is true.
`NotCommitted` means nothing was written. `Unauthorized` (401) means check your token.
`HTTP402` and `TooLarge` (413) preserve the server message.
Reads and writes honor `Retry-After` on 429 or raise `RateLimited`.

`retry_deadline` defaults to 30 seconds. Attempts need 2 seconds left.
Retries reuse `idem_key`. Omit it to generate a key.
If you catch `OutcomeUnknown` as `error`, repeat the same write promptly with `resume=error`.
Only a commit settles it. See the [outcome rule](../../crates/atticdb/README.md#the-outcome-rule).
