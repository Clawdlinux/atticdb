# 0011: Purge forgotten records from disk

Status: proposed, 2026-11-30. Design only, for owner review. Nothing is built. Part of #159.

## Why

Forget hides. It does not erase (D69 at 0002:101, D98 at 0002:130).
A forgotten turn or fact stays in its segment file, byte for byte.
The S5 plan lists it: "Bytes: segment files, unsalted retry digests in checkpoints" (`docs/plans/2026-11-03-forget-export.md:122`).
Research on 12 memory tools found "delete didn't really delete" was the most repeated complaint (same plan, `:494-497`).
memproof's `forget-residue` suite expects AtticDB to fail "until compaction ships" (memproof `docs/design/0001-benchmark.md:67`).

Purge erases the content of forgotten records from the store's files.
It is the "physical" half that D5 (0002:11) and D30 (0002:36) planned.

## Users and scale

| | Home store | Hosted store |
|---|---|---|
| Who runs purge | The user, from the CLI | The operator, in a maintenance window |
| Segment size | 16 MiB (`home.rs:24`, `config.rs:25`) | 64 MiB default (`segment.rs:8`), up to 1 GiB (`config.rs:27`) |
| Store size | About 34 MiB new (`bench/TENANTS.md:260`), growing by 16 MiB segments | GiB scale. Tenants share 1 tape, so every segment interleaves them (`bench/TENANTS.md:260`) |
| How often | Rarely: after a forget that matters, such as a pasted secret | Rarely, batched |
| Cost | At most the touched segments, 16 MiB each | Touched segments, 64 MiB each, plus a full replay |

A session forget touches every segment that holds a turn of that session.
A long session can touch most of the store, so the worst case rewrites every segment once.

## What purge does not do

- It doesn't overwrite freed disk blocks. SSDs remap writes. APFS, btrfs and ZFS copy on write and keep snapshots. The issue puts this out of scope, and docs must say so.
- It doesn't reach copies outside the store: backups, exports already taken, snapshots, swap.
- It doesn't erase text that other records repeat. A compact summary (D103) that quotes a turn stays.
- It doesn't shrink the store. Segments keep their size. Freeing space is compaction, a separate feature.
- It doesn't erase names, keys, LSNs, seqs, commit times, payload lengths, retry keys or `Forget` records.
- It doesn't run while the server serves, in v1.

## Where forgotten content lives today

| Place | What it holds | Source |
|---|---|---|
| Segment frames | Turn content and meta, plain or deflated. Fact content, meta and agent | `turn.rs:109-150`, `turn.rs:170-191`, `fact.rs:25-46` |
| Checkpoint retry entries, tags 3, 5 and 6 | Unsalted BLAKE3 over payloads, a guess oracle | `checkpoint.rs:606-617`, `dedup.rs:22-30` |
| `VECTORS` | No forgotten vector, except a stale file after a crash. Load refuses that file | `vector_index.rs:15-24`, `vector_index.rs:394-397` |
| `LSN-OFFSETS`, `LSN-ROUTES` | Offsets only. Rebuilt at every open | tape README:212 |
| Hot cache, word index, `turn_repeats` | RAM of the running server | core README:159, `engine.rs:1081-1102` |
| Freed disk blocks | Old copies | Out of scope |

## Constraints from the tape

