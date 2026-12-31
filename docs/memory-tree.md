# Memory tree

AtticDB saves facts under keys that work like folder paths, such as `repo/myrepo/tests/runner`.
This page says which top-level folders to use, what each one is for, and how to see the tree.

## The folders

| Key | What goes there | Loaded at chat start |
|---|---|---|
| `user/<topic>` | Your preferences and style, for every repo. In a team tenant, `user/<member>/<topic>` | Yes, in every repo |
| `repo/<repo>/<area>/<topic>` | 1 project's rules and decisions | Yes, in that repo |
| `agent/<agent>/<topic>` | Notes for 1 app only | Not yet |
| `team/<topic>` | A team's shared rules, in a team tenant | Not yet |
| `kb/<topic>` | Pages an agent curates from notes, later (0009 Phase 2) | Not yet |
| `atticdb/` | Reserved for AtticDB itself | Don't write here |

`<repo>` is the main folder name of the repo you work in. A git worktree uses its main repo's name.
`<area>` is optional. Add it once a repo has many rules, as in `repo/myrepo/api/retry` and `repo/myrepo/api/timeouts`.
`<agent>` is the app's agent name, the one studio's Apps screen shows, such as `copilot` or `claude-code`.

### `user/`

Rules that hold wherever you work: commit style, writing style, review habits.

```sh
atticdb fact set --key user/commits --content "Sign off with git commit -s."
atticdb fact set --key user/writing --content "No em dashes. Short sentences."
```

### `repo/<repo>/`

Rules and decisions for 1 project: how to test it, what was decided and why.

```sh
atticdb fact set --key repo/myrepo/tests/runner --content "Run cargo test before a PR."
atticdb fact set --key repo/myrepo/decisions/search --content "No index. A scan answers in under 2 s."
```

### `agent/<agent>/`

Notes 1 app keeps for itself, such as a tool quirk only that app hits.
Chat start doesn't load them. An agent reads them with `fact_list` and prefix `agent/<agent>/`.

### Team tenants

A team can share 1 hosted tenant, with a scoped token per member (design [0013](design/0013-scoped-tokens.md)).
Then each member's rules go under `user/<member>/`, and rules for everyone go under `team/`.
A member's token reads the whole tenant. It writes only `user/<member>/`, `repo/`, `team/` and `kb/`, so nobody can change another member's `user/` folder.
Chat start still reads all of `user/`, so each member's chat sees the others' rules too.
[Scoped tokens](../crates/atticdb/README.md#scoped-tokens) has the config.

### `atticdb/`

Reserved for AtticDB's own keys. The pause switches live under `atticdb/pause/`.
Fact writes and forgets under `atticdb/pause/` are refused with `reserved`. Only `POST /v1/pause` writes them. `atticdb pause`, `atticdb resume` and studio's switches send it.
A scoped token can't write anywhere under `atticdb/`.
Keep your own facts out of `atticdb/`.

## What chat start loads

The chat-start hook builds its block from 2 folders: `user/` and `repo/<repo>/`.
It reads at most 50 keys from each, in key order. Under `repo/<repo>/`, keys outside `repo/<repo>/imported/` come first. Those are your own facts. Then the sections `atticdb setup` imported fill the slots left, so an import never pushes out a decision.
Then it adds the newest notes.
The whole block stops at 6,000 characters, so a large folder can be cut further.
Keep rules short, and split a large folder by `<area>` so the important keys sort first.

[Automatic handoff](../crates/atticdb/README.md#automatic-handoff) can add a separate history block in Claude Code and Codex.
It's off by default. It reads local session records without saving them in memory.

## See the tree

`atticdb tree` prints the tree with a fact count and the newest change date per folder:

```sh
atticdb tree                    # the top 2 levels
atticdb tree repo/myrepo/       # 1 folder, every level
atticdb tree user/ --content    # with the first line of each value
```

[`atticdb tree`](../crates/atticdb/README.md#atticdb-tree) has every flag.

Studio's Tree screen draws the same tree. Each folder opens and closes with a click, Enter or Space, and shows its count and newest change.
Pick a repo in "Chat start in". The folders its chat-start block reads get a "Chat start" pill.
A folder with more keys than the block reads says how many it reads.
Studio's Chat start screen names the same folders, with a link back to the tree.
