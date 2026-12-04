# atticdb-core

Durable session history on `atticdb-tape`. No async runtime or new third-party packages.

```rust,no_run
use atticdb_core::{Engine, EngineOptions, NewTurn, Role, Scope, WindowQuery};

let engine = Engine::open("memory", EngineOptions::default())?;
let scope = Scope {
    tenant: "acme".into(),
    agent: "helper".into(),
    session: "chat".into(),
};
let receipt = engine.append(
    &scope,
    vec![NewTurn {
        role: Role::User,
        content: b"hello".to_vec(),
        meta: Vec::new(),
    }],
    Some("request-1"),
)?;
let recent = engine.window(&scope, WindowQuery::Last(8))?;
# Ok::<(), atticdb_core::EngineError>(())
```

## Semantics

Sequences start at 1. `Since { seq, limit }` includes `seq`. Sequence 0 starts at 1.
`Last(0)` returns nothing. An unknown scope also returns nothing.
Windows pin a durable LSN and read each returned turn once. They cost O(returned), not O(history).
The `window_reads` metric counts those `Tape::read` calls.
`window_budget(scope, query, max_bytes)` caps the sum of `content` and `meta` bytes.
`Last` keeps the newest turns that fit. `Since` keeps the oldest. Turns come back in sequence order.
Turns are never cut. A first turn over the budget returns no turns.
`Window::truncated` is true when the budget, not the query, ended the window.
A cut window costs 1 extra read for the turn it left out.

Append receipts cover turn LSNs, excluding any preceding tenant record.
The writer assigns sequences during preparation. Publication installs slots before replying.
Sequence receipts travel with the durable acknowledgement. Returning them never reads the tape.
A failed sync hides reservations and poisons writes. Reads keep the last durable view.
Every error carries `Outcome`. Receipt reconstruction failures after sync report `Committed`.
Preparation preserves `InvalidInput`, `CorruptIndex`, and `Poisoned` error kinds through the tape hook.

Retry keys use `(tenant, session, key)`, without agent.
The digest covers the ordered encoded turns, with sequences normalized to 0, in payload version 1.
So a retry matches its original whether either side was compressed, and replay inflates compressed turns to rebuild it.
Each payload includes its byte length in that digest.
Keyless appends skip the retry digest. Keyed appends compute it on the caller.
Preparation and publication parse borrowed payload views without copying turn content.
Location-bound frame CRCs cover every payload, including assigned sequences.
Changing an agent, role, metadata, content, or batch boundary produces a conflict.
Retries return the original transaction, turn LSNs, and sequences.
They set `Appended::deduplicated`, also after reopen. Fresh commits leave it false.
Cached writer replies carry 1 marker byte after the 8-byte sequence. Dedup entries and checkpoints keep 8 bytes. A purged write's entry also keeps its turn count, 4 more bytes (see [Purge](#purge)).
Keys outside the count window are new requests.
`dedup_window_effective` reports the smallest retained count among tenants with retained keys.

Tenant creation is atomic with its first turns. `TenantCreate = 6` consumes 1 record LSN.
The first tenant transaction allows 1023 turns. Later transactions allow 1024.
The tape's 4 MiB encoded batch limit includes headers and the footer.
That limit can reject content below the codec's independent 4 MiB field limit.

## Facts

```rust,no_run
use atticdb_core::{Engine, EngineOptions, FactQuery, NewFact};

let engine = Engine::open("memory", EngineOptions::default())?;
let rule = NewFact {
    key: "repo/payments/retry-rule".into(),
    content: b"Retry 3 times.".to_vec(),
    meta: Vec::new(),
    agent: "helper".into(),
};
let put = engine.fact_put("acme", rule, Some("request-1"), Some(0))?;
let current = engine.fact_get("acme", "repo/payments/retry-rule")?;
let page = engine.fact_list(
    "acme",
    FactQuery { prefix: "repo/".into(), after: None, limit: 50, max_bytes: 1 << 20 },
)?;
engine.fact_delete("acme", "repo/payments/retry-rule", "helper", None, Some(put.lsn))?;
# Ok::<(), atticdb_core::EngineError>(())
```

A write carries one fact, after an optional tenant record. Facts never share a batch with turns.
`source_refs` must be empty. The public API never sets them.
A key's current value is its newest revision by LSN. A tombstone means it has none.
Reads never fall back to an older revision.
`FactWritten` holds `txn`, `lsn` and `deduplicated`. Its `lsn` skips a leading tenant record.

`if_lsn` makes a write conditional on the key's current LSN. `0` means no current value.
The writer checks it at prepare, after the retry lookup, against writes staged in its group and then the published index.
A mismatch returns `ErrorKind::Conflict` with `Outcome::NotCommitted`. Nothing is written.

