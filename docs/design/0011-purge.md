# 0011: Purge forgotten records from disk

Status: accepted, 2026-11-30 (D124). Built in 3 phases: the engine prerequisites, the purge and its CLI, then the sims, power-loss rows and the old-release check. D128 records the builder's choices. Closes #159.
Revised after a design review. Paths are relative to `crates/` unless they start with a top folder.

## Why

Forget hides. It does not erase (D69 at 0002:101, D98 at 0002:130).
A forgotten turn or fact stays in its segment file, byte for byte.
The S5 plan lists it: "Bytes: segment files, unsalted retry digests in checkpoints" ([2026-11-03-forget-export.md](https://github.com/Clawdlinux/atticdb/blob/75f5022/docs/plans/2026-11-03-forget-export.md)).
Research on 12 memory tools found "delete didn't really delete" was the most repeated complaint (same plan, `:494-497`).
memproof's `forget-residue` suite expects AtticDB to fail "until compaction ships" (memproof `docs/design/0001-benchmark.md:67`).

Purge erases the content of forgotten records from the store's files.
It is the "physical" half that D5 (0002:11) and D30 (0002:36) planned.

## Users and scale

| | Home store | Hosted store |
|---|---|---|
| Who runs purge | The user, from the CLI | The operator, in a maintenance window |
| Segment size | 16 MiB (`atticdb/src/home.rs:24`, `atticdb/src/config.rs:25`) | 64 MiB default (`atticdb-tape/src/segment.rs:8`), up to 1 GiB (`config.rs:27`) |
| Store size | About 34 MiB new (`bench/TENANTS.md:260`), growing by 16 MiB segments | GiB scale. Tenants share 1 tape, so every segment interleaves them |
| How often | Rarely: after a forget that matters, such as a pasted secret | Rarely, batched |
| Cost | At most the touched segments, 16 MiB each, plus a full replay | Touched segments, 64 MiB each, plus a full replay |

A session forget touches every segment that holds a turn of that session.
A long session can touch most of the store, so the worst case rewrites every segment once.

## What purge does not do

- It doesn't overwrite freed disk blocks. SSDs remap writes. APFS, btrfs and ZFS copy on write and keep snapshots. Docs must say so.
- It doesn't reach copies outside the store: backups, exports already taken, snapshots, swap.
- It doesn't erase text that other records repeat. A compact summary (D103) that quotes a turn stays.
- It doesn't shrink the store. Segments keep their size. Freeing space is compaction, a separate feature.
- It doesn't erase names, keys, LSNs, seqs, commit times, payload lengths, retry keys or `Forget` records.
- It doesn't run while the server serves.

## Where forgotten content lives today

| Place | What it holds | Source |
|---|---|---|
| Segment frames | Turn content, meta and role, plain or deflated. Fact content, meta, agent and source refs | `atticdb-core/src/turn.rs:109-150`, `turn.rs:170-191`, `atticdb-core/src/fact.rs:25-46` |
| Checkpoint retry entries, tags 3, 5 and 6 | Unsalted BLAKE3 over payloads, a guess oracle | `atticdb-core/src/checkpoint.rs:606-625`, `atticdb-core/src/dedup.rs:22-30` |
| `VECTORS` | No forgotten vector, except a stale file after a crash. Load refuses that file | `atticdb-core/src/vector_index.rs:15-24`, `vector_index.rs:394-397` |
| `LSN-OFFSETS`, `LSN-ROUTES` | Offsets only. Rebuilt at every open | tape README:212 |
| Hot cache, word index, `turn_repeats`, retry window | RAM of the running server | core README:159, `atticdb-core/src/engine.rs:1081-1105` |
| Freed disk blocks | Old copies | Out of scope |

## Constraints from the code

- A frame CRC covers `segment_id || offset || bytes` (tape README:51). Moving a frame means a new CRC.
- Frame flags must be 0 (`atticdb-tape/src/frame.rs:151-159`). D95 avoided a frame flag: v0.2.0 truncates at a nonzero one (0002:127).
- A footer binds its records by count and `records_crc`, the CRC of their stored CRCs (`atticdb-tape/src/recovery.rs:46-83`).
- Recovery checks dense LSNs, dense txns and rising commit times (`recovery.rs:46-83`, `recovery.rs:606-620`).
- Open raises the superblock to the durable LSN (`atticdb-tape/src/writer.rs:571-573`). Damage below it is `CorruptionDetected`. Purge always works below it.
- A long zero run below the superblock is "oversized zero padding" (`recovery.rs:543-551`). So a segment can't just get shorter.
- The MANIFEST lists segment ids, strictly ascending (`atticdb-tape/src/dir.rs:377-379`, `dir.rs:491-494`).
- Open deletes any segment file above the last listed id, and every spare (`dir.rs:380-391`).
- A transaction never spans segments. The writer rolls before a batch that doesn't fit (`segment.rs:117-143`).
- `atomic_install` writes a temp file, syncs, renames and syncs the directory (`dir.rs:33-43`).
- `sync_dir` is a no-op on Windows (`atticdb-tape/src/io.rs:308-318`). There a rename flushes its directory itself (D122, 0002:154).
- `raise_manifest_version` does nothing once the store is at that version (`dir.rs:457-467`).
- Engine open loads the checkpoint before the tape opens. It only checks the watermark against the durable LSN (`engine.rs:638-645`). Nothing compares checkpoint entries with payloads.
- An operator cut may reuse dropped LSNs, even acknowledged ones (`recovery.rs:26-27`, `recovery.rs:409`, D73).
- The cut uses a CRC-protected intent file that open resumes (`recovery.rs:417-456`).

## Options

| | What | LSN density | Crash safety | Cost | Verdict |
|---|---|---|---|---|---|
| A | Zero forgotten bytes in place | Kept | A torn write below the superblock refuses open. An undo log would copy the bytes it erases | Smallest I/O | Rejected, as D5 did |
| B | Rewrite touched segments without the records | Broken: LSN, txn and seq gaps fail recovery, I3, I5 and the power-loss check (`tests/crash/power_loss.py:142`) | Needs a gap record, which is a husk anyway | Frees nothing: segments are preallocated. Short segments fail the zero-padding check | Rejected |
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
A husk is always shorter than its original. It drops role, meta and content, or content, meta, agent and source refs.
Decoders accept trailing zeros only in a husk. Each husk gets a new frame CRC, and its footer a new `records_crc`.
The tape stays content-agnostic. Frame v2 and its zero flags stay as they are.

The MANIFEST goes to version 4, same layout, before the first husk is written.
Older builds read versions 2 to 3 (`dir.rs:274-277`), so they refuse the store before reading a frame.
This is D95's path, and it is one way too.

### Husks hide themselves

A husk is hidden even when no forget covers it.
`recover --truncate-at` below a forget drops the forget (forget plan `:123`). The husk must stay hidden then.

Turns already decode their payload on every read. A turn husk decodes as purged, and reads as a placeholder.

Facts need an index change. `Rev` holds only the LSN and the tombstone bit (`atticdb-core/src/facts.rs:7-12`).
`current()` (`facts.rs:28-31`) and CAS preparation (`atticdb-core/src/machine.rs:187-199`) treat any non-tombstone revision as live.
Readers check only `deleted` and the forget set (`engine.rs:1471`, `:1495`, `:1581`, `:1883`, `:2169`).
So after a cut below the forget, a husk would be the current value, and `if_lsn = 0` would conflict.

The fix:
- `Rev` gains a `purged` bit. Replay sets it from the husk header. The tombstone bit stays separate and keeps its original value.
- `current()` returns 0 for a purged revision. CAS uses it, so `if_lsn = 0` passes when the newest revision is purged (I9).
- `fact_get` and `fact_list` skip purged revisions. `fact_history` shows them as placeholders and reads no tape.
- Tape walks such as `fact_history_before` decode the husk and show a placeholder.
- Checkpoint tag 4 stores a flag byte per revision: bit 0 tombstone, bit 1 purged. Load accepts 0 to 3 (`checkpoint.rs:263-288`).

### What gets purged

- Every durable `Turn` and `Fact` record that its own tenant's forget set hides (`atticdb-core/src/forgets.rs:38-47`).
- The plan uses the readers' own checks, so I10 and I11 decide it. A pair naming another tenant's record is inert, so it can't purge that record.
- `Forget` and `TenantCreate` records stay. A forget naming a `Forget` record's LSN hides nothing today, and purges nothing.
- A key forget covers every revision at or below its cutoff, including those older than `fact_history` keeps. The tape keeps every revision (core README, Facts), so the plan walks the tape and husks them all.
- A later revision above the cutoff stays. Studio fact edits (D119) are ordinary revisions.

### Retry keys and receipts

Replay rebuilds a retry entry by hashing payloads (`machine.rs:394-407`, `machine.rs:412-421`). A husk has no content to hash.
So an entry for a transaction with any husk keeps its key and receipt, and has no digest.
A retry with that key returns the original receipt with `deduplicated: true`, whatever its payload.
It never writes, so a retry can't put purged content back. No digest is left to confirm a guessed payload.

The receipt must come from the entry, not the retry.
Today `append_gated` passes the retry's turn count to `receipt()` (`engine.rs:781`, `engine.rs:837`).
`receipt()` derives `first_lsn` and the seqs from that count (`engine.rs:1141-1171`).
A digest match proves the counts are equal. A digestless entry proves nothing.
A retry of a different size would then get wrong seqs, or `CorruptIndex` when `last_lsn < count`.

The fix:
- A digestless turn entry stores its original turn count. A dedup hit on it builds the receipt from that count.
- Both answer paths do this: the engine's (`engine.rs:780-782`) and the tape's reply (`machine.rs:176-183`).
- The count is not `last_lsn - first_lsn + 1`. A new tenant's `TenantCreate` shares the txn, and `first_lsn` is that record (`machine.rs:221-239`, `machine.rs:351-354`).
- Replay counts the transaction's turns with that key. A transaction with 1 husk among plain turns is digestless, with its full count.
- Checkpoints get tag 10: tag 3's layout without the digest, plus a u32 turn count. Tag 11 is tag 5's layout without the digest. A fact receipt is 1 LSN, so it needs no count.
- Tags 3, 5 and 6 keep their layout. A v4 store can't reach an older build, so new tags are safe.

The cost: a reused key with a new payload gets the receipt, not `IdempotencyConflict` (`dedup.rs:46-52`).
That only happens for purged transactions, and only inside the dedup window.
Receipts hold txn, LSNs and seqs, never content. Those LSNs still exist as husks, so receipts stay true.

### Multi-tenant stores

A shared tape interleaves tenants in every segment.
Purge copies other tenants' frames byte for byte. Step 5.3 below checks that.
Purge is store-wide: 1 run erases every tenant's forgotten records. So a hosted purge stops every tenant for its run.

### Maintenance open

Purge runs on an engine opened in a maintenance mode, with these rules:

- **1 lock hold.** `atticdb purge` takes `LOCK` once and holds it from step 1 to step 8. Its `LOCK` text names `purge` (`dir.rs:427-431`). As built (D128), a `HeldLock` keeps it, and every tape of the run opens on it through `TapeOptions::held_lock`. The plan's maintenance open closes before the rewrite, and the step 7 rebuild is a second maintenance open on the same lock. The lock is never released in between.
- **No writes.** It accepts no appends, starts no embedder and no vector builder.
- **Vectors kept.** It skips `drop_vectors` at open (`engine.rs:725`, `engine.rs:1055-1067`). Step 6 decides about `VECTORS` instead.

Why 1 hold: a gap breaks the plan. Example: plan a turn hidden by a later forget, then release the lock.
An operator cuts below the forget, keeping the turn. Purge takes the lock again. Each header still matches the plan, so the check in step 5.2 passes.
Purge husks the turn, which is now visible. The husk hides itself, so that turn is lost.

Why keep `VECTORS`: an open without a model deletes it today, which costs a full re-embed at the next server start.
A current file holds no forgotten vector. Its load check compares headers only (`vector_index.rs:383-392`), and husks keep them.

### Crash protocol

1. **Open.** Maintenance open. Normal recovery runs: it resumes a cut, trims a torn tail and raises the superblock. The engine has the forget set.
2. **Plan.** Walk every durable `Turn` and `Fact`. Keep the hidden ones that aren't husks yet. Record each LSN with its header, grouped by segment. The target is the durable LSN.
3. **Space.** Check free space before writing anything. See "Disk space".
4. **Intent.** `atomic_install` `PURGE` with state `running` and the target. This runs on every purge with records to erase, or after an interrupted run. Then remove `CHECKPOINT` and the `ckpt-*` files, and sync the directory. Then, when the plan has records, raise the MANIFEST to version 4. Then delete `VECTORS` when it holds a vector of a planned record, or when this run follows an interrupted one (D128).
5. **Per segment S, in ascending order:**
   1. Remove a stale `purge.tmp`. Create it and allocate the segment size, as `prepare_segment` does (`dir.rs:544-556`).
   2. Stream S into it, 1 whole transaction at a time (at most 4 MiB). Copy every byte, except: each planned payload becomes its husk. A header that differs from the plan aborts the run.
   3. Check the copy as recovery would, from S's first LSN. Headers and `synced_lsn` must match. Unplanned frames must be byte-identical.
   4. Sync `purge.tmp`.
   5. Rename `purge.tmp` over `seg-S.zdb`. This is S's commit point. The old file, with the forgotten bytes, loses its name.
   6. Sync the directory.
   7. No tape is open during the rewrite, so no read handle needs swapping. `Rewriter` works on the held lock alone.
6. **Vectors.** Delete `VECTORS.next`. Keep `VECTORS` only if load's checks pass: LSN at most durable, header mark matches, no forget above it (`vector_index.rs:383-397`). Else delete it.
7. **Rebuild.** A second maintenance open on the held lock. `PURGE` says running, so it replays the tape from LSN 1 and removes every checkpoint file. It does step 6 too. It saves a full checkpoint. Its hot cache starts empty.
8. **Done.** `atomic_install` `PURGE` with state `done`. Release `LOCK`.

#### The checkpoint barrier

A surviving old checkpoint restores the old retry entry with its digest. Its fact revisions lack the `purged` bit.
Checkpoint load never compares entries with payloads, so it can't notice (`checkpoint.rs:143-351`).

Step 4's removals are not a barrier on their own. `sync_dir` is a no-op on Windows.
On a store already at version 4, the MANIFEST raise installs nothing. So nothing durable would sit between the removals and the first swap.

So the barrier is `PURGE` itself:
- Step 4 installs `PURGE` `running` before it removes anything, on every run. `atomic_install` makes it durable: a directory sync on POSIX, a flushing rename on Windows (D122).
- Every engine open reads `PURGE` before it loads a checkpoint (`engine.rs:687`).
- That read comes before the tape takes `LOCK`, so a whole purge can run in between. Open reads `PURGE` again under the lock (`engine.rs:707`). If it changed, says `running` or can't be read, open drops the checkpoint and replays the full tape.
- When it says `running`, or can't be read, open loads no checkpoint. It replays the full tape. The sweep then removes every checkpoint file, as for an empty chain (`checkpoint.rs:365-379`).
- So any state with a swapped segment also has a durable `running`, and no old checkpoint loads.
- `done` is installed only after step 7's checkpoint is durable and its strays are gone.

The cost: after an interrupted purge, every open replays the full tape until a purge finishes.

#### Crash table

A crash at any step leaves each segment old or new, never neither.

| Crash during or after | Next open finds | Result |
|---|---|---|
| Steps 1 to 3 | Nothing changed | Old store, old checkpoint |
| Step 4, before `PURGE` is durable | Nothing changed | Old store, old checkpoint |
| Step 4, after `PURGE` is durable | `running`, maybe some checkpoint files | Full replay. No checkpoint loads |
| Steps 5.1 to 5.4 | S old, `purge.tmp` present | Open deletes `purge.tmp`. S stays old. Full replay |
| Step 5.5, before 5.6 | The rename may be lost | S old or new. Both are valid. Full replay |
| Step 5.6 to step 7 | Some segments new, `running` | Full replay. Valid store |
| Step 8 | `done` and a fresh checkpoint | Purged store |

`seg-S.zdb` always names a complete, synced file. The new file is synced before the rename.
Nothing unlinks the old file on its own, so no moment exists with no file.
Rename is atomic on POSIX, and on Windows through D122's POSIX-semantics rename.
`purge.tmp` never holds forgotten bytes. The stream writes the husk, never the original.

### Finishing an interrupted purge

The tape rolls back only the segment in flight. `DataDir` open deletes `purge.tmp`, next to the spare cleanup (`dir.rs:386-391`).
It keeps segments already swapped. They are valid, and their old bytes are gone.
The tape can't finish the purge itself. The plan needs the forget set, which lives in the engine.

`PURGE` still `running` means interrupted. The server opens and serves such a store, with full replays.
Doctor warns, and `atticdb purge` finishes it.
A rerun is the same command. The plan skips husks, so finished segments aren't rewritten.

### The `PURGE` file and the waiting count

`PURGE` holds the state, the current target, and the last finished boundary `done_through` with its mark.
The mark is the kind, txn, commit time and tenant of the record at `done_through`, as `VECTORS` keeps (`vector_index.rs:64-80`).

- A run installs `running` with its target. `done_through` keeps the last finished run's value.
- Step 8 sets `done_through` to the target and records its mark.
- An operator cut may drop `done_through` and reuse its LSN. So every engine open checks it before the writer starts.
  If `done_through` is above the durable LSN, or its mark differs, open voids it to 0 with an `atomic_install`.
  The first open after a cut sees the lower durable LSN, so no reused LSN slips past.
- `forgets_unpurged` counts `Forget` records above `done_through`. As built (D128), open counts them from recovery's walk of every frame, which `RecoveryReport::forget_lsns` lists. No second scan runs, so the count is known when open returns. Each published forget adds 1.
- A maintenance open has no count. Doctor never prints "nothing waiting" without one.

### Indexes

| Index | Holds | After purge |
|---|---|---|
| `LSN-OFFSETS`, `LSN-ROUTES` | Offsets | Unchanged. Rebuilt at every open anyway |
| Hot cache | Decoded turns, per process | Gone: the server is stopped |
| Word index | Tokens, in RAM | Rebuilt at the next open. Husks give no tokens |
| Session pages | Seq to LSN | Each slot gains a `purged` bit, bit 63, so a forgotten husk reads as purged with no tape read. Husks keep agent, session and seq |
| Fact index | LSN pointers, tombstone bits | Gains the `purged` bit. Husks keep key and tombstone bit |
| Forget set | Cutoffs, pairs (tags 7 to 9) | Unchanged. `Forget` records stay |
| Retry window | Digests (tags 3, 5, 6) | Rebuilt by the full replay. Purged transactions get tags 10 and 11, with no digest |
| Checkpoints | All of the above | Bypassed while `running`. Removed at step 4, rewritten at step 7 |
| `VECTORS` | Quantized vectors | Kept when current, with no re-embed. A stale file is deleted |

### Disk space

- Peak need: 1 segment for `purge.tmp`, plus 1 checkpoint. That is 16 MiB at home and 64 MiB by default.
- `DataDir` open deletes `spare.zdb` (`dir.rs:386-391`), so 1 segment is often already free.
- Before each segment, require `free >= floor + segment size`. There is no override.
- The floor defaults to `min(1 GiB, 5%)` (`writer.rs:120-124`). The spare fill uses the same kind of check (`dir.rs:87-90`).
- Below that, stop before creating `purge.tmp`. Report `DiskFull`. `PURGE` stays `running`, and nothing is lost.
- On APFS and btrfs, allocation guarantees nothing (tape README:233). A write failure aborts before the rename and removes `purge.tmp`.
- Purge frees no space. A store that is `ReadOnly` from a full disk (I14) stays that way. The CLI says so.

## What purge erases and what it leaves

This becomes a README section next to "What a forget leaves visible" (`README.md:285`).

Purge erases, from the store's files:
- Turn content, meta and role, plain or compressed.
- Fact content, meta, agent and source refs.
- Retry digests of purged writes, in checkpoints.

These stay:
- Names, keys, LSNs, seqs, commit times and retry keys.
- Payload lengths: `atticdb dump` still prints the same `bytes=` (`atticdb/src/ops.rs:202-217`).
- `Forget` records, with the session names, keys and LSNs they select.
- Text other records repeat, such as a summary quoting a turn.
- Old disk blocks, filesystem snapshots, SSD remapped blocks, backups and exports.

## UX

### CLI

```
atticdb purge [--data-dir <dir>] [--dry-run] [--yes]
```

- With no `--data-dir`, it purges the home. It asks first, then stops the home server as `upgrade` does (`atticdb/src/upgrade.rs:457-484`).
- With `--data-dir`, the server must be stopped. A held lock exits with `EXIT_LOCKED`, as `recover` does (`atticdb/src/serve.rs:654-670`).
- `--dry-run` prints the plan and writes nothing.
- Hosted, the operator runs it with `--data-dir` in a maintenance window. Tenants can't request it.
- `atticdb forget` has no `--purge` flag.

```
purge: 41 forgotten records in 3 of 12 segments. Needs 16 MiB free.
purged 41 records in 3 segments. Checkpoint rebuilt.
Forgotten content is gone from the store's files. Names, keys, LSNs, times and sizes stay.
Old disk blocks, snapshots and backups may still hold copies. See "What purge erases".
```

`atticdb dump` marks husk lines with `purged`. `stats` adds `purged_records` and `forgets_unpurged`.

### Wording

The sentence "Content is hidden from normal AtticDB reads. It stays on disk until purge ships (#159)." becomes:

"Content is hidden from normal AtticDB reads. It stays on disk until you run atticdb purge."

It lives in `atticdb/src/client.rs:43-45`, `atticdb/src/cli.rs:70`, `atticdb/studio/app.js:300`, `README.md:213` and `:238`, `atticdb/README.md:540`, `:733` and `:1266`, and core README:141.
Tests pin it at `atticdb/tests/it/listen.rs:439-440` and `atticdb/tests/it/mcp.rs:512`.
Studio's confirm dialog (`app.js:366`) shows the new sentence.

After a purge, placeholders gain `purged: true`. Studio's "Forgotten" pill reads "Erased" for those.
Studio can't purge, since it talks to a running server.
When `forgets_unpurged` is above 0, its sessions screen says: "N forgets are hidden but still on disk. Run atticdb purge to erase them."

### Doctor

1 line under "Server and store", after the store line (`atticdb/src/doctor.rs:395-413`):

```
purge: nothing waiting
purge: 3 forgets wait. Run atticdb purge to erase them from disk.
purge: interrupted. Run atticdb purge to finish it.
```

Doctor reads `PURGE` without the lock, as it reads the MANIFEST (`dir.rs:297-303`, `doctor.rs:391`).
The waiting count comes from the server's stats. With no server, or on Windows, which serves no stats, doctor prints only the `PURGE` state.

## Test plan

Per `TESTING.md`: extend existing tests first, 1 scenario with many assertions, faults through `HookIo`.

All 12 items are built. Item 8's script is `tests/compat/test_old_release.py`, run in CI. Items 9 and 10 are in `sim.rs` and `engine_sim.rs`, item 11 in `power_loss.py`. `TESTING.md` says what each checks.

1. **Crash points (tape).** Add a purge case next to `every_operator_cut_crash_image_reopens_without_a_missing_durable_prefix` (`atticdb-tape/tests/it/recovery.rs:242-262`).
   `io.capture()` (`atticdb-tape/src/hook.rs:274-286`) takes an image after every mutating call. Open each image twice, as `recovery.rs:197-238` does.
   Each must keep the durable LSN. Each planned LSN reads its old payload or its husk. Every other LSN is byte-identical.
   No `purge.tmp` survives open, and a rerun finishes. Assert the order: sync `purge.tmp`, then rename, then directory sync.
2. **Faults.** A table of `fail_once` and `fail_nth_sync` rows. `StorageFull` on allocate and write of `purge.tmp`. Failed sync, rename and directory sync.
   Each returns a typed error. Each segment is old or new, and the store opens.
3. **Checkpoint barrier (core).** In `engine::checkpoint_bounds_replay_and_corrupt_derived_data_falls_back` (`atticdb-core/tests/it/engine.rs:398`):
   - **Already v4.** Purge once. Write a keyed turn, force a checkpoint, forget it, purge again under `io.capture()`.
     Run it twice: as is, and with `sync_dir` turned into a no-op through `HookIo`, as on Windows.
     On every image with a swapped segment, open loads no checkpoint. A retry with a new payload gets the original receipt.
   - **Rename before a flush failure.** Fail the directory sync right after the `PURGE` rename, then right after a segment rename.
     The run returns a typed error. Both images open with no checkpoint loaded, and a rerun finishes.
   - Metrics after a finished purge equal a full replay.
4. **Retry receipts (core).** In `engine::retries_conflicts_scope_isolation_and_replay` (`engine.rs:231`):
   - **Different sizes.** A keyed batch of 3 turns, once in a new tenant (its `TenantCreate` shares the txn) and once in an existing one. Forget, purge.
     Retries of 1, 3 and 5 turns with new content each return the original txn, LSNs and 3 seqs. The durable LSN doesn't move.
   - **Partial batch.** Forget 1 of the 3 turns by LSN, purge. The same retries give the same receipt.
   - **Checkpoint reopen.** Reopen from the step 7 checkpoint, and again from a full replay. Receipts are identical. A keyed fact gets the same rows.
5. **Husk without its forget (core).** In `facts::put_supersede_delete_condition_and_reopen` (`atticdb-core/tests/it/facts.rs:75`):
   Put 3 revisions, forget the key, purge. Cut below the forget, keeping the husks. Reopen from a full replay, then from a checkpoint.
   `fact_get` is `None`. `fact_history` shows purged placeholders, and the tombstone bit is unchanged. `if_lsn = 0` commits. A stale `if_lsn` conflicts.
   A purged turn reads as a placeholder, and search finds none of its words.
   Also: every revision under a key forget is purged, including those past `fact_history`. I9 holds.
6. **Watermark (core).** Purge, then cut below `done_through`, then write a forget that reuses LSNs.
   `forgets_unpurged` is not 0, and doctor doesn't say "nothing waiting". During a run, the target and `done_through` differ.
7. **Vector preservation (core).** In `atticdb-core/tests/it/semantic.rs`, next to `a_saved_index_older_than_a_forget_is_rebuilt` (`:403`):
   With a model, embed, forget and wait for the save. Purge. `VECTORS` is byte-identical.
   Reopen with a counting `TestEmbedder`: it loads the file and embeds 0 texts.
8. **Legacy refusal (tape).** `manifest_round_trips_and_damage_is_corruption` (`atticdb-tape/tests/it/io.rs:190-246`) refuses a forged version 4 today.
   Keep that case for version 5. Add a script test that runs the last v0.4 release binary on a purged store.
   It must refuse to open, and leave every file byte-identical.
9. **Tape sim.** The sim writes `Forget` frames with random payloads (`atticdb-tape/src/sim.rs:718`). Add a step that rewrites random LSNs with same-length payloads, cut at a random op.
   Oracle: old or new per LSN. Acknowledged durability is unchanged.
10. **Engine sim.** About 1 seed in 4 purges between generations, cut by a crash image at a random op.
    The I10 check (`atticdb-core/tests/engine_sim.rs:171-188`) stays: purge changes no visibility.
    After a finished purge, every covered record is a husk. Its unique oracle metadata (core README:404) is absent from raw segment bytes.
    A retry of a purged key returns its original receipt and writes nothing.
11. **Power loss.** Add `CUTS` rows (`tests/crash/power_loss.py:32-40`). Cut before fsync of `purge.tmp`, around its rename onto `seg-*`, and after the rename onto `PURGE`.
    Some rounds stop the server, run `atticdb forget lsns`, then `atticdb purge --data-dir`, and cut.
    `check` (`power_loss.py:134-163`) learns that forgotten seqs return as placeholders. "Sequences are dense" still holds.
    LazyFS can't catch a missing directory sync (`TESTING.md:138`). Items 1 and 3 cover that.
12. **Residue.** A test in `atticdb/tests/it` on real files. Write a random 32-hex token in 3 places:
    a short turn (under the 256-byte compression floor, `atticdb-core/src/options.rs:30`), a long turn with compression off, and a keyed fact.
    For a compressed turn, scan for its deflate stream, read before the purge.
    Also capture the BLAKE3 retry digest of a keyed turn, computed as `dedup.rs:22-30` does. Force a checkpoint, and find the digest in a `ckpt-*` file.
    Copy that file to an orphan name outside the chain.
    Scan every file in the data dir as raw bytes: found. Forget, scan: still found. Purge, scan: 0 matches for every token and the digest, orphan included.
    This mirrors memtorture's `forget-residue` (memproof `memtorture/suites.py:914-951`, `docs/METHODOLOGY.md:339-368`). That suite can pass once its adapter runs `atticdb purge` after stop.

## Left to the builder

- The API split. Suggested: a tape primitive rewrites given LSNs through a same-length payload callback, and the core plans and orchestrates.
  Built that way: `Rewriter::rewrite_segment` in the tape, `Purge` in the core.
- How the step 7 rebuild reuses the held lock. For example, a tape reopen that takes the held `DataDir`.
  Built as `HeldLock`, which any tape and `Rewriter` open on (D128).
- How a digestless count reaches `receipt()` on the tape path. For example, a longer cached reply.
- Rename `HotCache::purge` and `Engine::purge` (`atticdb-core/src/hot_cache.rs:164`, `engine.rs:1083`) to `evict_hidden`, so "purge" means 1 thing.

## Decisions

The owner accepted these on 2026-11-30. D124 records the design.

1. Offline only in v1. Online purge can come later if users ask.
2. A retry of a purged write returns its original receipt, whatever its payload.
3. Husks keep agent, session, seq and fact key.
4. Payload lengths stay visible.
5. Purge needs `floor + 1 segment` free. There is no override flag.
6. After an interrupted purge, the server starts and doctor warns.
7. Hosted purge is store-wide, run by the operator in a maintenance window.
8. MANIFEST version 4 is one way: v0.4.x and older refuse the store after its first purge.
9. No `atticdb forget --purge` in v1.
10. The wording is "It stays on disk until you run atticdb purge." on every surface.