- A frame CRC covers `segment_id || offset || bytes` (tape README:51). Moving a frame means a new CRC.
- Frame flags must be 0 (`frame.rs:150-158`). D95 avoided a frame flag: v0.2.0 truncates at a nonzero one (0002:127).
- A footer binds its records by count and `records_crc`, the CRC of their stored CRCs (tape README, footer section).
- Recovery checks dense LSNs, dense txns and rising commit times (`recovery.rs:46-83`, `recovery.rs:612-623`).
- Open raises the superblock to the durable LSN (`writer.rs:571-572`). Damage below it is `CorruptionDetected`. Purge always works below it.
- A long zero run below the superblock is "oversized zero padding" (`recovery.rs:543-551`). So a segment can't just get shorter.
- The MANIFEST lists segment ids, strictly ascending, in scan order (`dir.rs:375-377`, `dir.rs:492-495`).
- Open deletes any segment file above the last listed id, and every spare (`dir.rs:378-391`).
- A transaction never spans segments. The writer rolls before a batch that doesn't fit (`segment.rs:117-143`).
- Segments are fixed-size, preallocated files (`dir.rs:544-555`).
- `atomic_install` writes a temp file, syncs, renames and syncs the directory (`dir.rs:33-43`).
- The operator cut already uses a CRC-protected intent file that open resumes (`recovery.rs:417-456`, D73).

## Options

| | What | LSN density | Crash safety | Cost | Verdict |
|---|---|---|---|---|---|
| A | Zero forgotten bytes in place | Kept | A torn write below the superblock refuses open. An undo log would copy the bytes it erases | Smallest I/O | Rejected, as D5 did |
| B | Rewrite touched segments without the records | Broken: LSN, txn and seq gaps fail recovery, I3, I5 and the power-loss check (`power_loss.py:142`) | Needs a gap record, which is a husk anyway | Frees nothing: segments are preallocated. Short segments fail the zero-padding check | Rejected |
| C | Compact every segment into fewer new ones | Kept with husks | D11's order works | Rewrites the whole store each run. New ids, checkpoint backing and LSN index changes | Later, as a space feature |
| D | Rewrite each touched segment with the same layout. Forgotten payloads become husks. Swap by rename | Kept | Rename is atomic per segment. Each segment holds whole transactions | Touched segments only. 1 segment of headroom | **Picked** |
| E | D, but with new segment ids and 1 MANIFEST install as the commit point | Kept | 1 commit point | A middle segment has no free id without a MANIFEST format change. Every frame CRC changes | Rejected: D needs no single commit point |

**Why D.** Every frame keeps its segment, offset, length, LSN, txn and commit time.
Recovery sees the same headers, so it needs no change.
Frames of untouched records stay byte-identical, since their CRC location is the same.
Offsets don't move, so the LSN index stays valid.
Each segment holds whole transactions, so any mix of old and new segments is a valid tape.

D62 (0002:94) removed husks. Those husks served the hash chain (D17). These husks only keep layout and identifiers.

## Design

### Husks

A husk replaces a payload with the same number of bytes. The frame header does not change.

- Turn payload version 3: the version byte, agent, session, seq and retry key, then zeros.
- Fact payload version 2: the version byte, key, tombstone bit and retry key, then zeros.

Turns are versions 1 and 2 today (`turn.rs:11-12`). Facts are version 1 (`fact.rs:35`).
A husk is always shorter than its original: it drops role, meta and content, or content, meta and agent.
Decoders accept trailing zeros only in a husk.
The tape stays content-agnostic. Frame v2 and its zero flags stay as they are.

The MANIFEST goes to version 4, same layout, before the first husk is written.
Older builds read versions 2 to 3 (`dir.rs:274-277`), so they refuse the store before reading a frame.
This is D95's path, and it is one way too.

A husk hides itself. Readers treat it as hidden even when no forget covers it.
So `recover --truncate-at` below a forget (forget plan `:123`) can't bring purged content back.

### What gets purged

- Every durable `Turn` and `Fact` record that its own tenant's forget set hides (`forgets.rs:39-50`).
- The plan uses the readers' own checks, so I10 and I11 decide it. A pair naming another tenant's record is inert, so it can't purge that record.
- `Forget` and `TenantCreate` records stay. A forget naming a `Forget` record's LSN hides nothing today, and purges nothing.
- A key forget covers every revision at or below its cutoff. That includes revisions older than the `fact_history` pointers the index keeps. The tape keeps every revision (core README, Facts), so the plan walks the tape and husks them all.
- A later revision above the cutoff stays. Studio fact edits (D119) are ordinary revisions.
- I9 holds without the forget set: a husked newest revision means no current value.