`append_gated` and `fact_write_gated` take a `refuse` closure. It runs once a write would reach the tape: after the retry lookup missed, and before `if_lsn` is checked.
When it returns true, nothing is written and the call returns `Ok(None)`. A retry of a committed key gets its original receipt, and `refuse` never runs.
Neither does it run for a retry key whose first write is still being published. The tape answers that one.
The server's capture pause uses it, so a retry after a pause never gets a false "nothing was written".
A write staged earlier in the same group can cause the conflict and then fail its sync.
An immediate re-read can then show the LSN that conflicted. Read again and retry.
`if_lsn` is not part of the retry identity. A retry with the same key and payload returns the original receipt.
Retry keys use `(tenant, fact key, idem_key)`. A session and a fact key with one name never collide.

Readers take the state lock, then the durable LSN, as windows do.
They use the newest revision at or below that LSN, so a group that is not acknowledged yet stays hidden.
`fact_history` returns at most `fact_history` revisions, newest first, tombstones included.
`truncated` is true when older revisions exist, or when `max_bytes` stopped the call.
`fact_list` walks keys under a byte prefix in key order. It visits at most 1,024 keys per call, tombstones included.
`next` is the last key the walk finished with. A page can hold no facts and still have a `next`.
A byte budget always returns the first fact or revision. Later ones stop before `max_bytes` is passed.
The budget counts key, agent, content and meta bytes, so a JSON page stays under 6 times `max_bytes` plus fixed fields.
`fact_reads` counts every tape read of a fact read, including the one a budget cut. `facts` counts keys.
`fact_revisions` counts retained pointers.

`max_facts` caps keys across tenants (default 100,000, at least 1). A new key at the cap returns `ResourceExhausted("facts")`.
Updates and deletes of existing keys always pass. Tombstones keep their slots, and deleting an unknown key takes one.
A lowered `max_facts` makes open fail with the same error until the cap is raised, as `max_sessions` does.
`fact_history` defaults to 16, from 1 to 4,096. A key holds at most `fact_history + 2` pointers.
One reports `truncated`. One keeps the value readers at the previous durable LSN still see.
The tape keeps every revision.

