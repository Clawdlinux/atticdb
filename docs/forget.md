# Forget, purge and export

Content is hidden from normal AtticDB reads. It stays on disk until you run atticdb purge.

A forget hides a session, a fact, a file ref or single records. After it, your agents, search, studio and exports stop showing that content.
It doesn't erase anything. The bytes stay in the data folder until you run `atticdb purge`. See [Purge forgotten records](#purge-forgotten-records).
A forget covers only what was written before it. Notes written later still show.
AtticDB can't undo a forget. No MCP tool forgets, so your agents can't forget through their memory tools.
You forget from the shell or from studio. An agent that runs shell commands could still run `atticdb forget`.
Setup adds no shell allow rule for it, so check the commands your agent asks to run.

## Forget from the shell

```sh
atticdb forget session --agent copilot --session myrepo   # a whole session
atticdb forget key --key repo/myrepo/deploy-rule          # 1 fact
atticdb forget file --path shots/login.png                # 1 file ref. The file may be gone
atticdb forget lsns --lsns 12,15                          # single records, by LSN
```

With no store flags, these use your home, the store `atticdb setup` wired up.
Agents save notes under an agent name, such as `copilot` or `claude-code`, and a session named after the repo.
`atticdb recent --agent copilot --session myrepo` lists that session's turns with their LSNs. Studio shows them too.
Add `--up-to-lsn <n>` to hide only records at or below LSN `n`. Each forget prints 3 lines:

```text
forgot session copilot/myrepo up to lsn 40 (txn 9, lsn 40)
Content is hidden from normal AtticDB reads. It stays on disk until you run atticdb purge.
Names, keys, LSNs, counts and sizes stay visible. See https://github.com/Clawdlinux/atticdb/blob/main/docs/forget.md#what-a-forget-leaves-visible
```

`atticdb forget` doesn't ask "are you sure?". Typing the command is the only friction.
It isn't an approval step either. Anything that holds your token can call `POST /v1/forget`.
`atticdb dump`, `atticdb stats` and `atticdb verify` never print content. Their counts and sizes still include forgotten records.

The store holds at most 100,000 hidden LSNs, set by the engine option `max_forgotten_lsns`.
Past that, `forget lsns` fails with `resource_exhausted`. Session and key forgets don't count toward it.
The server config doesn't set this option. If you embed the engine and lower it below the LSNs already hidden, open fails until you raise it.
`max_facts` works the same way.

## Forget from studio

Studio is read-only unless you start it with `--allow-forget`:

```sh
atticdb studio --allow-forget
```

The Sessions table then gets a box on each row and a "Forget selected (N)" button. It takes up to 100 sessions at a time.
A session page gets "Forget this session", and a fact page gets "Forget this key".
Each asks first, in a dialog with the sentence above and a link to the list below.
Studio hides only what the page showed you. Turns written after the page loaded stay visible.
Studio forgets sessions and fact keys. Use the shell for single records.

## Edit a fact from studio

The same `--allow-forget` flag turns on fact edits. It doesn't add a separate flag.
A fact page then gets an "Edit" button. Save writes a new revision as agent `studio`, the same write `fact_set` makes.
The old value stays in the fact's revisions, with its time.
If an agent changed the fact after the page loaded, studio saves nothing. It shows the new value and keeps your text.
Turns stay read-only. To hide one, forget it.

## Export

```sh
atticdb export ~/atticdb-export
```

It writes your memory as markdown. Facts go in `facts.md`, and each session gets `sessions/<agent>/<session>.md`.
It all comes from 1 point in time. Forgotten turns show as `## #<seq> forgotten`, or `## #<seq> erased` after a purge. Forgotten facts are left out.
The folder must not exist yet. A failed run never leaves a half export there.
The files hold your memory in plain text. A later forget doesn't touch them.
[`atticdb export`](../crates/atticdb/README.md#atticdb-export) has the details.

## What a forget leaves visible

A forget hides turn content, meta, role and time, and fact values. These stay observable:
- Names: agents, sessions, fact keys and file-ref paths. `/v1/sessions`, `records` placeholders, studio's tables and list cursors show them.
- Positions: LSNs, seqs and record kinds. Placeholders keep them. Search and list cursors may name a hidden LSN or key.
- Counts: each session's `turns`, session totals, and the `/v1/stats` and `/metrics` fields `facts`, `fact_revisions` and `compressed_turns`. They include forgotten records. `search_index_terms` includes them until the next restart.
- Sizes and times: `atticdb dump` prints every record's payload length and commit time.
- Retry oracles: a retry with a guessed payload and a known retry key confirms the guess. `turn_repeats` counts repeated content.
- RAM: in-memory index tokens stay until the next restart. Hot cache entries stay until evicted. Reads never serve either.
- Bytes: segment files and unsalted retry digests in checkpoints, until `atticdb purge`. Filesystem and SSD remanence, copies, backups and exports already taken.
- `recover --truncate-at` below a forget's LSN drops the forget, and the content shows again. A purged record stays hidden.
- A retry that arrives after its key left the dedup window writes the content again.

## Purge forgotten records

```sh
atticdb purge --dry-run   # what it would erase
atticdb purge             # erase it
```

Purge erases the content of forgotten records from the store's files. Run it after a forget that matters, such as a pasted secret.
It runs with the server stopped. With no flags it purges your home. It asks first, then stops the home's server.
The next tool call starts the server again. `--yes` skips the question.
On Windows purge can't stop the server. It asks nothing. If the server runs, it exits 75: end `atticdb.exe` in Task Manager first.
`--data-dir <dir>` purges another store. If a server holds that store, purge exits 75 and changes nothing.
It rewrites only the segments that hold forgotten records, 1 at a time. Each needs 1 segment free above the free-space floor.
Purge frees no space. A store that is read-only from a full disk stays that way.
A crash or a full disk mid-run loses nothing. Each segment file is whole, old or new. Run `atticdb purge` again to finish.
Until then, `atticdb doctor` says the purge was interrupted, and each server start replays the whole log.

```text
purge: 3 forgotten records in 1 of 2 segments. Needs 16 MiB free.
purged 3 records in 1 segment. Checkpoint rebuilt.
Forgotten content is gone from the store's files. Names, keys, LSNs, times and sizes stay.
Old disk blocks, snapshots and backups may still hold copies. See https://github.com/Clawdlinux/atticdb/blob/main/docs/forget.md#what-purge-erases-and-what-it-leaves
```

After a purge, placeholders carry `"purged": true`, and studio's pill reads "Erased". `atticdb dump` marks those records `purged`.
`atticdb doctor` says how many forgets wait for a purge. So does `forgets_unpurged` in `atticdb stats`.
The first purge that erases a record raises the store's MANIFEST to version 4. AtticDB 0.4.x and older then refuse to open it.

## What purge erases and what it leaves

Purge erases, from the store's files:
- Turn content, meta and role, plain or compressed.
- Fact content, meta, agent and source refs.
- Retry digests of purged writes, in checkpoints.
- A saved vector index that holds a vector of a purged record. The server embeds again at its next start.

These stay:
- Names, keys, LSNs, seqs, commit times and retry keys.
- Payload lengths: `atticdb dump` still prints the same `bytes=`.
- `Forget` records, with the session names, keys and LSNs they select.
- Text that other records repeat, such as a summary quoting a turn.
- Old disk blocks, filesystem snapshots, SSD remapped blocks, backups and exports.

A retry of a purged write gets its original receipt, whatever its payload. It writes nothing.