### Retry keys and receipts

Replay rebuilds a retry entry by hashing payloads (`machine.rs:394-407`, `machine.rs:417-421`). A husk has no content to hash.

Proposal: an entry for a transaction with any husk keeps its key and receipt, and has no digest.
A retry with that key returns the original receipt with `deduplicated: true`, whatever its payload.
It never writes, so a retry can't put purged content back.
No digest is left to confirm a guessed payload, which the S5 rulings accepted for forget (Q6).

The cost: a reused key with a new payload gets the receipt, not `IdempotencyConflict` (`dedup.rs:46-52`).
That only happens for purged transactions, and only inside the dedup window.
Receipts hold txn, LSNs and seqs, never content. Those LSNs still exist as husks, so receipts stay true.

### Multi-tenant stores

A shared tape interleaves tenants in every segment.
Purge copies other tenants' frames byte for byte. Step 5.3 below checks that.
Purge is store-wide: 1 run erases every tenant's forgotten records.
So in v1 a hosted purge stops every tenant for its run.

### Crash protocol

`atticdb purge` holds `LOCK` for the whole run (I7). Its `LOCK` text names `purge` (`dir.rs:428-431`).

1. **Open.** Normal recovery runs: it resumes a cut, trims a torn tail and raises the superblock. Replay rebuilds the forget set.
2. **Plan.** Walk every durable `Turn` and `Fact`. Keep the hidden ones that aren't husks yet. Record each LSN with its header, grouped by segment.
3. **Space.** Check free space before writing anything. See "Disk space".
4. **Intent.** `atomic_install` the file `PURGE` with the plan LSN and state `running`. Remove `CHECKPOINT`, then the `ckpt-*` files, then sync the directory. Raise the MANIFEST to version 4.
5. **Per segment S, in ascending order:**
   1. Remove a stale `purge.tmp`. Create it and allocate the segment size, as `prepare_segment` does (`dir.rs:544-555`).
   2. Stream S into it, 1 whole transaction at a time (at most 4 MiB). Copy every byte, except: each planned payload becomes its husk, with a new frame CRC for (S, offset). Its footer gets a new `records_crc` and CRC. A header that differs from the plan aborts the run.
   3. Check the copy as recovery would, from S's first LSN. Headers and `synced_lsn` must match. Unplanned frames must be byte-identical.
   4. Sync `purge.tmp`.
   5. Rename `purge.tmp` over `seg-S.zdb`. This is S's commit point. The old file, with the forgotten bytes, loses its name.
   6. Sync the directory.
6. **Vectors.** Delete `VECTORS.next`. Delete `VECTORS` if a forget is newer than it, the rule load uses (`vector_index.rs:394-397`).
7. **Rebuild.** Open the engine on the purged tape. With no checkpoint, it replays in full. Save a full checkpoint and close. This also proves the store opens.
8. **Done.** Install `PURGE` with state `done`. Release `LOCK`.

A crash at any step leaves each segment old or new, never neither:

| Crash during or after | Next open finds | Result |
|---|---|---|
| Steps 1 to 3 | Nothing changed | Old store |
| Step 4 | `PURGE` running, maybe a partial checkpoint chain | Full replay. A chain naming a missing file already falls back to it (core README, Checkpoints) |
| Steps 5.1 to 5.4 | S old, `purge.tmp` present | Open deletes `purge.tmp`. S stays old |
| Step 5.5, before 5.6 | The rename may be lost | S old or new. Both are valid |
| Step 5.6 to step 7 | Some segments new, no checkpoint | Full replay. Valid store |
| Step 8 | `PURGE` done | Purged store |

`seg-S.zdb` always names a complete, synced file. The new file is synced before the rename.
Nothing unlinks the old file on its own, so no moment exists with no file.
Rename is atomic on POSIX, and on Windows through D122's POSIX-semantics rename.
`purge.tmp` never holds forgotten bytes. The stream writes the husk, never the original.

