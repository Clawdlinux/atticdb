# AtticDB for TypeScript

```ts
import { Client } from "atticdb";
const { ATTICDB_URL = "http://127.0.0.1:7425", ATTICDB_TOKEN = "" } = process.env;
const db = new Client(ATTICDB_URL, ATTICDB_TOKEN);
await db.append("me", "notes", [{ role: "user", content: "Water the orchid" }]);
console.log((await db.search("orchid")).hits[0].content);
```

Save `note.mjs` in the checkout root. With `atticdb` on `PATH` and Node 20+, run:

```sh
npm ci --prefix clients/typescript
npm run build --prefix clients/typescript
npm install --prefix target/js-demo ./clients/typescript
cd target/js-demo
[ -f config.json ] || atticdb init --config config.json --tenant me >/dev/null
export ATTICDB_TOKEN="$(node -p 'require("./config.json").tenants[0].token')"
atticdb serve --config config.json --data-dir data &
server=$!
node --input-type=module < ../../note.mjs
kill "$server"
cd ../..
```

Bun and edge runtimes need `fetch`.
Proxy the required [`/v1/` routes](../../crates/atticdb/README.md#http-api) with `Host: 127.0.0.1`. The [hosting guide](../../docs/hosting.md) exposes only `/mcp`.
Use an HTTPS origin without a path for `ATTICDB_URL` and a tenant token for `ATTICDB_TOKEN`.
Plain HTTP requires loopback. With a proxy, set `NO_PROXY=127.0.0.1`.

## Facts

```ts
const put = await db.factPut("plants/orchid", "weekly", { ifLsn: 0 });
console.log(await db.factGet("plants/orchid")); // null if absent
console.log((await db.factList("plants/")).facts);
if (!put.receipt_missing) await db.factDelete("plants/orchid", { ifLsn: put.lsn });
```

`ifLsn: 0` requires a new key. A stale `ifLsn` raises `Conflict`.

## Pages

Start with `db.window("me", "notes", { sinceSeq: 1 })`.
Pass `next` as `sinceSeq` until null.
`window` with `{last: 10}` throws if the newest turn cannot fit. Increase `maxBytes`.
For `export()` and `factList()`, pass `next` as `after`. For `search()`, use `before`.
`commit_time_ns` preserves nanoseconds as a decimal string.

## Writes

A receipt means committed, even with `receipt_missing`.
`NotCommitted` includes `Unauthorized` (401), `HTTP402` and `TooLarge` (413). Errors include the server message.
Reads and writes honor `Retry-After` on 429 or raise `RateLimited`.

Constructor argument 3 sets the deadline. Default: 30 seconds.
Retries reuse `idemKey`. After `OutcomeUnknown`, repeat the same write promptly with `{ resume: error }`.