Checkpoints write tag 4 fact entries and tag 5 fact retry entries.
Tag 4 holds the newest `fact_history + 1` revisions, the `fact_history` they were written under, and a bit that says older ones were dropped.
Each revision has a flag byte: bit 0 is the tombstone, bit 1 marks a husk (see [Purge](#purge)).
A larger `fact_history` at open replays the tape. A smaller one trims on load.
Install clears a key's dirty mark only if its newest LSN did not change after the snapshot.
Install clears a forget entry's dirty mark only if the snapshot held its cutoff, or for an LSN pair, the pair.
When at least half the keys are dirty, the snapshot walks the whole map.
An S3 binary aborts replay on a `Fact` frame, so it cannot open a directory with facts.

## Forget

`Engine::forget(tenant, selector, idem_key, up_to_lsn)` hides a session, a fact key or a list of LSNs inside 1 tenant.
It is 1 durable `Forget` record, acknowledged after the sync like every write.
It covers records at or below its cutoff: `up_to_lsn` when given and lower, else its own LSN.
So later writes stay visible, and a retry can't move the cutoff.
Retry keys are scoped by tenant. A changed payload with the same key is `IdempotencyConflict`.
An empty LSN list, LSN 0 and `up_to_lsn = 0` are `InvalidInput`.

Content is hidden from normal AtticDB reads. It stays on disk until you run atticdb purge.
After the ack, no engine reader returns hidden content:
- `window` returns a placeholder for each hidden turn. It has `redacted`, seq and LSN, role `System`, and empty or 0 fields.
  The check runs before the hot cache and the tape, so a placeholder costs no read and no budget bytes.
- `fact_get` and `fact_list` treat a hidden newest revision as no current value, never an older one (I9).
- `fact_history` and `records` return placeholders. `records` keeps the kind, LSN, agent, session and seq, or the key.
- `search` parses turns without inflating them, checks them, and inflates only visible ones. The word index only proposes LSNs, and the same check decides.
- A conditional fact write treats a hidden newest revision as LSN 0.

The forget set holds session and fact-key cutoffs and `(tenant, LSN)` pairs. Every check is O(1).
A session forget stores a cutoff only for a session with a published turn. A fact-key forget stores one only for a key in the fact index.
So both stay bounded by `max_sessions` and `max_facts`.
`max_forgotten_lsns` caps the pairs (default 100,000). Past it, a forget is `ResourceExhausted("forgets")`.
A cap lowered below the pairs already held makes open fail with that error. Raise it again, as for `max_facts`.
A pair carries the forget's tenant, so a pair naming another tenant's record, or no turn or fact, hides nothing.
Session counts, `facts`, `fact_revisions` and `compressed_turns` still count hidden records. `search_index_terms` counts their tokens until the next restart.
`forgotten_sessions`, `forgotten_fact_keys` and `forgotten_lsns` count the set.
The hot cache drops covered entries after the ack, for hygiene only.
In-memory index tokens stay until the next restart. The rebuild at open skips hidden records. Search still never returns a hidden record.
The vector index resets on a forget instead, so its file never holds a forgotten record's vector.

Checkpoints write tag 6 forget retry entries, in tag 5's layout with an empty scope.
Tags 10 and 11 hold retry entries of purged writes. See [Purge](#purge).
Tag 7 holds a session cutoff and tag 8 a fact-key cutoff. Tag 9 holds up to 1,024 LSNs of 1 tenant.
A delta writes only dirty forget entries. A full checkpoint writes them all.
A binary from before S5 fails replay on a `Forget` frame with `corrupt_index`, and truncates nothing.

## Export

`Engine::export(tenant, ExportQuery)` reads 1 page of a tenant's memory for markdown export (D100).
Facts come first, file refs included, in byte order of key. Then every session's turns, by agent, session and seq.
The first page pins `at` to the durable LSN. Later pages pass it back, so every page reads the same state.
`at` above the durable LSN, or `max_items` 0, is `InvalidInput`.
Forgets apply at the current state (D45), so a forget between pages hides content in the pages after it.
A forgotten turn is a placeholder. Forgotten and deleted facts are left out.
A key whose revision at `at` was trimmed is `Conflict`. The client then starts again.
Reads use the hot cache but never insert into it, so an export doesn't evict agents' recent turns.

## Health

`Engine::health()` returns `Health::Ok`, `Health::ReadOnly`, or `Health::Poisoned`.
Health reflects observed failures. It doesn't query disk space.
Health probes never wait for the shared-state mutex.
`Ok` means no write-blocking failure has been observed.
The tape checks free space before preparing each write group.
Its default floor is `min(1 GiB, 5% of total volume bytes)`, chosen at open.
Override it with `EngineOptions::tape.free_space_floor = Some(bytes)`.
The check budgets group bytes and new segment reservations before comparing the remaining space with the floor.
Below the floor, new appends return `ErrorKind::Storage(atticdb_tape::Error::DiskFull)` with `Outcome::NotCommitted`.
Clean full-disk failures during segment creation or preallocation return the same error and outcome.
Linux and macOS preallocate through rustix. Unsupported operations and other platforms fall back to sparse `set_len`.
Preallocation isn't a guarantee on APFS or btrfs. See [tape storage details](../atticdb-tape/README.md#io-and-simulation).
These rejections set health to `ReadOnly`. Reads keep serving acknowledged turns.
A failed space query also sets `ReadOnly`. Its original storage error and `NotCommitted` outcome pass through.
Only a later write that passes the space check clears `ReadOnly`.
Idle instances stay `ReadOnly`, even after space returns.
Callers and orchestrators must keep sending writes or retries to a `ReadOnly` instance. Don't drain it.
Space-check rejections don't add retry keys. Retry the same `idem_key` after space returns to commit normally.
Further retries return that durable receipt without writing again.
Committed keys return their original receipt even during a space outage.
Reusing a committed key with different payloads returns `IdempotencyConflict`, including during outages.
These retries check published dedup state before submission. They don't recheck space or clear `ReadOnly`.
The append path takes the shared-state mutex, as it already does for tenant lookup and session pinning.
`Poisoned` takes precedence over `ReadOnly` and requires reopening before writing.
It reports tape poisoning, shared-state failures, or a poisoned state lock.
Data-write, sync, and manifest failures poison the writer, even when disk exhaustion caused them.
Health describes writer availability. It doesn't guarantee every read will succeed after storage corruption.

## Payload format

Version 1 uses little-endian integers. Every length prefix is a u32 byte count.

```text
u8 version = 1
agent_id: length + UTF-8, <=255 bytes
session_id: length + UTF-8, <=255 bytes
u64 seq
u8 role: system=0, user=1, assistant=2, tool=3
meta: length + bytes, <=65536 bytes
content: length + bytes, <=4194304 bytes
u8 key_present: 0 or 1
if present: idem_key length + UTF-8, <=128 bytes
```

Unknown versions, invalid tags, malformed UTF-8, trailing bytes, and oversized fields are rejected.

Version 2 stores content as a raw deflate stream (`miniz_oxide`, D95). Only `turn::compress` writes it, when content is at least `Compression::min_content` bytes and the stream is smaller. Everything else matches version 1:

```text
u8 version = 2
agent_id, session_id, seq, role, meta: as in version 1
u32 raw_len: 1 to 4194304, the content's size
stream: length + raw deflate bytes, <=4194304 bytes
u8 key_present, idem_key: as in version 1
```

Inflating stops at `raw_len` and must produce exactly `raw_len` bytes. Replay never inflates, except to rebuild a retry digest.
The tape batch limit counts stored bytes, so a compressible 4 MiB turn, which can't fit plain, fits once compressed.
Checkpoint pacing counts turns at their version 1 size, so replay work after a crash doesn't grow with compression.

A data directory holding version 2 has MANIFEST version 3. `CompressionMode` picks when that happens. The default is `Auto`.

Version 3 is a husk: what `atticdb purge` leaves of a turn (design 0011). It has the same length as the payload it replaced:

```text
u8 version = 3
agent_id, session_id, seq: as in version 1
u8 key_present, idem_key: as in version 1
zeros to the original length
```

A fact husk is fact version 2: `u8 version = 2`, the key, `u8 tombstone`, then `key_present` and the retry key, then zeros.
Only a husk may end in zeros, and only zeros. `turn::husk` and `fact::husk` write them. `turn::is_husk` and `fact::is_husk` check them.
`turn::decode` and `fact::decode` reject a husk: it has no content. A store that may hold husks has MANIFEST version 4.
`Auto` compresses new directories and leaves version 2 ones alone, and `On` raises an existing directory after recovery.

## Purge

`atticdb purge` erases forgotten turns and facts from the store's files (design 0011, D124).
It replaces each payload with its husk, of the same length. The frame header doesn't change.

- **Husks hide themselves**, with or without a forget, as after a cut below the forget.
  A turn husk reads as a placeholder with `redacted` and `purged` set. The fact index keeps a `purged` bit per revision, apart from the tombstone bit.
  Session pages keep a purged bit in bit 63 of each slot, set at replay and kept in checkpoint tag 2. So `window` and export report `purged` under a forget too, with no tape read. Prepare refuses LSNs that would reach that bit.
  A purged newest revision is no current value, never an older one (I9). So `fact_get` and `fact_list` skip it, and `if_lsn = 0` passes.
  `fact_history` shows a placeholder with its tombstone bit in `deleted`, and reads no tape. `records` and `fact_history_before` decode the husk the same way. Search finds no husk.
- **Retries of purged writes:** replay can't hash a husk, so the retry entry of a transaction with any husk has no digest.
  A retry with its key gets the original receipt, `deduplicated`, for any payload. It never writes.
  A turn entry keeps the transaction's turn count, which builds the receipt. The retry's count proves nothing, and a new tenant's record shares the transaction.
  The engine's answer and the tape's cached reply both carry that count after the first seq.
  Checkpoint tag 10 is tag 3 without the digest, its reply followed by the u32 turn count. Tag 11 is tag 5 without the digest.
- **`PURGE`** says where purges stand. Every open reads it before it loads a checkpoint.
  While it says running, or can't be read, open loads no checkpoint and removes every checkpoint file. It replays the whole tape.
  Open reads it before the lock, so it reads it again once the tape holds the lock. A purge may have run in between. So if it changed, says running or can't be read, open drops the loaded checkpoint and replays the whole tape.
  So an interrupted purge costs a full replay at each open until a purge finishes.
  It also keeps `done_through`, the boundary the last finished purge covered, with the header of the record there.
  An operator cut can drop that record and reuse its LSN. So open voids `done_through` to 0 when it is above the durable LSN or the header differs.
  `purge_status` reads it without the lock. Its layout, little-endian: `ATTICPRG`, u32 version 1, 7 u64 values, then a CRC32C of all before it.
  The values are the state (0 done, 1 running), the target, `done_through`, and that record's kind, txn, commit time and tenant. The last 4 are 0 when `done_through` is.
- **Maintenance open:** `Engine::open_maintenance_with` runs recovery as any open does, then refuses every write with a `Configuration` error and `NotCommitted`.
  It starts no model and no word index, and never raises the MANIFEST.
  It keeps `VECTORS` when the file's checksum and header show it current: at most the durable LSN, the same record header there, and no forget after it. Else it deletes it. It deletes `VECTORS.next`.
- **The run:** `Purge::plan` takes `LOCK` once, naming `purge`, and passes it to every tape it opens through `TapeOptions::held_lock`. So no other process gets the store between plan and done.
  It opens for maintenance and plans every durable turn and fact revision a forget hides that is not a husk yet, by segment and offset. The readers' own checks decide it (I10, I11). A key forget covers revisions past `fact_history` too: the plan walks the tape.
  `Purge::summary` says what it found. Dropping the plan writes nothing. `Purge::run` then does, each step durable before the next:
  1. Free space: the free-space floor plus 1 segment, else `Storage(DiskFull)` before anything changes.
  2. `PURGE` says running. Every checkpoint file goes. With records to erase, the MANIFEST goes to version 4.
  3. `VECTORS` goes when it holds a vector of a planned record, whatever its header says. A rerun after an interruption can't tell what the last run husked, so it drops the file.
  4. Each planned segment is rewritten by `atticdb_tape::Rewriter`: copied to `purge.tmp` with husks, checked, synced, renamed over the segment, then the folder synced. Free space is checked again before each.
  5. A maintenance open replays the whole tape, as `PURGE` says running, and saves a full checkpoint. It starts with an empty hot cache.
  6. `PURGE` says done, with `done_through` at the planned target.
  A crash at any step leaves each segment old or new, and a rerun finishes. A run with nothing to erase and no interrupted run only moves `done_through`.
- **Waiting forgets:** `Metrics::forgets_unpurged` counts `Forget` records above `done_through`. Recovery reads every frame at open anyway, and `RecoveryReport::forget_lsns` lists the `Forget` records it kept. Each published forget adds 1. It is `None` on a maintenance open.
  A normal open while `PURGE` says running deletes `VECTORS`, so the model embeds again. On Windows a removal may not have reached the disk before a crash.

## Search index

With `SearchOrder::Newest`, `Engine::search` keeps a turn or current fact when every query word, or its singular, is a substring of its lowercased text (lossy UTF-8, lowercased as a whole).
A query word has no whitespace, so a match lies inside 1 whitespace-delimited token of that text.
`search_index` keeps, per tenant, a dictionary of those tokens and per token the ascending LSNs that hold it, as LEB128 deltas.
It also keeps each record's owner, its session or fact key, at 12 bytes per record plus each owner's name once.

- **Build:** a background thread reads durable records in LSN order from `Tape::durable_reads`, from plain text, so a compressed turn is inflated once, here. It never runs on the writer. Simulations build it inline before each search, so runs stay deterministic.
- **Query:** in newest order, walk the newest `search_walk_first` records (64), then every record above the index watermark. Then find the tokens holding each word or its singular, union their postings, and intersect across words, rarest first. A word 8 times commoner than the candidates left is skipped. Out of visits, `next` is the last LSN visited, never an unread candidate.
- **Ranked:** `SearchOrder::Relevance` takes its words from `rank::query_words`. It splits on non-alphanumeric chars and drops stopwords and words under 3 chars. A token of 3 or more chars with a digit, such as `fin-88`, also stays whole. Each LSN's score sums `idf` over the words it holds. `idf` uses each word's `df` from the postings and the tenant's indexed record count. First it waits up to `search_index_wait` (1 s) for the index to reach the search's snapshot. It stops waiting if indexing stops. Records above the watermark are scored by reading them. Candidates sort by score, then LSN, both descending. They pass the same visibility checks as newest order, up to `limit`. `next` is always `None`.
- **Views:** `Engine::search_in` searches only what a `View` sees. Unless `View::all` is true, ranked and hybrid order take `N`, `df` and the index's candidates only from records the view sees, by their owners. Hybrid order also drops hidden records from the vector list before fusion. So the order of 2 visible hits says nothing about hidden records, and a hidden record uses no visit. It asks the view once per session and fact key in the index, per query. A husk or purged turn has no text, so it has no owner there and never counts. Its stale vector, if a saved file still holds one, takes no rank for a view.
- **Token lookup:** per 3-byte window, the ids of the tokens holding it, as delta postings. A word of 3 bytes or more intersects its 2 rarest windows and checks each token with `contains`. Shorter words scan the dictionary.
- **Check:** every visited record goes through the same read and match as a full walk. So in newest order, a stale, partial or stopped index changes cost, never results. Ranked order shows only visible hits too. But its order uses `N` and `df` from the index. The wait makes a search right after a write weigh words as a caught-up index would. Past the wait, the order can still change while the index catches up. After a restart it drops forgotten records from them. `search_with_the_index_equals_a_full_scan` compares every page and cursor. The engine simulation compares search with its oracle after crashes and mode changes.
- **Bounds:** it stops growing at `search_index_bytes` (512 MiB). `0` turns it off. After a restart it rebuilds from LSN 1, and until then search walks what it doesn't cover. Newest order never waits for it.

## Vector index

With the `semantic` feature and `EngineOptions::embedder` set, `SearchOrder::Hybrid` fuses relevance order with vector similarity (D121).
The feature adds 1 workspace crate, `atticdb-sys`, for the dot product. On Windows that crate brings `windows-sys`, which the server links there already. Without the feature, none of this code is built.

- **Model:** any `Embedder`: an id, a dimension and `embed(text)`. The id names the weights. A new id rebuilds the index. Tests use a small offline model.
- **Build:** a background thread reads durable records in LSN order, like the word index. It embeds turn content, or fact key and content. No lock is held while it embeds. It never runs on the writer.
- **Storage:** per tenant, ascending LSNs, each with a unit vector as `dim` signed bytes and an `f32` scale. Search scans a tenant's vectors exactly (D3).
- **File:** the thread saves `VECTORS` once the records processed since the last save reach 4,096 or a tenth of the vectors held, whichever is more, and at drop. So the bytes written stay within a small multiple of the index size. It encodes in 1 MiB pieces under a read lock, so searches and stats go on. It writes `VECTORS.next`, syncs it and renames it. The directory isn't synced. After a crash an older file, or none, is caught up or rebuilt. A failed save waits 60 s before the next try. A save is skipped when a forget waits in the records the index hasn't read. It looks before it starts, and again right before the rename.
- **Load:** open never waits. The thread loads `VECTORS` and checks its CRC32C, model id, dimension, LSN, and the header of the record at that LSN. It also refuses a file older than a durable forget. Any failure deletes the file and rebuilds from LSN 1. `Metrics::vector_index_rebuilt` says why: `no index file`, `corrupt index file`, `another model`, `index ahead of the tape`, `index from another tape` or `a forget after the index`.
- **Fusion:** the top 100 of relevance order and the 100 nearest vectors below the snapshot. A record scores `1 / (60 + rank)` per list. Ties go to the newer record. Each candidate passes `search_pick`, as in the other orders. A record read by the word walk costs no extra visit.
- **Forgets:** the builder skips records hidden when it reads them. A durable forget above the index's forget floor resets the index and deletes `VECTORS`. The rebuild skips what it hides. At drop the builder saves only if no forget waits in the records it hasn't reached, else it deletes the file. With no model, the engine deletes `VECTORS` at open and after each forget, even when the forget's receipt fails. That holds in every build. So no vector of forgotten text stays in memory or on disk.
- **Bounds:** it stops growing at `vector_index_bytes` (256 MiB). A stopped index deletes its file and is never saved again. It still reads record headers, and a forget clears its vectors. A restart rebuilds it.

## Hot cache

`window` reads through a cache of decoded turns, so a repeated window skips the tape read, the CRC check and the inflate (0007).
An entry is an immutable copy of a turn that passed every tape check: kind, tenant, agent, session and seq.
A CRC32C over all its fields is taken on insert and checked on every hit. A mismatch drops the entry, counts it in `hot_cache_dropped`, and reads the tape.
A hit runs the same identity checks as a tape read.
It holds `hot_cache_bytes` (64 MiB), least recently used out first, and skips turns over 1/8 of that. `0` turns it off. It lives per process.

Segment files are opened once per tape and shared by every read. A segment id is never reused while a tape is open.

## Bounds and cold pages

Page capacities are 16, 64, 256, 1024, then repeated 4096-slot pages.
Arithmetic maps sequences to page slots. Slots store LSNs, not segment offsets.

`EngineOptions` bounds resident slots, sessions, page metadata, tenants, and retry tables.
`Metrics::tape_index` reports the tape's separate resident budget, reloads, evictions and dirty writebacks.
G1 prints those counters after timing. The 1M-turn trace checks that eviction happened at the default 8 MiB budget.
Defaults allow 256 MiB of hot slots and 10,000 tenants.
Directory defaults allow 1M sessions and 8M pages, including cold pages.
The retry lookup is 64 `HashMap` shards picked by key hash. A resize rehashes 1/64 of the keys (D81).
Retry tables retain at most 1M keys per tenant and 8M globally.
Those limits apply to the published table. Eviction happens during publication, never preparation.
The writer keeps only its current group's unpublished entries in a separate overlay.
The overlay independently obeys the same per-tenant and global limits.
Temporary overshoot is at most that group's distinct staged keys, capped at 1M per tenant and 8M globally.
Thus published plus staged entries cannot exceed 2M per tenant or 16M globally.
Exceeding overlay capacity rejects a new keyed request with `ResourceExhausted("prepared_dedup")`.
Publication transfers entries into the published table and empties the overlay after a successful group.
Preparation doesn't clone or evict from the published table.
Checkpoint snapshots share immutable retry entries rather than copying their payloads.
Checkpoints capture published data while later writes are still prepared.
A failed sync leaves the published retry window unchanged.

Clean checkpoint-backed pages use LRU eviction. Active append tails stay pinned until acknowledgement.
Dirty pages need a worker checkpoint before eviction.
Memory pressure requests that checkpoint, then retries allocation once.
A batch needing more resident capacity than configured returns typed `ResourceExhausted`.
This also applies when pinned concurrent requests prevent eviction.

Cold windows read page records directly from checkpoint files, without scanning session history.
Recovery can spill completed transactions through a checkpoint worker when resident slots fill.

## Checkpoints

The checkpoint worker wakes every 60 seconds or after 64 MiB of published tape bytes.
An atomic pending flag coalesces byte-threshold notifications.
The worker clears it and rechecks the threshold under State before saving.
`checkpoint()` waits for an explicit worker snapshot.
Normal checkpoints write only dirty pages, newly registered tenants, and retained retry-key additions.
Deterministic oldest-first eviction rebuilds the retry window without tombstones.
Snapshots share immutable page buffers and retry entries through reference counts.
Appending to a shared page uses copy-on-write.
Cold reads run outside the state lock, then recheck the current backing location before installation.
Compaction can replace or unlink a captured location. Loading retries against the replacement.
File writes and syncs also run outside the state lock.
Checkpoint encoding uses a buffer capped at 4 MiB.
Full buffers write at increasing file offsets. Records never span buffer flushes.
The file sync runs after all chunks, not after each chunk.
`checkpoint_buffer_peak_bytes` reports peak occupied encoding bytes among completed checkpoints.
Snapshot metadata and bounded per-record scratch are separate from that buffer.
Backing locations install in chunks of 32 pages, releasing State between chunks.
Old-file removal and directory sync happen after releasing State.

Full snapshots still enumerate page and retry-entry metadata under the state lock.
That work scales with configured directory bounds, not dirty bytes.
It can delay writer preparation and publication for large directories.
`checkpoint_snapshot_lock_ns` reports the longest snapshot hold, excluding lock acquisition.
`checkpoint_state_lock_ns` reports the maximum snapshot, install-chunk, or final watermark hold.
This includes installation work. It excludes waiting to acquire State.
`checkpoint_saves` counts successful installs during the current open.
The `full_snapshot_shares_pages_and_measures_its_lock_hold` test measures a 1000-page full snapshot.
This measures hold time without asserting a hardware-dependent latency threshold.

Attempt 0 uses `ckpt-{lsn}.zdb`. Later attempts use `ckpt-{lsn}-{attempt}.zdb`.
State reserves a monotonic attempt ID before filename checks or file creation.
Failures and existing-name collisions consume IDs. Replay fallback preserves the counter.
Retries cannot reuse a filename during that engine state's lifetime.
Failures before a rename attempt remove partial data and staging files.
An ambiguous rename keeps the complete file until the next open checks the installed chain.
Open removes unreferenced checkpoint files after acquiring the tape lock.
Every record contains a CRC32C, a total length, and a typed payload.
CRC coverage includes the length and payload.
File headers use `ZCK2` and carry the watermark and transaction.
The `ZCM2` manifest names the ordered file chain and its final watermark.
Each entry includes the file's exact length and BLAKE3 digest over all encoded bytes.
Load checks length and hashes the existing CRC-framed read stream.
Either mismatch logs a warning and triggers full tape replay.
Legacy `ZCM1` manifests also trigger full replay.

Installation syncs the data file before replacing `CHECKPOINT`.
The replacement uses a synced staging file, rename, then one directory sync.
There is no directory sync between data and manifest installation.
After a crash, a durable manifest can reference a missing derived filename.
Open logs a warning and rebuilds from the authoritative tape in that case.
The 9th checkpoint compacts the chain into 1 file.
Old chain files are removed only after installation and backing-location replacement.

Open validates checkpoint CRCs, loads page locations, and replays application records above the watermark.
Corrupt or missing checkpoint data logs a warning and triggers full replay.
Checkpoints are derived data. They never authorize truncating tape records.
Retry checkpoint records include the original sequence receipt.
While `PURGE` says running, or can't be read, open loads no checkpoint at all. See [Purge](#purge).
Every `ZCK1` file falls back to full tape replay, rather than guessing its receipt layout.
The tape payload format is unchanged.
Tape recovery still verifies the entire tape before application replay.
The replay counter excludes checkpointed records. It does not measure tape verification work.

`Engine::open_with` accepts the tape's `Io` and `Clock` traits for SimDisk tests.
Real filesystem callers must create the directory before using that method.
`Engine::open` creates it automatically.

## Deterministic engine simulation

The `sim` feature enables the engine fault harness:

```sh
cargo test -p atticdb-core --release --features sim --test engine_sim
ATTICDB_SIM_SEEDS=10000 cargo test -p atticdb-core --release --features sim --test engine_sim
ATTICDB_SIM_SEED=19 cargo test -p atticdb-core --release --features sim --test engine_sim
```

The default is 500 seeds. `ATTICDB_SIM_SEED` selects 1 seed unless `ATTICDB_SIM_SEEDS` also sets a count.
Failures print the seed and reproduction command.
Seeds run on every core. `ATTICDB_SIM_THREADS=N` sets the worker count, and 1 runs them in order.
A failure always names the smallest failing seed, whatever the thread count.
Each seed runs 3 crash generations across 48 scopes and 4 tenants.
It also runs grouped generations with 2 through 4 distinct appends per writer step.
Those groups include same-group retries, conflicts, and multi-batch publication.
The oracle checks bytes, dense sequences, retry receipts, and window read counts.
It also checks transaction atomicity, tenant IDs, and corrupt-checkpoint fallback.
Sync failures cover errors before persistence and errors after persistence.
Live reopen preserves failed page-cache writes. Crash reopen uses a captured SimDisk image.
A captured mid-append cut does not excuse later acknowledged loss.
When append returns successfully, a second post-return crash image must retain its receipt.
Keyless turns carry unique oracle metadata, so their uncertain outcomes remain independently checkable.
Checkpoint corruption flips page-record checksum bytes, not file magic.
S1 also flips tape payload and length bytes above the superblock.
Later footers must prove corruption. Without a proof, recovery reports a truncated tail.
Some seeds constrain the tape index to 12 KiB, forcing page reloads during recovery.

`TapeOptions::inline_sim` disables background workers.
It is feature-gated and defaults to false. Never enable it for real storage.
Explicit seeded checkpoints replace the wall-clock timer.
`enqueue_sim` queues appends. `step_sim` runs their shared production writer step.
Register tenants before queueing grouped appends. `SimAppend::finish` receives post-publication receipts.
Seeded I/O callbacks invoke checkpoints between preparation and publication.
They also run queued writer steps during a checkpoint's own I/O, between snapshot and install.
The regression requires a later checkpoint to retain newly published page revisions after reopen.
Removing the revision guard fails at seed 0 and in the dedicated regression.
`checkpoint_step_sim` services pending byte-threshold wakes through the production wake check.
Memory-pressure checkpoints and recovery spills also run inline.
Production defaults retain worker threads.

## G1 performance harness

```sh
./bench/g1.sh
G1_TURNS=65536 ./bench/g1.sh
G1_BATCH=1 G1_TURNS=65536 ./bench/g1.sh
G1_TURNS=192000 G1_REPS=3 G1_HISTORY=0 ./bench/g1.sh
G1_TURNS=208000 G1_REPS=3 G1_REPLAY_PROBE=1 ./bench/g1.sh
```

The default trace appends 1M turns using 16 writers across 1024 sessions.
`G1_CHECKPOINT_MIB` overrides the checkpoint byte threshold. Its default remains 64.
The replay probe alternates 64 MiB and 128 MiB across repetitions.
It measures clean reopen wall time, application replay count, and sampled pre-close pending bytes.
That time includes full tape verification. It does not measure crash-repair rewriting.
`G1_REPS` defaults to 3 and cannot be smaller.
Each repetition runs bare, Tape, then Engine. Summaries report medians and min/max spreads.
Ratios are paired within repetitions before computing their median.
`G1_HISTORY=0` skips only the separate history experiment.
Each durable batch contains 4 turns. Content sizes cycle through 256, 512, 1024, 4096, and 8192 bytes.
`G1_BATCH` accepts 1 through 256. `G1_WRITERS` sets the closed-loop writers, 16 by default, 1 through 100, so agent ids keep one width. `G1_TURNS` must be divisible by `G1_WRITERS * G1_BATCH`.
The engine runs with 2 concurrent last-16 window readers and default checkpoint settings.
Every session starts with 1 untimed turn. Timed writes exclude tenant creation.
Durable-ack latency includes caller preparation and queueing. Quantiles use nearest rank per batch, not per turn.
Reader latency samples every 64th completed query. All queries contribute to the count.
Reopen verifies every session's final sequence outside timing.

The bare baseline reuses M1's framing, segment preallocation, append, and sync code.
It preframes the same turn codec, metadata, transaction footer, and byte counts.
Its fixed headers exclude hashing and caller preparation, as in M1.
All paths use the same content-size trace and transaction batching.
Bare and Tape group the same way: everything queued when the writer wakes, with no wait for more.
Group boundaries still depend on scheduling. Every path reports its observed request-group size.
Tape computes frame CRCs after reserving each transaction's segment and offset.
Periodic superblocks run on a helper using only published, already-synced LSNs.
Requests follow segment rolls, 30 seconds of active writes, or 256 MiB of published bytes.
`TapeOptions::superblock_interval` and `superblock_bytes` configure the latter thresholds. Both must be positive.
The byte count includes roll padding. Requests can overshoot by one group.
Deferred installation increases recovery rewrites above the last completed superblock.
Repair also includes final unused preallocation. Helper scheduling and I/O can extend that window.
Acknowledgements never wait for the metadata helper.
Shutdown joins that helper before the final synchronous install. Open retains its synchronous install.
Metadata failures poison later writes. They never invalidate earlier durable acknowledgements.
Tape also runs separately to distinguish tape overhead from engine and reader overhead.
Only the engine runs window readers.
Segment rolls remain inside timing. Initial segment setup and final shutdown stay outside.

The history test holds returned size at 16 for histories of 16, 1024, and 65536 turns.
It reports last/since latency after warmup and asserts exactly 16 tape reads per query.
This proves flat record-read work. Timing still depends on filesystem caching and scheduling.
Measurements live in `bench/RESULTS.md`.
macOS uses `sync_data`, which invokes `F_FULLFSYNC` in this Rust toolchain.
The local macOS target is median Engine/bare durable-ack p99 at most 1.5x.
This is an append-only proxy. Facts and forget are not measured.
G1 remains pending until Linux NVMe runs the full trace and nightly LazyFS crash checks.