### Finishing an interrupted purge

The tape rolls back only the segment in flight. `DataDir` open deletes `purge.tmp`, next to the spare cleanup (`dir.rs:386-391`).
It keeps segments already swapped. They are valid, and their old bytes are gone.
The tape can't finish the purge itself. The plan needs the forget set, which lives in the engine.

A `PURGE` file still marked `running` means interrupted. The server opens and serves such a store.
Doctor says so, and `atticdb purge` finishes it.
A rerun is the same command. The plan skips husks, so finished segments aren't rewritten.

### Indexes

| Index | Holds | After purge |
|---|---|---|
| `LSN-OFFSETS`, `LSN-ROUTES` | Offsets | Unchanged. Rebuilt at every open anyway |
| Hot cache | Decoded turns, per process | Gone: the server is stopped |
| Word index | Tokens, in RAM | Rebuilt at the next open. Husks give no tokens |
| Session pages | Seq to LSN | Unchanged. Husks keep agent, session and seq |
| Fact index | LSN pointers, tombstone bits | Unchanged. Husks keep key and tombstone bit |
| Forget set | Cutoffs, pairs (tags 7 to 9) | Unchanged. `Forget` records stay |
| Retry window | Digests (tags 3, 5, 6) | Rebuilt by the full replay. Purged transactions get none |
| Checkpoints | All of the above | Removed at step 4, rewritten at step 7 |
| `VECTORS` | Quantized vectors | A stale file is deleted. A current one still loads: its record check compares headers, and husks keep them (`vector_index.rs:388-392`) |

### Offline in v1

Recommended: offline only. `atticdb purge` runs with the server stopped.

Online purge would have to handle:
- The writer appending to the active segment, which would race a rewrite.
- Segment handles shared by every read, with an id never reused while open (core README:278). A swap would break that.
- The word index, which keeps hidden tokens in RAM until restart (core README:159).
- The checkpoint worker, which would write new digests mid-purge.
- The vector builder thread.

Offline gets all of these for free: the server is stopped, and the next open rebuilds RAM state.
The cost is downtime. At home it is short, and the next MCP call starts the server again.
Hosted, it stops every tenant for the run. Online purge can come later if users ask.

### Disk space

- Peak need: 1 segment for `purge.tmp`, plus 1 checkpoint. That is 16 MiB at home and 64 MiB by default.
- `DataDir` open deletes `spare.zdb` (`dir.rs:386-391`), so 1 segment is often already free.
- Before each segment, require `free >= floor + segment size`. The floor defaults to `min(1 GiB, 5%)` (`writer.rs:122-123`). The spare fill uses the same kind of check (`dir.rs:87-90`).
- Below that, stop before creating `purge.tmp`. Report `DiskFull`. `PURGE` stays `running`, and nothing is lost.
- On APFS and btrfs, allocation guarantees nothing (tape README). A write failure aborts before the rename and removes `purge.tmp`.
- Purge frees no space. A store that is `ReadOnly` from a full disk (I14) stays that way. The CLI says so.

## What purge erases and what it leaves

This becomes a README section next to "What a forget leaves visible" (`README.md:283`).

Purge erases, from the store's files:
- Turn content, meta and role, plain or compressed.
- Fact content, meta and agent.
- Retry digests of purged writes, in checkpoints.

These stay:
- Names, keys, LSNs, seqs, commit times and retry keys.
- Payload lengths: `atticdb dump` still prints the same `bytes=` (`ops.rs:202-217`).
- `Forget` records, with the session names, keys and LSNs they select.
- Text other records repeat, such as a summary quoting a turn.
- Old disk blocks, filesystem snapshots, SSD remapped blocks, backups and exports.

## UX

### CLI

```
atticdb purge [--data-dir <dir>] [--dry-run] [--yes]
```

