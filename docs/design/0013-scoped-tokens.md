# 0013: Scoped tokens

Status: built on branch feat/scoped-tokens, 2026-11-30. Part of #35. It's the gate for the team tenant that 0012 section 5 picks ([draft PR #280](https://github.com/Clawdlinux/atticdb/pull/280)). Decision D126.

Line numbers below are at `f025efe`, before this change.

## Problem

A token grants its whole tenant.
- `Auth::tenant` hashes the presented token and returns a tenant name, nothing else (`auth.rs:59-75`). `api::check` turns that into the route's tenant (`api.rs:120`), and every handler runs as it (`api.rs:138-163`).
- So 2 people on 1 tenant have the same power. Either can overwrite the other's facts, flip a pause switch (`pause.rs:148`), or forget any record by LSN (`api.rs:564`).
- Untrusted code in a sandbox gets no token at all today (D79). With one it could read every session and fact (#35, OWASP ASI06).

## Who

1. **A team of 2 to 20 developers sharing 1 hosted tenant.** The layout is from 0012: `team/`, `repo/<repo>/`, `kb/` and `user/<member>/`. Each member's agents read the whole tenant. They write their own `user/<me>/` and the shared folders, never another member's `user/`.
2. **Untrusted code in a sandbox (#35).** It gets 1 session and 1 key prefix. Nothing else exists for it.

The tenant's owner keeps today's token, with full access.

## Design

### Config

A new top-level `scoped_tokens` list in `atticdb.json`, beside `tenants`. Each entry names a tenant from `tenants`:

```json
{
  "tenants": [{"name": "acme", "token": "<owner token>"}],
  "scoped_tokens": [
    {"tenant": "acme", "name": "alice", "token": "<alice's token>",
     "read": {"keys": ["*"], "sessions": ["*"]},
     "write": {"keys": ["user/alice/*", "repo/*", "team/*", "kb/*"], "sessions": ["*"]}},
    {"tenant": "acme", "name": "run-42", "token": "<sandbox token>", "agent": "sandbox",
     "write": {"keys": ["sandbox/run-42/*"], "sessions": ["run-42"]}}
  ]
}
```

| Field | Meaning |
|---|---|
| `tenant` | A name from `tenants`. Required. |
| `name` | 1 to 255 bytes, unique per tenant. Shown in 403s and log lines. Not a secret. |
| `token` | Same rules as a tenant token: 32 to 1024 visible ASCII bytes, unique across the whole file. |
| `agent` | Optional. The only agent this token writes as. An empty agent in a body becomes this one. Another one gets 403. |
| `read` | Optional `{keys, sessions}`. Fact keys and session names this token reads. |
| `write` | Optional `{keys, sessions}`. Keys it may put, delete or forget. Sessions it may append to. |

- **Patterns:** `*` is everything. `foo/*` is every name starting with `foo/`. Anything else is 1 exact name. A `*` anywhere but the end is refused at load.
- **A token reads what it may write.** The read set is `read` plus `write`. So the sandbox above needs no `read`.
- An entry with no pattern at all is refused at load. So is an unknown field, or more than 256 patterns in `read` and `write` together. A scoped search checks every session and fact key against them, so the cap bounds its cost.
- Sessions are matched by session name, for every agent. Turns have no member owner.

### Roles

Roles are recipes, not a feature. Each is 1 entry.

| Role | `read` | `write` | `agent` |
|---|---|---|---|
| owner | the tenant's own token, as today | | |
| member `<me>` | keys `*`, sessions `*` | keys `user/<me>/*`, `repo/*`, `team/*`, `kb/*`; sessions `*` | none: a member runs many apps |
| read-only | keys `*`, sessions `*` | none | none |
| sandbox | none | keys `sandbox/<run>/*`, sessions `<run>` | `sandbox` |

Members get `kb/*` because 0009 Phase 2 has any connected agent run the curate prompt. They get every session because notes go to `session=<repo>`, shared by the team (D110).

### Where the check runs

- `Auth` hashes every token once at start, as now (`auth.rs:31-37`). It returns the tenant and the token's scope, or no scope for a tenant token. The compare stays constant time over every token.
- `api::check` runs on the head, before the body is read (`serve.rs:189-197`). It refuses what a token can't do on any body: a write route with no write patterns, and `POST /v1/pause`.
- The key, session and agent live in the body. They're checked right after the parse and before the engine sees anything. Reads have no body. Their filter runs inside the engine's walk, as below.
- `api::dispatch` runs the head check again. The in-process transport behind `/mcp` calls `dispatch` directly (`client.rs:1114-1120`), so it gets the same rules.

### Route by route

| Route | Scoped token |
|---|---|
| `POST /v1/append` (1 batch) | `session` must be in the write set. `agent` must match the pin. Else 403. |
| `POST /v1/facts/put`, `/delete`, CAS (`if_lsn`) | `key` must be in the write set and not under `atticdb/`. `agent` must match the pin. CAS changes nothing here: it's a put. |
| File refs (`file_ref`) | A fact put under `file/`, so the key rule. `/mcp` doesn't list it (0010). The member recipe leaves `file/` out: a path on 1 laptop means nothing to the team. |
| `POST /v1/forget` | By `key`: the key rule. By `session` or `lsns`: 403. An LSN can name any record, and a session's notes belong to the whole team. The owner forgets those. |
| `GET /v1/facts/get`, `/history` | A key outside the read set reads as missing: `fact: null`, no revisions. |
| `GET /v1/facts/list` | The list is narrowed per read pattern. Each prefix pattern that meets the query's prefix is listed on its own. Each exact key is read with a get. The results merge in key order. Nothing outside is walked, so every `next` is a readable key. |
| `GET /v1/window` | A session outside the read set reads as empty. |
| `GET /v1/search` | The engine walk skips hits outside the read set, as if they weren't there (`Engine::search_in`). They fill no page, and `next` is a visible hit's LSN. The one exception is a page that runs out of visits. Its `next` is the last LSN it read. In the walk, that's a tape position shared by all tenants, as it is for owners today. Among the word index's candidates, it's a readable record: candidates the token can't read are never visited. Relevance and hybrid order weigh words only by readable records. See "Ranked search" below. |
| `GET /v1/records` | Same as search, by `Engine::records_in`. |
| `GET /v1/sessions` | The engine skips sessions outside the read set, totals included (`Engine::sessions_in`). `next` is a visible session. |
| `GET /v1/export` | The engine skips entries outside the read set (`Engine::export_in`). They use no byte budget, and `next` names a visible fact or session. |
| `GET /v1/pause` | Open. The chat-start hook reads it (`hook.rs:227`), and it only says which apps are paused. |
| `POST /v1/pause` | 403 before the body. Owner only. |
| `GET /v1/stats`, `/metrics` | No change: Unix socket only, no token (`api.rs:114-118`). |
| `POST /mcp` | Allowed. The session keeps the token's scope, and each tool call goes through `dispatch`. The pin replaces the agent from `clientInfo.name` (`mcp.rs:243`). A session id only works with the token that made it, not with another token of the tenant. |
| Studio | Studio has no route of its own. It forwards with its token (`studio.rs:65-79`). Its owner powers are pause and forget by session or LSN (`studio.rs:470`, `494`), which need the owner token. With a scoped token it reads a filtered store, and those get 403. |
| Chat-start hook | It reads `user/`, `repo/<repo>/`, windows, sessions and pause (`hook.rs:227`, `hook.rs:291-339`). All are filtered as above, so nothing outside the scope reaches the block. Today it always uses the home's own tenant token (`client.rs:533-536`). |

Reads never 403 on scope. A scoped token sees a store that holds only its scope. That also means it can't probe for keys outside it.

No cursor names what a token can't read. Filtering a page after the engine builds it isn't enough. The engine's `next` would still name the next hidden key or session. So the filter runs inside the walk, through 1 engine trait, `View`. A tenant token reads through `Everything`, so its pages don't change.

### Ranked search

Filtering hits isn't enough for `order=relevance`. A word's IDF comes from `N` and `df`, and those counted every record of the tenant. So a token could probe a word it can't read. It writes 2 records: `ref` holds a word only it has, `cand` holds the probe word. If the probe word is in hidden records, its weight drops, and `ref` ranks above `cand`. Repeating the `ref` word gives counts. Hybrid order leaked the same way, and hidden records also took ranks in both fused lists.

So for a scoped token, the word index counts only what the token reads:
- The index keeps each record's owner: its session or fact key. That's 12 bytes per record, plus each owner's name once, inside `search_index_mib`.
- Per query, the engine asks the token's `View` once per session and fact key the index holds. `N` sums the records of the owners it sees. `df` and the index's candidates keep only their LSNs. A hidden record never scores, and uses no visit.
- Hybrid order drops vectors of records the token can't read before it fuses. A record above the word index's watermark counts as readable only if the walk read it.
- A token that reads every key and session (`*` and `*`) and the owner skip all this. Their results don't change.

We didn't refuse `order=relevance` for scoped tokens. It's the default for `memory_search` and `atticdb search`, so refusing it would break search on every scoped `/mcp` session. The exact count costs 1 pattern match per owner per query, the same as `GET /v1/sessions` does today.

### The 403

```json
{"outcome": "not_committed", "error": "out_of_scope", "scope": "alice",
 "message": "token alice may not write key user/bob/notes. It writes keys user/alice/*, repo/*, team/*, kb/* and appends to sessions *"}
```

`scope` is the entry's `name`. The message names the patterns that were checked. Nothing was written.

### Reserved keys and escalation

- Today only `atticdb/pause/` is refused, for every token (`pause.rs:16-26`, `api.rs:503`, `api.rs:533`). A scoped token can't write anything under `atticdb/`, even with `*`.
- The scope lives only in the config file. No route writes it, so a token can't change its own scope.
- `/mcp` sessions are stored per tenant today (`hosted.rs:61-87`). They're now bound to the token too, so a scoped token can't use the owner's session.

### Token storage

Kept as is. Tokens sit in the 0600 config, checked on the open handle (`config.rs:198-211`), and are hashed once in memory (`auth.rs:36`). There's no token store the server manages.
- Hashing at rest wouldn't protect much. Whoever can read `atticdb.json` can read `data/` beside it.
- The home's client reads the owner token from the same file (`client.rs:533-536`), so that one can't be a hash.
- There's no CLI to make a hash. Revisit when an API issues tokens (0012 section 1).

### Backward compatible

A config without `scoped_tokens` loads and behaves as before. Tenant tokens keep full access. An older `atticdb` refuses a config with `scoped_tokens`, as it refuses any unknown field (`config.rs:286`). So a downgrade can't serve scoped tokens as owners.

## What it doesn't do

- **No users, RBAC, OAuth or issuing API** (#35 "Not in scope"). Roles are recipes in this doc.
- **No CLI to mint, list or revoke.** There's no token CLI today, only `atticdb init` for a new config (`main.rs:64`). Edit the config and restart, as for tenants (`docs/hosting.md` steps 5 and 6).
- **No member owner on turns.** A turn has an agent and a session, not a person. A member can't forget a session or by LSN, so a pasted secret in a note needs the owner.
- **Members see each other's `user/<member>/`.** The hook reads all of `user/` (`hook.rs:254`). In a team tenant each chat starts with every member's rules. Reading only `user/<me>/` needs the hook to know `<me>`. That's a follow-up.
- **No write-only tokens.** A token reads what it writes.
- **No per-token quotas.** One token can still fill the tenant (#211 caps per session).
- **MCP instructions still call `team/` reserved** (`mcp.rs:338`). Agents of a team tenant need a different line. That's a prompt change, with its own eval.
- **Search time can hint at how common a word is in hidden records.** A scoped search builds the full candidate list, then drops what the token can't read (`engine.rs:1723`, `:1783`). A word in 20,000 hidden turns took about 14 ms against 1 ms for an absent word in a debug build. A word in 1 hidden record is within noise, so a token can't confirm a single record. Keeping postings per owner would close it. Not done, since the signal is coarse and needs many queries.
- **No log of who wrote what.** The log line names the token: `tenant=acme token=alice`. It's written only with `--log-requests` or on a 5xx (`serve.rs:250-262`).
