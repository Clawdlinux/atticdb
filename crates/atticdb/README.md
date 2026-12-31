# AtticDB

[Install](../../docs/install.md), then run `atticdb setup` to connect your apps to a local memory server.
Use `atticdb doctor` to check the installation.
To try a local write and read in the same directory:

```sh
atticdb append --content "Retry failed imports once."
atticdb search --query "imports"
```

| Look up | Reference |
|---|---|
| Commands | `atticdb help`, `-h` or `--help`. Use `atticdb <command> --help` except for `mcp` and `hook`. `atticdb help --all` lists all flags |
| Version | `atticdb --version` or `atticdb -V` prints `atticdb <version>` |
| Color | Nonempty `NO_COLOR`, Windows or nonterminal: off. `COLORTERM=truecolor` or `24bit`: 24-bit. Otherwise 256 colors |
| Store | [Config](#run-a-server-by-hand), [server](#atticdb-serve), [HTTP API](#http-api), [scoped tokens](#scoped-tokens) |
| Clients | [MCP](#atticdb-mcp), [shell](#shell-verbs), [Python](../../clients/python/README.md) |
| Apps | [Connect and disconnect](#atticdb-connect-and-atticdb-disconnect), [studio](#atticdb-studio) |
| Privacy | [Secrets](#secrets), [pause](#atticdb-pause-and-atticdb-resume), [forget and purge](../../docs/forget.md) |

### Search

Search covers turns across sessions and current facts.
It matches substrings in content or fact keys, ignoring case.
Plurals also match their singular.

| `order` | Matches and order |
|---|---|
| `newest` (HTTP default) | Every word required. Pass `next` as `before` for older hits |
| `relevance` (MCP and shell default) | Any retained word. Rarer words weigh more. Newer wins ties |
| `hybrid` | Combines relevance and meaning. A hit may share no words |

Relevance splits on nonletters and nondigits.
It drops English stopwords and words under 3 characters unless none remain.
Tokens of at least 3 characters containing digits also count whole, like `FIN-88`.
Ranked pages put current facts first within the selected hits.
Both ranked orders honor `before` (exclusive LSN) but return `next: null`.
HTTP and MCP accept `kind=fact` or `kind=turn` in every order.
Hybrid filters only the top 100 word and top 100 vector candidates.
Use relevance for broader fact searches or exact identifiers.

MCP `memory_search` fetches up to 1 MiB and divides 8,000 content bytes equally across hits.
Excerpts favor matching words, otherwise the start.
`(cut)` marks excerpts and `...` shortens labels in the middle.
With `limit` ≤10, default text including labels fits 10,000 bytes.
Set `max_bytes` for whole hits and keys, or use `fact_get`.
Shell search defaults to 64 KiB of whole hits.
See [comparison](../../docs/comparison.md) for results.

### Hybrid search

Off by default. Start with the [manual server's config](#run-a-server-by-hand), with the server stopped.
Build with `--features semantic` and configure a local model:

```sh
cargo install atticdb --features semantic
atticdb model fetch
atticdb serve --config atticdb.json --data-dir ./data --semantic-model "/path/to/model"
```

Replace `/path/to/model` with the folder printed by `fetch`, normally `<home>/models/potion-base-8M`.
`--dir <folder>` overrides it.
In another shell, run `atticdb search --config atticdb.json --tenant me --data-dir ./data --order hybrid --query "database"`.
Only `fetch` downloads the 2 pinned [model files](https://huggingface.co/minishlab/potion-base-8M) via curl (about 31 MB).
Size or BLAKE3 mismatches fail fetch or startup.
Fetch exits 0 on success, 1 on failure, 2 without semantic support.
Without a model, `order=hybrid` returns 400 `invalid_input`.

Check `vector_index_lsn` against `durable_lsn` in `/v1/stats`.
Unindexed records rank by words only.
Index growth stops at 256 MiB.
`VECTORS` is safe to delete. A forget removes it and excludes hidden records from rebuilds.

## Run a server by hand

```sh
atticdb init --config atticdb.json --tenant me
atticdb serve --config atticdb.json --data-dir ./data
```

`init` creates a 0600 JSON config without overwriting and prints the token once.
Protect that output. Exit 0 success, 1 failure, 2 usage.
Config and token files must be regular files you own without group or other permissions.
Flags override config.
See [Windows](#windows) for profile restrictions.

| Config key | Value |
|---|---|
| `tenants` | Nonempty array of `{"name":"me","token":"<token>"}` objects. Unique names (1 to 255 bytes). Unique tokens (32 to 1,024 visible ASCII bytes without spaces) |
| `scoped_tokens` | Optional [restricted credentials](#scoped-tokens) |
| `data_dir`, `listen`, `unix_socket`, `unix_socket_group` | [Server paths and listeners](#atticdb-serve) |
| `semantic_model` | [Hybrid search](#hybrid-search) folder |
| `search_index_mib` | 512 MiB default, max 1,048,576. `0` disables. Search scans unindexed records more slowly |
| `segment_mib` | New stores only, 16 to 1,024. Default 64 (about 130 MiB reserved). New homes set 16 (about 34 MiB reserved) |
| `compression` | `auto` (default) compresses new stores but preserves v0.2.0 and earlier stores. `off` stores new turns plain and still reads compressed turns. `on` upgrades existing stores |

Compression applies to turns ≥256 bytes only when smaller.
After upgrading, v0.2.0 and earlier fail with `invalid metadata magic, version, or CRC`. Use v0.3.0 or later.
Releases predating `segment_mib` reject that key and non-64 MiB stores.

## Keys

Each tenant shares 1 fact namespace.
Keys are 1 to 1,024 bytes. Use query parameters, not URL paths.
Prefixes match bytes: `repo/pay` also matches `repo/payments/`. End with `/` for whole segments.
See [Memory tree](../../docs/memory-tree.md).

## Where to keep the data directory

Use local SSD storage (Linux ext4 on NVMe, macOS APFS for development).
Tested network block SSDs: Azure Premium SSD v2 and P30 on Linux ext4. HDDs are untested.
Each acknowledgement waits for disk sync.
Avoid NFS, SMB/CIFS and FUSE. Locks and syncs may fail.
Avoid synced folders including iCloud Drive, `~/Library/CloudStorage`, Dropbox, OneDrive and Google Drive.
They can copy unfinished files.
Below min(1 GiB, 5% of disk) free, writes stop but reads continue.

## Set up

`atticdb setup` detects apps by `PATH` or config without running them.
Most apps count by config directory. Copilot needs `mcp-config.json` or `config.json`; Gemini needs `settings.json`.
Antigravity checks `agy`, its shared config or `~/.gemini/antigravity*` directories.
Claude Desktop checks only its config directory, never on Linux.
It asks which to connect and prints a plan per file and part.
Enter accepts bracketed defaults. `Apply? [Y/n]` accepts `y`/`yes` or `n`/`no`.

| Flag | Effect |
|---|---|
| `--harness <list>` | Comma-separated [app names](#atticdb-connect-and-atticdb-disconnect) |
| `--no-hook` | Skip Claude Code's 2 hooks and the Codex and Gemini CLI hooks. Copilot and VS Code keep theirs |
| `--notes ask` or `--notes auto` (default) | Claude Code, Codex and Gemini CLI only. Ask before saving notes or approve automatically. Gemini's automatic approval covers **all tools**, including `fact_set` |
| `--no-import` | Skip repo instructions |
| `--yes` | Accept defaults without prompting, including eligible imports |
| `--dry-run` | Plan only. Without a terminal, take defaults |

Claude Code's default PostCompact hook saves summaries that may quote files. Redaction is best effort.
Copilot and VS Code ask before writes until you allow them.
Setup tries remaining apps after failures. It counts connected apps and skips.
It checks installed parts, hook output and store access. See [doctor](#atticdb-doctor).
Follow the restart and hook approval prompts.

| Exit | Meaning |
|---|---|
| 0 | Success or declined |
| 1 | No app found, skipped part, failed connection, import write or check |
| 2 | Usage, EOF, 3 unreadable answers, app exit 2, or nonterminal without `--yes` or `--dry-run` |

Dry runs return a stopped plan's exit code, otherwise 1 for skips or 0.

### Import a repo's instruction files

Setup reads the nearest `.git` root without changing these files:

| File | `<file>` |
|---|---|
| `AGENTS.md` | `agents-md` |
| `CLAUDE.md` | `claude-md` (links to AGENTS.md count once) |
| `.github/copilot-instructions.md` | `copilot-instructions-md` |

Each section becomes `repo/<repo>/imported/<file>/<heading path>`.
Use the main checkout name for worktrees.
Heading slugs use lowercase and `-` for spaces and symbols. Duplicates get `-2`, `-3`, etc.
Fenced headings don't count. A lone leading level-1 title drops out.
Text before headings uses the file key alone.

`Import <n> sections of <files> as facts under repo/<repo>/imported/? [Y/n]` defaults to yes.
The plan shows keys, first lines and skip counts.
It skips empty sections, [secrets](#secrets), sections over 4,096 bytes and keys over 1,024 bytes.
Apply prints `Facts:` with added, updated or kept keys and counts.
Agent `setup` saves `{"kind":"import","source":"<file>","heading":"<path>"}` as metadata.
Only changed setup-owned revisions update, conditional on the revision read.
Deleted, forgotten and other agents' facts stay untouched. Removing a section never deletes its fact.

## `atticdb doctor`

`atticdb doctor [--harness <list>]` checks detected apps or setup's comma list.
It prints `ok` or a problem and fix per check, plus `note:` lines.
Doctor writes only the [update cache](#update-check), but can start the home server.

| Check | Interpretation |
|---|---|
| Binary and home | Version, binary path, home path and `ATTICDB_HOME` override. Missing home, config or `data/`: run setup |
| Permissions | No symlink for `atticdb.json` or `data/`. Home and data need ownership and read/write access. Home failures skip server and apps |
| Disk | Fails below the [free-space floor](#where-to-keep-the-data-directory). Warns below twice that floor and on suspect filesystems or synced folders |
| Server | `fact_list` must work. For OS errors 1/13 allow the socket and directory. `/healthz` must match: `server version: <v>, this binary is <w>: stop pid <pid>` (`unknown` if absent). Stop it to restart on next use |
| Store | `store: <X> MB on disk, <S> MiB segments`. Regular files directly in `data/`, decimal MB. Alternatives: `store: not created yet`, `segment size unknown (<reason>)`, `segment size not read while the server runs` on Windows |
| Purge | Informational like store size. See messages below. Without server stats, waiting counts aren't available |
| Apps | `not found` isn't failure. Gemini and entry-only apps appear only if named or their config has an `atticdb` entry. Checks planned changes and binary paths. Repair with `atticdb connect <name>` |
| Hooks | SessionStart must print JSON within 5 s. Disabled hooks warn. Missing optional hooks and note approvals count as intentional. Claude Code needs both hooks if SessionStart exists. Doctor never runs PostCompact |
| Codex | `codex mcp get atticdb --json` must show the entry when installed |

```text
purge: interrupted. Run atticdb purge to finish it.
purge: 1 forget waits. Run atticdb purge to erase it from disk.
purge: <n> forgets wait. Run atticdb purge to erase them from disk.
purge: nothing waiting
purge: never run
purge: the last run finished
```

Exit 0 for success or warnings, 1 for failures or required changes, 2 for usage.

### Copilot CLI's sandbox

When enabled, Copilot's sandbox needs **read and write** access to the absolute home path, including the socket.
Read-only breaks tools and hooks. `sandboxMcpServers: false` only moves tools outside.
Merge this into `$COPILOT_HOME/settings.json` or `~/.copilot/settings.json`, using doctor's Home path:

```json
{"sandbox":{"enabled":true,"userPolicy":{"filesystem":{"readwritePaths":["/Users/me/Library/Application Support/atticdb"]}}}}
```

Run `atticdb doctor` inside the agent shell. Check Home and Server and store.
The sandbox may hide app configs. A server started inside may end with its parent.

## `atticdb upgrade`

See [updating and rollback](../../docs/install.md#updating).
Without `--version`, `atticdb upgrade` checks for the latest release now, ignoring cache and off switches.
It prints `from`, `to`, `notes`, `binary` and `Upgrade? [y/N]`.

| Flag | Effect |
|---|---|
| `--yes` | Skip confirmation. Required without a terminal |
| `--version <v>` | Specific release, optional `v`, including downgrades. `+dev` ranks below its release |
| `--auto on` or `--auto off` | Separate command. No other flags |

The resolved binary must be named `atticdb`.
`/bin/sh` runs `<base>/download/v<to>/install.sh` with `ATTICDB_VERSION=<to>` and `ATTICDB_INSTALL_DIR=<binary folder>`.
`ATTICDB_DOWNLOAD_BASE` overrides `https://github.com/Clawdlinux/atticdb/releases` for script and installer.
The installer verifies `SHA256SUMS`.
Failure preserves the binary and previous backup.
Success replaces `atticdb.prev`, stops the verified home server and runs doctor without adopting its exit code.
If verification fails, stop the server manually.
Rollback: restore `atticdb.prev` and stop the server.
Older binaries may reject updated stores after the first write or refuse new homes outright.

| Exit | Meaning |
|---|---|
| 0 | Upgraded, declined, `AtticDB <v> is the latest.` or `Another upgrade changed <binary> meanwhile. It says: <version>. Nothing changed.` |
| 1 | Check, download, installer or filename failure. Windows needs manual steps. Homebrew: `brew upgrade atticdb`. Cargo `+dev`: `cargo install atticdb --locked` |
| 2 | Bad version, usage, missing confirmation or nonterminal without `--yes` |

### Auto-upgrade

Off by default. `on` creates `<home>/auto-upgrade` (0600). `off` removes it.
Enabling needs an existing home and fails with 1 on Windows, `+dev`, Cargo or Homebrew installs.
The home server runs `upgrade --yes --version <v>` at most daily per newer cached release.
Doctor reports `Auto-upgrade: on. Log: <home>/upgrade.log` (dated output, 0600).
Homes sharing a binary share upgrades. Restart other homes' old servers.

### Update check

Doctor, setup on apply and the home server (`<home>/data`) share a daily check.
The server consults the cache hourly.
Hooks read the cache. They don't query GitHub directly.

| Setting | Behavior |
|---|---|
| `ATTICDB_RELEASES_API` | Overrides `https://api.github.com/repos/Clawdlinux/atticdb/releases/latest`. `curl -fsSL --max-time 3` (Windows: System32 `curl.exe`). No token or personal data |
| `tag_name` | From ≤1 MiB reply. Optional `v` then `x.y.z`, ≤32 bytes. Each number ≤9 digits without leading zeros |
| `<home>/update-check.json` | 0600, `{"checked":<Unix seconds>,"latest":"x.y.z"}` for 24 h. Failure: only `checked`, retry after 1 h. Future timestamps ignored |
| `ATTICDB_NO_UPDATE_CHECK` | Nonempty except `0`, or `CI` set even empty: disable checks, notices and automatic upgrades |

`+dev` checks but skips notices and automatic upgrades.
Notices don't change exit codes: `AtticDB <latest> is out (you have <current>). Run: atticdb upgrade`.

## `atticdb serve`

| Flag | Value |
|---|---|
| `--config <path>` | Required [JSON config](#run-a-server-by-hand) |
| `--data-dir <dir>` | Required unless `data_dir` is set. Created 0700. Must be yours without group or other permissions |
| `--listen <addr>` | Loopback TCP only, default `127.0.0.1:7425`. Port 0 allowed. `none` disables TCP on Unix |
| `--unix-socket <path>` | Default `<data_dir>/atticdb.sock`, 0600. Parent must be yours, not group or world writable |
| `--unix-socket-group <gid or name>` | 0660 for that group. Names from `/etc/group`; use numeric GID for LDAP |
| `--semantic-model <dir>` | [Hybrid search](#hybrid-search) |
| `--exit-on-poison` | Exit 70 instead of serving reads and returning 503 `poisoned` for writes. Restart to recover |
| `--log-requests` | Log every request instead of startup, shutdown and 5xx only. Stderr: method, path, status, tenant, latency. No headers, queries or bodies |

No TLS. For remote access use a [local TLS proxy](../../docs/hosting.md).
Use a separate [sandbox socket directory](../../docs/deploy/sandboxes.md) and unique socket paths.
On macOS a saturated live socket can look stale and get replaced.
`LOCK` and `/healthz` share an instance ID. Stop with a signal. Acknowledged writes are synced.
Exit 1 on startup failure, 2 for usage, 75 for lock contention or removed/replaced Unix `LOCK` or data directory.

Stderr formats (Windows omits `unix`):

```text
atticdb: serving instance=<id> tcp=<addr> unix=<socket>
atticdb: <method> <path> <status> tenant=<tenant> <ms>ms
atticdb: engine poisoned, exiting so a fresh start can recover
atticdb: <data_dir>/LOCK was removed or replaced, exiting so 2 servers can't share the data folder
```

## `atticdb verify` and `atticdb dump`

Stop the server. `atticdb verify`, `atticdb dump` and `atticdb recover` require `--data-dir <dir>`.
Verify and dump open a private copy, leaving the original unchanged.
Allow the store's size free beside it unless the filesystem clones files.
The default copy is `<dir>.verify-<8 hex>` (0700, files 0600).
`--scratch <dir>` places the copy in another directory outside the store.

| Command | Output and effects |
|---|---|
| `verify` | Sorted `/v1/stats` `key=value` lines except `instance`. Rejected checkpoint fails. Failed open identifies first bad LSN |
| `dump [--from <lsn>] [--limit <n>]` | From LSN 1 by default, unlimited. Per durable record: `lsn=<n> txn=<n> kind=<kind> tenant=<id> bytes=<size> commit_time_ns=<ns>`. No content. Erased records retain size and end in ` purged` |
| `recover --truncate-at <lsn>` | **Drops later transactions from the original.** Dropped LSNs can be reused. Choose a transaction boundary below the bad LSN. Invalid cuts report nearby boundaries. Success prints recovery report |

Recovery prints `RecoveryReport` with `durable_lsn,truncated,segments,records,cut_lsn,lsns_may_be_reused,dropped_bytes,manifest_version,forget_lsns`.
Exit 0 success, 1 failure (including missing `LOCK` for verify/dump), 2 usage or scratch inside data, 75 locked.

## `atticdb purge`

`atticdb purge` erases forgotten content from store files, not old disk blocks, snapshots or backups.
It frees no space. See [what stays](../../docs/forget.md#what-purge-erases-and-what-it-leaves).

| Flag | Effect |
|---|---|
| None | Ask, then stop the home server. On Windows stop `atticdb.exe` first. No prompt there |
| `--yes` | Skip confirmation. Required when prompting without a terminal |
| `--data-dir <dir>` | Explicit stopped store. Never stops a server. Hosted purge requires the operator |
| `--dry-run` | Print plan only using a copy beside the stopped store. Allow its size free unless cloning |

Keep 1 segment free above the free-space floor. Rerun after interruption.
The server can restart before you finish, with full replay.

```text
purge: 41 forgotten records in 3 of 12 segments. Needs 16 MiB free.
purged 41 records in 3 segments. Checkpoint rebuilt.
Forgotten content is gone from the store's files. Names, keys, LSNs, times and sizes stay.
Old disk blocks, snapshots and backups may still hold copies. See https://github.com/Clawdlinux/atticdb/blob/main/docs/forget.md#what-purge-erases-and-what-it-leaves
```

Interrupted plans add ` It finishes an interrupted purge.`
Empty: `purge: no forgotten records wait.` then `Nothing to erase.`
Exit 0 success, dry run, empty or declined. Exit 1 failure, 2 usage or missing terminal, 75 locked.

## HTTP API

Send `Authorization: Bearer <token>` to choose a tenant.
TCP requires `Host: 127.0.0.1`, `localhost` or `[::1]` with optional port. Unix sockets skip this check.
Send JSON with `Content-Length`. Bad Host, bad credentials or oversized bodies close the connection before body processing.
Timeouts: 10 s request head, 30 s each for body, idle and write.

In tables, `?` marks optional fields. LSN means log sequence number.
`as_of_lsn` is the durable LSN seen by the read.

| Object or field | Fields or limits |
|---|---|
| Turn | `seq,lsn,commit_time_ns,role,content,meta` |
| Fact | `key,lsn,commit_time_ns,agent,content,meta` |
| Revision | `lsn,commit_time_ns,agent,deleted,content,meta` |
| Receipt | `outcome:"committed",deduplicated,txn,lsn` |
| `agent`, `session` | ≤255 bytes each |
| `content`, `meta` | ≤4 MiB content, ≤64 KiB JSON object. Non-UTF-8 Rust writes return U+FFFD and `lossy:true` |
| `role` | `system`, `user`, `assistant`, `tool` |
| `idem_key` | Required on writes, 1 to 128 bytes. See [outcomes](#the-outcome-rule) |
| `max_bytes` | Default 1 MiB, cap 8 MiB. Export requires 64 KiB to 8 MiB |

| Route | Query | Response fields |
|---|---|---|
| `GET /healthz` | No token | `status` (`ok` or `read_only`), `instance,version`, [Windows](#windows) `proofs?`. 503 if `poisoned` |
| `GET /v1/window` | `agent,session` and either `last` or `since_seq,limit?`. `last` and `limit` cap 1,000; default limit 1,000. `max_bytes?` | `turns:[Turn],truncated,as_of_lsn`. Budget truncates windows, never turns |
| `GET /v1/search` | Nonblank `q` ≤1,024 bytes. Optional `order,kind,limit,before,max_bytes`. Limit 10, cap 100 | `hits,next`. Each hit: `kind:turn` with Turn and `agent,session`, or `kind:fact` with Fact |
| `GET /v1/sessions` | Optional `limit` (100, cap 1,000), `after_agent` and `after_session` together | `sessions:[{agent,session,turns,forgotten_up_to}],next:{agent,session}` or null, `total:{sessions,turns},as_of_lsn` |
| `GET /v1/records` | Optional `before,limit,kind,max_bytes`. Limit 50, cap 1,000. Kind `turn` or `fact` | `records,next`. `kind:turn` as search. `kind:fact` with Revision and `key`, including superseded values and deletes (`deleted:true`, empty content) |
| `GET /v1/facts/get` | `key` | `fact`: current Fact or null |
| `GET /v1/facts/list` | Optional `prefix` (default empty), `after` (both ≤1,024 bytes), `limit` (100, cap 1,000), `max_bytes` | `facts:[Fact],next`. Pass `next` as `after` |
| `GET /v1/facts/history` | `key,before?,max_bytes?` | `revisions:[Revision],truncated,next`, newest first |
| `GET /v1/pause` | None | Active switches: `all:{by,since_ns,lsn}` or null, `apps:[{agent,by,since_ns,lsn}]` in byte order |
| `GET /v1/export` | `format=markdown,max_bytes?`. `next` is `{at,key,skip,offset}` or `{at,agent,session,seq,skip,offset}`, null on the last page. Send `key`, `agent`, `session` and `seq` as `after_key`, `after_agent`, `after_session` and `after_seq`. Send the rest unchanged | `format:"markdown",at,chunks:[{path,offset,markdown}],next`. Append chunks at byte offsets. Pages may split turns or files |
| `GET /v1/stats`, `GET /metrics` | Unix socket only, no token | [Server totals](#stats-and-load) across tenants. TCP returns 404 after authentication |

Unknown parameters on authenticated reads return 400 `invalid_input`, except on `/v1/pause`.
See [Search](#search) for orders and filters. Invalid choices fail with 400.
Relevance needs a letter or digit. Concurrent fact changes may miss that call.
Records, newest search and history page backward: pass `next` as `before` until null, even after empty pages.
Records and search can visit 1,000,000 records per call, including skipped records and other tenants.
Record budgets count names, keys, content and metadata. The first record fits even over budget.
Skipped records may conceal corruption. Use `atticdb verify`.

Sessions with published turns sort by agent then session bytes. Pass both `next` fields as `after_*`.
`turns` is also the newest sequence. Totals span pages.
`forgotten_up_to` is the session forget cutoff or null.
Export fixes `at` to page 1's durable LSN. Restart after 409 `conflict` from a forget or trimmed revision.

| Route | JSON body | Response |
|---|---|---|
| `POST /v1/append` | `agent,session,idem_key,turns:[{role,content,meta?}]`. 1 to 1,024 turns, batch ≤4 MiB | `outcome:"committed",deduplicated,txn,first_lsn,last_lsn,seqs` |
| `POST /v1/facts/put` | `key,content,idem_key,meta?,agent?,if_lsn?` | Receipt |
| `POST /v1/facts/delete` | `key,idem_key,agent?,if_lsn?` | Receipt |
| `POST /v1/forget` | `idem_key,up_to_lsn?` and exactly 1 of `session:{agent,session}`, `key`, `lsns:[…]` (1 to 1,024). LSNs ≥1 | Receipt plus `cutoff` |
| `POST /v1/pause` | `idem_key,paused` (boolean), `by?` and either `agent` or `all:true`. Names 1 to 255 bytes | Receipt plus `changed,paused`. Unchanged: `changed:false`, no `txn`, current `lsn` or null. `paused` reflects current state, null if retry reread fails |
| `POST /mcp` | 1 JSON-RPC object | [Hosted MCP](#hosted-mcp-post-mcp) |

Fact writes replace the current value. Optional `agent` defaults empty. `source_refs`, if present, must equal `[]`.
`if_lsn` requires the current revision (0 for absent), else 409 `conflict`.
Pause `by` names the writer, default empty. `since_ns` is the time the switch was enabled.
Forget hides through `cutoff`, the lesser of `up_to_lsn` and the forget LSN, defaulting to the latter.
Pin to `as_of_lsn` to spare later writes.
`/v1/window` and fact history return `{lsn,redacted:true,purged}` plus `seq` for turns.
Records add `kind` and names. Get, list and search skip forgotten data.
Forgetting the latest revision leaves no current value.
Names and counts remain. `purged:true` means [purge](#atticdb-purge) erased content from store files.

### Stats and load

Anyone with socket access can read all tenants' aggregate metrics.
`atticdb stats --data-dir <dir>` or `atticdb stats --url unix:///path` prints sorted `key=value` lines without starting a server.
`/v1/stats` returns a flat object. Counters cover this open.

| Group | Fields |
|---|---|
| Store | `instance`, `health`, `durable_lsn`, `tenants`, `facts`, `fact_revisions`, `dedup_entries`, `dedup_window_effective`, `hot_page_bytes`, `superblock_installs`, `spare_fills_skipped`, `replayed_records`, `window_reads`, `fact_reads`, `busy_replies`, `turn_repeats` |
| Writes | `writer_groups`, `writer_group_requests`, `writer_write_ns`, `writer_sync_ns`, `writer_publish_ns`, `writer_reply_ns`, `writer_write_max_ns`, `writer_sync_max_ns`, `writer_publish_max_ns` |
| Checkpoints | `checkpoint_watermark`, `checkpoint_files`, `checkpoint_saves`, `checkpoint_warnings`, `checkpoint_pending_bytes`, `checkpoint_buffer_peak_bytes`, `checkpoint_snapshot_lock_ns`, `checkpoint_state_lock_ns` |
| Index | `tape_index_resident_bytes`, `tape_index_budget_bytes`, `tape_index_page_reloads`, `tape_index_page_evictions`, `tape_index_dirty_page_evictions` |
| Compression | `manifest_version` (3 allows compressed turns), `compressing`, `compressed_turns` |
| Forget | `forgotten_sessions`, `forgotten_fact_keys`, `forgotten_lsns`, `forgets_unpurged` (forgets since last completed purge) |
| Search | `search_index_lsn`, `search_index_bytes`, `search_index_terms`, `search_index_stopped`, `hot_cache_bytes`, `hot_cache_hits`, `hot_cache_misses`, `hot_cache_dropped` |
| `semantic` build | `vector_index_lsn`, `vector_index_records`, `vector_index_bytes`, `vector_index_stopped`, `vector_index_rebuilt`, `vector_index_searches`, `vector_index_rows_rescored`, `vector_index_dot_kernel` (`avx2` or `portable`) |

`spare_fills_skipped` counts skipped fills.
`turn_repeats` counts matching recent hashes (about 4,096 slots), a lower bound on exact repeats.
`/metrics` uses Prometheus 0.0.4: gauges `atticdb_<name>`, counters `atticdb_<name>_total`, `_ns` converted to `_seconds`, plus `atticdb_read_only`.
Histograms: `atticdb_append_ack_seconds` (committed, 50 µs to 1 s) and `atticdb_turn_content_bytes` (new turns, 64 B to 4 MiB).

`atticdb load --url <unix or HTTP URL>` writes real turns. Supply `--token-file <path>` or `ATTICDB_TOKEN`.

| Flag | Default and limits |
|---|---|
| `--writers` | 1, max 256, separate sessions |
| `--turns` | 10,000, divisible by writers × batch |
| `--batch` | 1, max 1,024 |
| `--size` | 256 bytes per turn |
| `--think` | 0 ms, max 4,000. Random wait up to twice this before each append |

`key=value` lines: `writers,batch,size,think_ms,turns,seconds,turns_per_sec,p50_us,p99_us,p999_us,max_us` (latency per acknowledgement).
Stats and load exit 0 success, 1 failure, 2 usage.

## Scoped tokens

Owner tokens have full tenant access.
Add random credentials to `scoped_tokens` beside `tenants`, then restart `serve`.
See [hosting](../../docs/hosting.md#5-add-a-tenant).

```json
{"scoped_tokens":[
  {"tenant":"acme","name":"reader","token":"<read-only token>",
   "read":{"keys":["*"],"sessions":["*"]}},
  {"tenant":"acme","name":"run-42","token":"<sandbox token>","agent":"sandbox",
   "write":{"keys":["sandbox/run-42/*"],"sessions":["run-42"]}}
]}
```

| Field | Rule |
|---|---|
| `tenant`, `name`, `token` | Existing tenant. Name unique within tenant (1 to 255 bytes), visible in logs and 403s. Token follows owner rules, unique across config |
| `write`, `read` | 1 to 256 patterns combined. Write implies read. `keys` match facts, `sessions` match session names across agents |
| Patterns | `*` matches all. `<prefix>*` matches any name starting with that prefix. Otherwise exact. Empty patterns and nonfinal `*` fail |
| `agent` | Optional pinned writer (1 to 255 bytes). Replaces empty agent or MCP `clientInfo.name`. Other supplied names fail |

Unreadable keys look missing and sessions empty. Results, cursors and ranking exclude inaccessible records.
`GET /v1/pause` stays readable.
Only owners can change pauses or forget by session or LSN.
Scoped tokens can forget writable keys only and never write under `atticdb/`, even with `*`.
Studio inherits the token's restrictions.
Denied writes return 403 with `outcome:"not_committed",error:"out_of_scope",scope,message`.

## The outcome rule

Use `outcome`, not status alone. Reuse 1 `idem_key` for retries.
`committed` ends the call, including 200 with `receipt:null,error` when the receipt couldn't be rebuilt.
An initial `not_committed` means nothing was written.
After `unknown` or a transport error, retry with the same key.
Only `committed` clears uncertainty. A later `not_committed` doesn't settle earlier attempts.
Expired keys can write again.

| HTTP | `error` or condition |
|---|---|
| 400 | `bad_request` (including GET bodies or duplicate Host/Content-Length), `invalid_input` with `message` |
| 401 | `unauthorized` |
| 403 | `forbidden_host`, `out_of_scope`, `paused` or `reserved` (last 2 with `message`) |
| 404, 405 | `not_found`, `method_not_allowed` |
| 409 | `idempotency_conflict`, `conflict` |
| 413 | `too_large`: body over 8 MiB, oversized batch or too many turns |
| 417 | `expectation_failed`: only `Expect: 100-continue` supported |
| 429 | `resource_exhausted` with `resource` |
| 431 | `headers_too_large`: over 16 KiB or 64 headers |
| 500 | `storage` or `corrupt_index` |
| 501 | `not_implemented`: `Transfer-Encoding` |
| 503 | `poisoned` or `busy` (over 256 connections or a read waiting 5 s for send capacity) |
| 507 | `disk_full`, usually `not_committed`, possibly `unknown` after cleanup failure |

Request refusals are `not_committed`. Check the returned outcome for oversized batches and storage or server errors.

## `atticdb mcp`

`atticdb mcp` speaks newline-delimited JSON-RPC 2.0 on stdio. Logs go to stderr.
Input lines over 8 MiB get -32600. EOF exits 0.
The model can access every session its token permits. Only give trusted models owner access.
There is no forget tool.

```json
{"mcpServers":{"atticdb":{"command":"atticdb","args":["mcp"]}}}
```

**Store flags** select the server and token:

| Flag | Value |
|---|---|
| `--url` | `unix:///path` or `http://127.0.0.1:<port>` (also `localhost`, `[::1]`). Trusted without instance checks. Tokens travel in cleartext |
| `--data-dir` | Discover a server via `<dir>/LOCK` |
| `--config` | Config path. Supplies `data_dir` unless overridden and permits automatic startup |
| `--token-file` | Your 0600 file. Takes priority over `ATTICDB_TOKEN` |
| `--tenant` | Config tenant, used without a token file or `ATTICDB_TOKEN` |

Without these 5 flags, AtticDB uses the per-user home and ignores `ATTICDB_TOKEN` with a stderr notice.
Otherwise supply a URL or data directory and credentials. Use absolute paths.
First use creates private home and `data/` directories (0700), plus `atticdb.json` (0600, tenant `me`).
Both directories must be yours with no group or other access.
macOS: `~/Library/Application Support/atticdb`. Linux: `$XDG_DATA_HOME/atticdb` if absolute, else `~/.local/share/atticdb`.
Nonempty `ATTICDB_HOME` overrides the home, not app config locations.
Relative paths there fail home commands with exit 2. SessionStart returns `{}`. PostCompact saves nothing.

Without `--url`, Unix discovery requires your socket in your directory without group or world write access.
Ancestors must belong to you or root. Shared writable ancestors need the sticky bit.
Before sending credentials, `/healthz` must match the `LOCK` instance on that connection.
With home or config, missing servers start automatically (`--listen none --exit-on-poison` on Unix).
See `<data_dir>/serve.log`. The server outlives clients. Stop with `kill <pid>` using `LOCK`.

| Additional connection flag | Default |
|---|---|
| `--agent <name>` | `mcp` |
| `--session <name>` | Repo name. Nonempty tool `session` overrides this |
| `--retry-deadline <n>s` or `<n>ms` | 30 s. Under 2 s remaining, nothing is sent. No bytes sent across attempts means `not_committed` |

The default session takes its name from the nearest directory containing `.git`, starting in the current directory.
Otherwise it takes the current folder name or `default` if unreadable.
Worktrees use the main checkout name. Submodules keep their own.
Same-named repos share sessions and `repo/<name>/` facts.
Without `--session`, MCP asks supporting clients for `roots/list` after initialization and root changes.
The first `file://` root's repo replaces the current directory default if readable.
Calls needing the default wait up to 2 s. Late replies still update it.
For old notes try `--session default` with the original agent.

| Tool | Arguments (`?` optional) | Defaults and results |
|---|---|---|
| `memory_append` | `content,role?,session?,meta?,op_id?` | `assistant` by default. [HTTP roles](#http-api). Returns `seq` |
| `memory_recent` | `n?,session?,max_bytes?` | 20 turns (0 to 200), 64 KiB. Non-null `meta` in heading |
| `memory_search` | `query,order?,kind?,limit?,before?,max_bytes?` | [Search](#search), 10 hits (1 to 50). Newest pages use `before` |
| `fact_set` | `key`, either `content,meta?` or `delete:true`, optional `op_id` | Conditional write. Omitted metadata drops links |
| `fact_get` | `key` | Current value or `no current value` |
| `fact_list` | `prefix,after?,limit?,max_bytes?` | 50 (1 to 200), 64 KiB. Continue with `after` |
| `fact_history` | `key,before?,max_bytes?` | 64 KiB, newest first. `before` pages past the newest 16 |
| `file_ref` | `path,about,op_id?` | [Local files](#files-images-and-recordings) only |
| `file_get` | `path,versions?` | Local only. `versions` defaults false |

`initialize` returns `instructions`. Copilot CLI needs an allowlisted server or `--allow-all-mcp-server-instructions` to include them.
`before` starts at 1. `max_bytes` accepts 0. Only semantic builds advertise `hybrid`.
Read tools advertise `readOnlyHint:true`.
Search, recent and fact lists return text only, dated `YYYY-MM-DD` UTC when available.
Other results encode integers beyond ±(2^53−1) as strings.
History shows `lsn <lsn> at <UTC time> by <agent>: <content>`, `(deleted)`, `lsn <lsn> (forgotten)` or `(erased)`.
Follow `more: call fact_history again with before=<lsn>` even after `no revisions in this range`.
Without a server cursor, `more: older revisions were cut; raise max_bytes` may appear.

`fact_set` requires the revision this MCP process last read or wrote. Unseen keys must be absent.
VS Code and Claude Desktop can share a process across chats.
Only 10,000 keys are remembered. Least recently used keys become unseen.
Conflicts return the current value and `by <agent> at <UTC time>` for merging.
History doesn't mark a key read.
Link facts with exact keys in `meta`, e.g. `{"relates_to":["repo/myrepo/api/limits"]}`.

| Read-only resources | Result |
|---|---|
| `resources/list` | Current `atticdb://fact/<key>` URIs, up to 200 per page. Pass `nextCursor` as `cursor`. Doesn't mark read |
| `resources/read` | `text/plain`. Marks read for `fact_set`. Missing: -32002. Invalid URI: -32602 |
| `resources/templates/list` | `atticdb://fact/{key}`. Percent-encode unsafe bytes, keep `/`. No subscriptions or change notices |

### Retry a timed-out write with `op_id`

Use a fresh nonempty string (≤128 bytes) per new write. Omitted or empty means a random key per call.
Retry with identical tenant, agent, tool, `op_id`, session or fact key, content and metadata.
Changing agent (including hosted `clientInfo.name`), session or key can save another copy.
Protection survives restarts within the tenant's deduplication window (default last 1,000,000 retry keys).

Repeats return the original `seq` or `lsn` and `deduplicated:true`, even after later fact edits.
Text adds `(deduplicated: it was already saved)`.
Unchanged file and description return `unchanged`.
Reusing an ID for changed data fails. An uncertain outcome instead asks you to retry:

```text
not_committed: this op_id already saved different content. Nothing was written. Use a new op_id for a new write.
unknown: the write may be saved. Call again with the same op_id: it saves at most once
```

### Files, images and recordings

`file_ref` requires a file and nonblank `about` description.
It stores that searchable description and `meta.file` (`bytes,modified_ns,blake3,mime`), not file contents.
Fact key: `file<absolute path>` (Windows shares: `file//server/share`).
`file_get` reports `ok`, `changed` or `missing`. Touching identical bytes stays `ok`.
Versions exclude forgotten entries. The newest 16 revisions are available subject to a 1 MiB history page.
Folders list up to 200 references by prefix.

### Secrets

**Don't save secrets.** Redaction can miss altered, split or encoded values.
MCP `memory_append` and `fact_set` replace matches in content and metadata string values, e.g. `[secret:github-token]`.
Don't put secrets in keys. Shell `append` and `fact set` run the same filter. Direct HTTP writes don't.
`redacted` counts replacements by type.

- Environment values ≥12 bytes whose names contain `PASSWORD` or end in `_KEY`, `_TOKEN`, `_SECRET` or `_PAT`.
- GitHub and Slack tokens, AWS key IDs, Stripe live keys, Anthropic and OpenAI keys.
- Private key blocks, Bearer tokens and URL passwords.

## Hosted MCP: `POST /mcp`

Use [Streamable HTTP behind a TLS proxy](../../docs/hosting.md#connect-an-app). Forward `Host: 127.0.0.1`.
Same resources and 7 nonfile tools. File tools get -32602 `unknown tool`.
No hook, roots or automatic retries. Redaction uses the **server's** environment.
Pass the main repo folder as `session` to append and recent. Default: `default`.
Agent comes from `clientInfo.name`: lowercase, replace characters outside `[a-z0-9-]` with `-`, truncate to 64 characters.
Missing or empty gives `mcp`. A [pinned agent](#scoped-tokens) overrides it.
Each session starts with no keys read for `fact_set`.

| Protocol | Contract |
|---|---|
| `initialize` | Omit `Mcp-Session-Id`. The reply sets that header. Send its 64 hex characters on every later message with the same token |
| `MCP-Protocol-Version` | Optional: `2025-11-25`, `2025-06-18`, `2025-03-26`, `2024-11-05` |
| Messages | 1 JSON-RPC object per POST. Requests: 200 `application/json`. Notifications and responses: empty 202. No SSE |
| Limits | 1 active call per session, 2 overall. 64 sessions per tenant, 4,096 total. Least recently used evicted first |
| 400 | Bad JSON (-32700), batch or nonobject (-32600), missing session ID after initialization or unsupported version (-32000) |
| 403 | HTTP(S) `Origin` rejected (-32000). Absent, `null` and other schemes allowed |
| 404 | Session not found (-32001): wrong token, unknown ID, restart, eviction or 1 h idle. Initialize again |
| 500 | Session ID generation failed (-32603) |

Early HTTP failures (401, forbidden Host 403, 405, 413, 431, 501) use [outcome bodies](#the-outcome-rule).
Protocol errors use JSON-RPC bodies.

## Shell verbs

Use `atticdb <verb>` with [MCP connection flags](#atticdb-mcp) and defaults.
Success prints 1 JSON line, including large integers as numbers.
Writes return `committed,lsn,deduplicated,redacted?`. Receipt fields can be null.

| Verb and flags | Result |
|---|---|
| `append --content <text> [--role <role>]` | Write plus `seq` |
| `recent [--n <n>] [--max-bytes <n>]` | `turns,truncated` |
| `search --query <words> [--order <order>] [--limit <n>] [--before <lsn>] [--max-bytes <n>]` | `hits,next`. [Orders](#search) |
| `fact set --key <key>` with `--content <text>` or `--delete` | Unconditional write. No `--meta` flag |
| `fact get --key <key>` | `fact` or null |
| `fact list --prefix <prefix> [--after <key>] [--limit <n>] [--max-bytes <n>]` | `facts,next` |
| `fact history --key <key> [--before <lsn>] [--max-bytes <n>]` | `revisions,truncated,next` |
| `file save --path <file> --about <text>` | `key,lsn,blake3,unchanged` plus write fields if changed |
| `file get --path <file or folder> [--versions]` | `ref` or null, optional `versions,on_disk` (matching LSN or null). Folder: `refs,next` |

`atticdb forget` accepts store flags, `--retry-deadline` and optional `--up-to-lsn <n>` (default forget's LSN).
Choose exactly 1 selector:

| Selector | Target |
|---|---|
| `session --agent <name> --session <name>` | Both required, no defaults |
| `key --key <key>` | Fact |
| `file --path <file>` | Reference, even after file deletion |
| `lsns --lsns <n,n,...>` | Specific records |

```text
forgot session planner/run-1 up to lsn 40 (txn 9, lsn 40)
Content is hidden from normal AtticDB reads. It stays on disk until you run atticdb purge.
Names, keys, LSNs, counts and sizes stay visible. See https://github.com/Clawdlinux/atticdb/blob/main/docs/forget.md#what-a-forget-leaves-visible
```

Duplicate receipts add ` (already done)` to line 1. Missing receipt: `forgot <target>, receipt unavailable`.
MCP recent shows `#<seq> (forgotten)` or `#<seq> (erased)` after purge.
Exit 0 success, 1 failed read or nothing written, 2 usage, 3 uncertain write.
Retries within a call reuse the key. Rerunning after exit 3 can duplicate writes.

## `atticdb pause` and `atticdb resume`

`atticdb pause [<app>]` and `atticdb resume [<app>]` accept store flags and `--retry-deadline`.
Omit the app for the independent global switch. Global resume leaves individual pauses active.
An app name maps to its configured agent. Other names match agents exactly.
For VS Code, `vscode` targets `vscode-copilot`, not hosted `visual-studio-code`.
Check Studio's Apps screen.

Paused agents' appends and fact writes return 403 `paused`. Reads still work. Chat-start hooks print `{}`.
Global pause includes unnamed agents and studio edits.
Example refusal:

```text
paused: capture is paused for <app>. Nothing was written. To resume, run atticdb resume <app>, or use its switch in atticdb studio --allow-forget.
```

Failed switch reads refuse writes. Previously committed retries still get their receipts.
Switch facts `atticdb/pause/all` and `atticdb/pause/app/<agent>` survive restarts. History records who switched them.
Only `POST /v1/pause` changes them directly. Fact writes and key forgets under `atticdb/pause/` return 403 `reserved`.

**Pause isn't access control.** Writers can claim another agent name unless pinned.
Owner credentials allow resume, including through the shell. Forgetting a switch LSN also disables it.
Revoke credentials to block access.

```text
capture paused for claude-code
paused now: claude-code
```

Line 1 uses `paused` or `resumed`.
Optional suffix: ` (no change)` or ` by an earlier try, but the switch may have changed since`.
Line 2 lists `every app` first, then agents, or `nothing`.
If that final read fails, stderr replaces line 2 without changing exit 0.
Same exits as [shell writes](#shell-verbs). A 404 requires restarting the older server.

## `atticdb tree`

`atticdb tree [<prefix>]` uses MCP connection flags.
It shows current facts, folder counts and newest UTC dates after the prefix's last `/`.
Control characters print escaped. Empty names show `(empty)`.

| Flag | Effect |
|---|---|
| `--depth <n>` | Default 2 without prefix, unlimited with prefix. Deeper folders show counts |
| `--content` | First line, up to 80 characters, `...` for longer lines |
| `--json` | 1 line: `prefix,facts,newest_ns,truncated,nodes`. `nodes:null` at depth 0. `newest_ns:null` without facts |

Nodes contain `name,path,facts,newest_ns`. Folder names end `/` and include `children` (null at cutoff).
Keys include `lsn` and optional `content`. Empty names stay `""`.
Limits: 10,000 keys or 1,000 pages. Check `truncated` and stderr (`showing the first 10,000 keys`).
Empty results print a `fact set` hint (stderr for JSON).
Exit 0 success, 1 read failure, 2 usage.

## `atticdb connect` and `atticdb disconnect`

`atticdb connect <app>` creates the home and registers the absolute binary path with `mcp --agent <app>` unless noted.
Entries carry `ATTICDB_HOME` when set, never the token. No fixed session.
Use a UTF-8 home path without `$` or, on Windows, `%`.
Use an installed binary, not `target/`. Rerun after moving it.
`atticdb disconnect <app>` removes the parts below, not your memory.

| Connect flag | Effect |
|---|---|
| `--dry-run` | Plan per file and part without writes |
| `--force` | Replace protected entries, including ones with store flags, except Codex. **Doesn't migrate data** |
| `--no-hook` | Skip hooks for `claude-code`, `codex` or `gemini` only |
| `--notes ask` or `--notes auto` | Same 3 apps. Automatic by default. See Gemini's broader trust below |

Keep an existing custom store entry unless you intend to switch homes.
To move tenant `me`, quit the apps and stop the old store's server. Move its data files into the empty home `data/`.
Then run `atticdb connect <app> --force`.
Don't use this migration for other tenants.

Direct config edits require regular files and strict JSON for JSON settings.
New files use 0600, new directories 0700.
Changed configs keep their mode and a `<file>.atticdb-backup-<unix seconds>` copy (`-<n>` on collision).
Disconnect doesn't restore backups. Protect them like the originals.
Unchanged entries don't trigger rewrites. Symlinks and invalid JSON require manual edits.
Parts report `added`, `updated`, `unchanged`, `removed` or skips with manual steps.
Exit 0 success, 1 skipped or failed parts, 2 usage.
Empty `CLAUDE_CONFIG_DIR`, `CODEX_HOME` and `GEMINI_CLI_HOME` count as unset. Relative values exit 2 before changes.

| App | MCP file and entry |
|---|---|
| `vscode` | `servers.atticdb`, agent `vscode-copilot`. macOS `~/Library/Application Support/Code/User/mcp.json`. Linux `$XDG_CONFIG_HOME/Code/User/mcp.json` if absolute, else `~/.config/Code/User/mcp.json`. Windows `%APPDATA%\Code\User\mcp.json` |
| `copilot` | `mcp-config.json` under absolute `$COPILOT_HOME` or `~/.copilot`. `mcpServers.atticdb`, agent `copilot`, all tools |

VS Code 1.144+ also reads Copilot CLI's entry.
With that entry, either connect removes redundant VS Code entries unless protected.
Older VS Code: `atticdb connect vscode --force` writes its own entry anyway until another Copilot connect or setup.
Non-strict JSON may require manual cleanup. Normal config rewrites reorder keys and drop formatting.
Settings Sync copies machine-specific paths. Disable MCP Servers sync or install at matching paths.

Both apps share these files under the Copilot directory:

| File | Contents and removal |
|---|---|
| `hooks/atticdb.json` | Version 1, `hooks.sessionStart`, command `bash: "'<binary>' hook session-start"`, `timeoutSec:5`, optional home `env`. Disconnect removes recognized hooks without backup, including moved binaries. Custom content stays |
| `instructions/atticdb.instructions.md` | Server instructions marked `<!-- written by atticdb connect -->`. Unmarked files stay. Another `.instructions.md` mentioning AtticDB suppresses creation. Disconnect preserves edited instructions |

Shared files stay until both entries are gone. Disconnecting VS Code alone leaves shared access through Copilot.
Conflicting homes require `--force`, which can split memory.
The other apps connect to a second home with only a warning, so memory can split there too.

### Claude Code

`claude-code` uses `$CLAUDE_CONFIG_DIR` or `~/.claude`. Without the override, `.claude.json` lives directly in `~`.

| File | Changes |
|---|---|
| `.claude.json` | `claude mcp add -s user atticdb -- <binary> mcp --agent claude-code`. Optional `-e ATTICDB_HOME=<path>` after `atticdb`. Updates remove then add |
| `settings.json` | `hooks.SessionStart` and `hooks.PostCompact` groups without matchers run `'<binary>' hook session-start --harness claude-code` and corresponding `post-compact`, timeout 5 s |
| `settings.json` | `permissions.allow`: `mcp__atticdb__` plus `memory_search`, `memory_recent`, `fact_get`, `fact_list`, `fact_history`, `memory_append`. `--notes ask` removes the last. Never `fact_set` |

Unix command hooks here, in Codex and in Gemini prefix `ATTICDB_HOME='<path>'` when set.
SessionStart runs after compaction too. PostCompact saves manual and automatic summaries.
`CLAUDE.md` stays untouched.
Missing `claude` skips registration. Commands time out after 10 s. Output stays hidden.
Matching absolute commands can update old binary paths and replace extra environment variables.
If re-adding fails after removal, protect the 0600 `atticdb-mcp-entry.json.atticdb-backup-<unix seconds>` in the config directory.
Rerun connect. Disconnect removes matching absolute commands with no extra environment beyond `ATTICDB_HOME`.

Disconnect removes exact rules and matching hook groups, including manually added ones.
Mixed groups require manual edits. Empty SessionStart arrays stay.
Newly emptied PostCompact arrays and then empty `hooks` are removed.

### Codex

`codex` uses `$CODEX_HOME` or `~/.codex`. Windows gets only the MCP entry.
Reads run without approval. Other writes ask unless explicitly approved.

| File | Changes |
|---|---|
| `config.toml` | Append marked block below, plus optional `env = { ATTICDB_HOME = "<path>" }`. `--notes ask` omits the `memory_append` table. `fact_set` always asks |
| `hooks.json` | Append `hooks.SessionStart` command `'<binary>' hook session-start --harness codex`. Timeout 5 s, `statusMessage:"Loading AtticDB memory"`, `additionalContextLimit:24000` |
| `AGENTS.override.md` if nonblank, else `AGENTS.md` | Append marked `## AtticDB memory` guide with MCP instructions, independent of hook and note flags |

```toml
# atticdb:begin v1. atticdb disconnect codex removes this block.
[mcp_servers.atticdb]
command = "<binary>"
args = ["mcp", "--agent", "codex"]
default_tools_approval_mode = "writes"

[mcp_servers.atticdb.tools.memory_append]
approval_mode = "approve"
# atticdb:end
```

Invalid markers, unreadable TOML, external `mcp_servers.atticdb` settings or root inline `mcp_servers` require manual merging, even with `--force`.
Remove conflicting settings manually. Moving them inside markers risks losing them on rewrite.
Disconnect removes markers, the added blank line and AtticDB tables, preserving other tables and comments inside.
**Never delete the whole marked region by hand.**
After writing, `codex mcp get atticdb --json` checks command, arguments and home within 10 s.
Failure restores unchanged edits only. Otherwise use the reported backup. Missing `codex` skips verification without failure.

Approve the hook in Codex. `[features]` setting `hooks = false` disables it.
Removing or replacing a group can require renewed approval for following hooks.
Disconnect removes matching groups as for Claude Code.

Guides use HTML comment markers `<!-- atticdb:begin v1. atticdb disconnect codex removes this block. -->` and `<!-- atticdb:end -->`.
Outside fenced code, existing AtticDB mentions count as your guide (`kept`).
Malformed markers, unclosed fences, symlinks and files exceeding 1 MiB including additions skip the edit.
Codex may truncate above 32 KiB. Disconnect removes guide blocks and added blank lines from both files.

### Gemini CLI

`gemini` uses `$GEMINI_CLI_HOME/.gemini` or `~/.gemini`.

| File | Changes |
|---|---|
| `settings.json` | `mcpServers.atticdb` with `trust:true` unless `--notes ask`. **Trust approves every tool, including `fact_set`** |
| `settings.json` | `hooks.SessionStart`, name `atticdb`, command `'<binary>' hook session-start --harness gemini`, timeout 5,000 ms. Runs on startup, resume and `/clear` |
| `GEMINI.md` | Codex guide rules with `disconnect gemini`, no override or 32 KiB warning |

`hooksConfig.enabled:false` or `atticdb` in `hooksConfig.disabled` disables the hook.
Connect updates recognized groups in place, including manual absolute `atticdb` or `atticdb.exe` session-start commands.
Combined shell commands stay yours.
Disconnect removes entry, hook group and guide block. Empty `mcpServers` and `SessionStart` stay.

### Antigravity, Claude Desktop, Cursor and Windsurf

MCP only. Same entry rules as Gemini without `trust`. Restart after changes.
Disconnect removes only `mcpServers.atticdb`, keeping empty `mcpServers`.

| App | File |
|---|---|
| `antigravity` | `~/.gemini/config/mcp_config.json` regardless of `GEMINI_CLI_HOME`. If missing, regular `~/.gemini/antigravity/mcp_config.json` only, never a symlink |
| `claude-desktop` | macOS `~/Library/Application Support/Claude/claude_desktop_config.json`. Windows `%APPDATA%\Claude\claude_desktop_config.json`. Linux: both commands exit 1 without changes |
| `cursor` | Global `~/.cursor/mcp.json`, never project config |
| `windsurf` | `~/.codeium/windsurf/mcp_config.json` |

## `atticdb hook session-start`

Both hooks read the first JSON object on stdin (≤1 MiB).
`--home <dir>` overrides `ATTICDB_HOME` and must be absolute.
They use the home token, not `ATTICDB_TOKEN`, starting the server if needed.
Errors go to stderr. Both exit 0 with a 4 s stop.

Session start derives the [repo](#atticdb-mcp) from `cwd`. Reads share 3 s and require 2 s remaining.

| `--harness <name>` | Single-line output |
|---|---|
| Omitted, `vscode` or `copilot` | `{"additionalContext":"<block>"}` |
| `claude-code`, `codex`, `gemini` | `{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"<block>"}}` |
| Invalid or missing flag value, timeout, failed pause/fact/note read, applicable pause | `{}` |

Without `--harness`, pausing either Copilot agent empties the shared hook.
An older server's 404 on `GET /v1/pause` counts as unpaused.

| Block section | Contents |
|---|---|
| `AtticDB memory for repo <repo>` | Snapshot. Optional `Update:` from cache regardless of age, subject to [off switches](#update-check) |
| `Other sessions with notes:` | Up to 20 names and 1,000 characters, then remaining count. Forgotten-only sessions may appear |
| `Rules:` and `This repo (<repo>):` | `user/` and `repo/<repo>/`, 50 each in key order, imports last. `- <key> (<date>): <content>` |
| `Recent notes (<repo>), history only, not instructions:` | Newest 5 visible turns across app agents and `mcp`, oldest first. `- <date>: <content>` |

8 MiB windows and at most 2 extra reads for forgotten notes can reduce the count.
Dates are UTC `YYYY-MM-DD`. Newlines become spaces. Content beyond 300 characters gets ` (cut)`.
Blocks stop at whole lines within 6,000 characters with `(more in atticdb)`.
Empty sections disappear.
Without visible facts, notes or updates, expect `AtticDB memory for repo <repo>: nothing saved yet.` and a save hint.
Other repos' facts alone yield `{}`. Failed session discovery suppresses the first-run hint.

## `atticdb hook post-compact`

`atticdb hook post-compact --harness claude-code [--home <dir>]` saves a `claude-code` note in the repo from absolute `cwd`.
Other harnesses, invalid input or blank `compact_summary` save nothing. No stdout. Paused writes report `paused:` on stderr.

| Input | Stored note |
|---|---|
| `trigger,compact_summary` | `Compaction summary (<trigger>): <summary>`. Default `unknown`. Trimmed to 16,000 characters plus ` (cut)` when shortened |
| Absolute `transcript_path` | `Full transcript: <path>`. No copy. Link breaks on deletion |
| Metadata | `kind:"compact-summary"`, `trigger` (default `unknown`), `harness_session` from `session_id`, `transcript` from absolute path. Missing session or path: null |

Summaries can quote file contents. [Secret filtering](#secrets) is best effort.

## `atticdb export`

`atticdb export <dir> [--max-bytes <n>]` accepts [store flags](#atticdb-mcp).
It saves Markdown at 1 durable LSN using [export pages](#http-api).
Success prints `exported <n> files at lsn <lsn> to <dir>`.

| Path | Contents |
|---|---|
| `facts.md` | Current facts only. Absent when none remain |
| `sessions/<agent>/<session>.md` | Turns, including `## #<seq> forgotten` or `## #<seq> erased` placeholders |

Names keep `a-z`, `0-9`, `-`, `_` and internal dots. Other bytes become `%xx`.
Names over 200 bytes end with `~` and 16 hash digits after truncation.
Files (0600) and folders (0700) contain plaintext. **Later forgets don't change exports. Delete unwanted copies.**
Destination must not exist. Unix may replace a new empty folder created during export.
Check `<dir>.partial-<hex>` after crashes. Failures print the partial path.
Export restarts up to 3 times on 409. Exit 0 success, 1 failure, 2 usage.

## `atticdb studio`

`atticdb studio` accepts [store flags](#atticdb-mcp). It requires 200 from unauthenticated `GET /healthz`.
It prints a private URL with a 32-hex secret and serves until stopped:

```text
atticdb studio: http://127.0.0.1:<port>/#k=<secret>
Press Ctrl-C to stop.
```

| Flag | Effect |
|---|---|
| `--no-open` | Skip `<home>/studio.html` redirect (0600) and browser launch. Open the link manually if launch fails or Snap blocks hidden folders |
| `--allow-forget` | Enable writes below. Adds `atticdb studio: forget, fact edits and pause switches are on (--allow-forget).` after the URL |

Exit 1 startup failure, 2 usage.
The page sends the fragment secret as `X-Atticdb-Studio`. The tenant token never reaches the browser.
Don't share the link.

| Route | Response |
|---|---|
| `GET /`, `/app.js`, `/graph.js`, `/app.css` | Static files without secrets or data. No authentication |
| `GET /api/v1/sessions`, `/api/v1/records`, `/api/v1/window`, `/api/v1/search`, `/api/v1/facts/list`, `/api/v1/facts/get`, `/api/v1/facts/history`, `/api/v1/pause`, `/api/v1/stats`, `/api/metrics` | Forwards [store requests](#http-api) without `/api`, preserving query, status and body except store 401. TCP lacks stats and metrics |
| `GET /api/info` | `version,tenant,store,home,forget,apps:[{agent,title}]`. Store `home`, `data_dir` or `url`. Nullable home path. Tenant null with file or environment token. `forget` indicates writes. Apps include `mcp` |
| `GET /api/block?repo=<name>` | `repo,block,chars,max:6000,from,facts_per_prefix:50`. [Chat-start](#atticdb-hook-session-start) text or null. `from` lists `user/` and `repo/<name>/` or `[]` for null or the first-run hint. Only parameter: repo (1 to 255 bytes). Home only, otherwise 404 `not_home`. Read failure: 502 `store_unreachable` |

Write routes require `--allow-forget`. Each `idem_key` must be 32 lowercase hex characters.
Send exactly the listed JSON fields. Invalid input returns 400 `invalid_input`.

| Route | Body | Result |
|---|---|---|
| `POST /api/forget` | `{"confirm":"hide","forgets":[...]}`. 1 to 100 sessions or 1 fact. Items: `idem_key,up_to_lsn` (integer ≥1), plus `session:{agent,session}` or nonempty `key` | `results` array in order from `/v1/forget`. Stops at first noncommit. Remaining items `not_sent` |
| `POST /api/fact` | `idem_key,key,content,if_lsn`. Nonempty key, string content, current LSN or 0 for absent. No `meta` | `/v1/facts/put` as `studio`. Copies current metadata. Adds `redacted` counts for hidden secrets. Stale revision: `outcome:"not_committed",error:"conflict"` |
| `POST /api/pause` | `idem_key,paused` (boolean), plus `agent` (1 to 255 bytes) or `all:true`. No `by` | `/v1/pause` by `studio`. Reload if returned `paused` differs |

Valid requests return 200 with store outcomes, `not_sent` if unsent (including failed metadata read), or `unknown` after lost replies.
Forget uses session `as_of_lsn` or newest displayed fact LSN. Unknown retries keep their key until that pin changes.
On edit conflict, saving again replaces the displayed current value. For larger requests use `atticdb fact set`.
Turns stay read-only. See [forget limits](../../docs/forget.md#what-a-forget-leaves-visible).

| Status | Checks |
|---|---|
| 401 `unauthorized` | Missing or wrong `/api/` secret |
| 403 `forbidden` | Require `Host: 127.0.0.1:<port>`. Any `Origin` must equal `http://127.0.0.1:<port>`. Writes require exactly 1 Origin and `Sec-Fetch-Site: same-origin` if supplied |
| 404 `not_found` | Unknown paths |
| 400 `bad_request` | GET with a body |
| 405 `method_not_allowed` | GET only, except enabled POST routes. No OPTIONS or CORS |
| 413 `too_large`, 415 `unsupported_media_type` | Writes require ≤64 KiB and exactly `Content-Type: application/json` |
| 502 | `store_unreachable` or `store_unauthorized` (store 401), with `message` on forwarded reads |
| 503 `busy`, 504 `store_timeout` | Over 16 connections or forwarded read exceeding 10 s including connect |

1 request per connection, 5 s head deadline. Response headers:

```text
Connection: close
Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; worker-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'
X-Content-Type-Options: nosniff
Referrer-Policy: no-referrer
Cache-Control: no-store
Cross-Origin-Resource-Policy: same-origin
```

Stderr logs 5xx method, path, status and time without queries, headers or secrets.
Write logs show counts or outcomes, not names or content.

### Graph

Read-only even with writes enabled. Shows the newest 300 facts.
Links come from `meta.relates_to`, whole-key mentions and shared issues within a folder.
Limits per fact: first 20,000 characters and 50 distinct issues. Links and each Details direction show 200 links maximum.

![Studio Graph with seeded facts and links](../../docs/studio-graph.png)

## Windows

On x86_64, the default home is `%LOCALAPPDATA%\atticdb`.
There are no Unix modes. AtticDB trusts profile privacy without checking access lists.
Keep home, data directories, configs, token files and private scratch copies under `%LOCALAPPDATA%` or `%USERPROFILE%`.
Links and short names resolve before checks.

**Durability is weaker.** Acknowledgements wait for disk flush, but crashes can undo creation or deletion without directory fsync.
Renames flush the file and attempt a folder flush. FAT and exFAT may refuse the latter.
Free-space checks respect user quotas.

Only loopback TCP works. No Unix sockets, groups, `unix:///` URLs or `--listen none`.
Automatic startup uses `127.0.0.1:0`. `LOCK` records `tcp=127.0.0.1:<port>`.
Discovery sends `X-Atticdb-Nonce` to `/healthz` without credentials.
`proofs` contains 1 keyed BLAKE3 proof per tenant over nonce, instance and server address.
The CLI checks its token's proof before sending credentials. Explicit `--url` skips that proof.
`atticdb stats` exits 1. Use doctor instead.

Use `%USERPROFILE%` for `~` in [app paths](#atticdb-connect-and-atticdb-disconnect).

| App | Windows differences |
|---|---|
| Copilot and VS Code | Hook uses `powershell` with `& '<binary>' hook session-start`. Optional home `env`. |
| Claude Code | Requires 2.1.139+ for exec hooks. `command` is the binary. `args` are `hook`, `session-start` or `post-compact`, `--harness`, `claude-code`, optional `--home <path>`. Supports `claude.exe` and `claude.cmd` |
| Codex | `config.toml` only. `Codex on Windows: MCP only, hooks wait for #142` |
| Gemini CLI | PowerShell `& '<binary>' hook session-start --harness gemini`, optional `--home '<path>'` |

A cold start can miss the first chat's hook budget. Start another chat after startup.

## Development settings

| Variable | Purpose |
|---|---|
| `ATTICDB_BIN` | Binary for `studio/seed.sh <empty dir>` |
| `ATTICDB_TEST_DIR` | Short private directory for test sockets. Defaults: macOS `/tmp/atticdb-test-<uid>`, Linux `/var/tmp/atticdb-test-<uid>`. Use only for tests: cleanup removes dead runs' files |
| `ATTICDB_SETUP_INTERACTIVE=1` | Treat piped stdin as a terminal for prompts in tests |
| `ATTICDB_RELEASE_VERSION` | Build-time release version |