- With no `--data-dir`, it purges the home. It asks first, then stops the home server as `upgrade` does (`upgrade.rs:457-484`).
- With `--data-dir`, the server must be stopped. A held lock exits with `EXIT_LOCKED`, as `recover` does (`serve.rs:654-670`).
- `--dry-run` prints the plan and writes nothing.

```
purge: 41 forgotten records in 3 of 12 segments. Needs 16 MiB free.
purged 41 records in 3 segments. Checkpoint rebuilt.
Forgotten content is gone from the store's files. Names, keys, LSNs, times and sizes stay.
Old disk blocks, snapshots and backups may still hold copies. See "What purge erases".
```

`atticdb dump` marks husk lines with `purged`. `stats` adds `purged_records` and `forgets_unpurged`.
`forgets_unpurged` counts forgets above the last plan LSN in `PURGE`, kept at replay and publish in O(1).

### Wording

The sentence "Content is hidden from normal AtticDB reads. It stays on disk until purge ships (#159)." becomes:

"Content is hidden from normal AtticDB reads. It stays on disk until you run atticdb purge."

It lives in `client.rs:43-45`, `cli.rs:69`, `studio/app.js:300`, `README.md:211` and `:236`, `crates/atticdb/README.md:497`, `:690` and `:1221`, and core README:141.
Tests pin it at `atticdb/tests/it/listen.rs:440` and `mcp.rs:512`.
Studio's confirm dialog (`app.js:366`) shows the new sentence.

After a purge, placeholders gain `purged: true`. Studio's "Forgotten" pill reads "Erased" for those.
Studio can't purge in v1, since it talks to a running server.
When `forgets_unpurged` is above 0, its sessions screen says: "N forgets are hidden but still on disk. Run atticdb purge to erase them."

### Doctor

1 line under "Server and store", after the store line (`doctor.rs:395-412`):

```
purge: nothing waiting
purge: 3 forgets wait. Run atticdb purge to erase them from disk.
purge: interrupted. Run atticdb purge to finish it.
```

Doctor reads `PURGE` without the lock, as it reads the MANIFEST (`dir.rs:297-303`, `doctor.rs:391`).
The waiting count comes from the server's stats. With no server running, doctor prints only the `PURGE` state.

## Test plan

Per `TESTING.md`: extend existing tests first, 1 scenario with many assertions, faults through `HookIo`.

1. **Crash points (tape).** Add a purge case next to `every_operator_cut_crash_image_reopens_without_a_missing_durable_prefix` (`atticdb-tape/tests/it/recovery.rs:242-262`).
   `io.capture()` (`hook.rs:274-286`) takes an image after every mutating call. Open each image twice, as `recovery.rs:197-238` does.
   Each must keep the durable LSN. Each planned LSN reads its old payload or its husk. Every other LSN is byte-identical.
   No `purge.tmp` survives open, and a rerun finishes. Assert the order: sync `purge.tmp`, then rename, then directory sync.
2. **Faults.** A table of `fail_once` and `fail_nth_sync` rows. `StorageFull` on allocate and write of `purge.tmp`. Failed sync, rename and directory sync.
   Each returns a typed error. Each segment is old or new, and the store opens.
3. **Tape sim.** The sim writes `Forget` frames with random payloads (`sim.rs:718`). Add a step that rewrites random LSNs with same-length payloads, cut at a random op.
   Oracle: old or new per LSN. Acknowledged durability is unchanged.
4. **Engine sim.** About 1 seed in 4 purges between generations, cut by a crash image at a random op.
   The I10 check (`engine_sim.rs:171-188`) stays as is: purge changes no visibility.
   New: after a finished purge, every covered record is a husk on the tape. Its unique oracle metadata (core README, engine simulation) is absent from raw segment bytes.
   A retry of a purged key returns its original receipt and writes nothing.
   The hot cache and compression rotations already in the sim cover those paths.
5. **Example tests.** Add purge rows to `engine::checkpoint_bounds_replay_and_corrupt_derived_data_falls_back`: metrics equal a full replay.
   Add rows to `facts::put_supersede_delete_condition_and_reopen`: every revision under a key forget is purged, including those past `fact_history`. I9 holds.
6. **Power loss.** Add `CUTS` rows (`power_loss.py:32-40`). Cut before fsync of `purge.tmp`, and around its rename onto `seg-*`. Cut after the rename onto `PURGE`.
   Some rounds stop the server, run `atticdb forget lsns`, then `atticdb purge --data-dir`, and cut.
   `check` (`power_loss.py:134-163`) learns that forgotten seqs return as placeholders. "Sequences are dense" still holds.
   LazyFS can't catch a missing directory sync (`TESTING.md:138`). Item 1 covers that.
7. **Residue.** A test in `atticdb/tests/it` on real files. Write a random 32-hex token in 3 places:
   a short turn (under the 256-byte compression floor, `options.rs:30`), a long turn with compression off, and a fact.
   Scan every file in the data dir as raw bytes: found. Forget, scan: still found. Purge, scan: 0 matches.
   For a compressed turn, scan for its deflate stream, read before the purge.
   This mirrors memtorture's `forget-residue` (memproof `memtorture/suites.py:914-951`, `docs/METHODOLOGY.md:339-368`). That suite can pass once its adapter runs `atticdb purge` after stop.

## Left to the builder

- The API split. Suggested: a tape primitive rewrites given LSNs through a same-length payload callback, and the core plans and orchestrates.
- Whether steps 1 to 8 share 1 `LOCK` hold, or the core opens twice. With 2 holds, the header check in step 5.2 catches a cut or rewrite in between.
- Rename `HotCache::purge` and `Engine::purge` (`hot_cache.rs:164`, `engine.rs:1081`) to `evict_hidden`, so "purge" means 1 thing.
- The checkpoint encoding of a retry entry with no digest. Older builds can't open a version 4 store, so a new tag is fine.
- Open the engine in steps 1 and 7 with the server's `semantic_model`. With no model, open deletes `VECTORS` (core README:267), which costs a full re-embed.

## Decision row to add on acceptance

| D124 | `atticdb purge` erases forgotten turns and facts, offline, with the server stopped. Each segment holding one is copied to `purge.tmp` with the same layout. Every frame keeps its segment, offset, length, LSN, txn and time. A covered payload becomes a husk: identifiers, then zeros. Footers get new record CRCs. A sync, a rename over the old segment and a directory sync swap it in. The MANIFEST goes to version 4. Checkpoints are removed first and rebuilt by a full replay. A retry of a purged write returns its receipt for any payload. A `PURGE` file records running or done | Zeroing in place (D5). Dropping records with an LSN gap. Compacting every segment. New segment ids with 1 MANIFEST swap. Online purge in the server | Users said delete didn't delete. Same layout keeps LSNs dense and recovery unchanged. Each segment holds whole transactions, so every crash leaves each segment old or new. Offline skips shared handles, RAM indexes and background threads |

## Open questions for the owner

1. Offline only in v1 (recommended), or online in the server from the start?
2. A retry of a purged write returns its receipt for any payload (recommended)? Or `IdempotencyConflict` for every retry, or keep the digest and its guess oracle?
3. Husks keep agent, session, seq and fact key (recommended for v1)? `Forget` records hold those names anyway. Dropping names for fully forgotten sessions and keys could come later.
4. Payload lengths stay visible, since the layout is kept (recommended). Acceptable?
5. Require `floor + 1 segment` free (recommended), or add an override flag?
6. After an interrupted purge, the server starts and doctor nags (recommended)? Or the server refuses to start until purge finishes?
7. Hosted: a store-wide purge the operator runs in a maintenance window (recommended)? Or a tenant-facing request now?
8. MANIFEST version 4 is one way: v0.4.x and older refuse the store after its first purge. Acceptable?
9. Should `atticdb forget` offer `--purge` to run it right away at home?
10. Is the wording "It stays on disk until you run atticdb purge." right for every surface?
