# Studio Graph Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Implementer: MAI Code 2.1. Reviewer: Claude Opus 5.5. Steps use checkbox (`- [ ]`) syntax for tracking.

**Status, 2026-12-24:** design approved by the owner (a Studio screen, not a desktop app). Plan awaiting approval.

**Goal:** `atticdb studio` gets a Graph screen that draws facts and the links between them, and agents start saving those links.

**Architecture:** A new page file, `graph.js`, turns the fact list Studio already loads into nodes and edges, and lays them out. `app.js` draws them as SVG. Links are plain fields in a fact's `meta`. The engine, the API and the store format don't change.

**Tech stack:** Plain JavaScript and SVG in `crates/atticdb/studio/`, the existing Rust bridge, `node --test` for the pure functions. No packages.

**Release:** Studio is built into the binary. So the graph ships in all 5 builds: macOS arm64 and x86_64, Linux arm64 and x86_64, Windows x86_64. Merge PR 1 before 2027-01-01 06:00 UTC to ship in that day's minor release, v0.5.0.

## Why

- Other memory products show a visual graph. AtticDB has only a tree and lists.
- Measured on the owner's store on 2026-12-24: 85 facts. 1 names another fact's key. 12 share an issue number with another fact. 0 have `meta`.
- So a graph of today's data is close to the Tree screen. PR 1 draws the links that exist. PR 2 gets agents to save more.

## Approaches

| Approach | Trade-off | Decision |
|---|---|---|
| Graph screen in Studio | No new dependency or installer. Opens in a browser tab, not its own window | Picked |
| Desktop app around Studio | Own window and icon. Needs a webview framework, 3 installers and code signing | Later, if users ask |
| Graph database in the engine | Contradicts the 2026-10-29 decision: links are plain fields, no graph DB | Rejected |

## Global Constraints

- Work in the worktree `~/clawdlinux/atticdb-studio-graph`, branch `feat/studio-graph`, cut from `origin/main`.
- The page stays read-only for the graph. No new `/api/` route and no engine change.
- The CSP doesn't change: `style-src 'self'`, no inline `style=`, no worker. Colours come from classes in `app.css`.
- Store text reaches the page only as text, through the `h()` and `svg()` helpers.
- The page makes no request to another host. No npm package, no CDN.
- Use the tokens at the top of `app.css`. The 1 chart hue, `--hue`, marks links and the selected node only.
- A fact's links are `meta.relates_to`: an array of fact keys. No other link field in this version.
- Draw at most 300 facts, the highest LSNs first. The page says how many it left out.
- User-facing text: no em dashes, sentences under 20 words, numbers as digits.
- Commits: `git commit -s`, no Co-authored-by trailer. Fill in `.github/pull_request_template.md`.
- Every PR: Copilot review, fix findings, green CI, then squash-merge after the owner's OK.

## Review Focus

- A key or fact with markup in it, such as `repo/atticdb/<img src=x onerror=alert(1)>`, shows as text in nodes, tooltips and the details card.
- `meta` isn't always an object with an array: null, a string `relates_to`, numbers in the array, or the fact's own key. None may break the screen.
- `relates_to` names a key that was deleted or forgotten. The link isn't drawn, and the page counts it.
- A store with 5,000 facts still opens. The page draws 300 and stays usable.
- Someone using only a keyboard or a screen reader gets the same links from a text list.

## Files

| File | Change |
|---|---|
| `crates/atticdb/studio/graph.js` | New. Pure functions: build the graph, lay it out |
| `crates/atticdb/studio/graph.test.mjs` | New. Tests for those functions |
| `crates/atticdb/studio/app.js` | Graph screen, route, and `groupOf` moves out |
| `crates/atticdb/studio/app.css`, `index.html` | Styles, nav item, script tag |
| `crates/atticdb/studio/seed.sh` | 3 linked facts for screenshots |
| `crates/atticdb/src/studio.rs` | Serve `/graph.js` |
| `crates/atticdb/tests/it/studio.rs` | Cover the new file and `meta.relates_to` |
| `.github/workflows/ci.yml` | Run `node --test` |
| `crates/atticdb/src/mcp.rs` | PR 2 only: 1 sentence in the `fact_set` description |
| `README.md`, `crates/atticdb/README.md`, `docs/design/0002-decision-log.md` | Docs, D134 |

---

## PR 1: the Graph screen

### Task 1: Build the graph from facts

**Files:** create `graph.js` and `graph.test.mjs`. Modify `app.js`, `index.html`, `src/studio.rs`, `tests/it/studio.rs`, `ci.yml`.

**Interfaces:**
- `groupOf(key: string): string` moves from `app.js` to `graph.js`, unchanged.
- `buildGraph(facts, { prefix = '', max = 300 } = {}): { nodes, edges, facts, left, missing }`
  - `facts` in: rows of `GET /v1/facts/list`, each `{ key, lsn, commit_time_ns, agent, content, meta }`.
  - `nodes`: `{ id, type: 'folder' | 'fact' | 'ref', label, group, key?, lsn?, degree }`. Ids are `folder:<group>`, `fact:<key>` and `ref:<group>#<number>`.
  - `edges`: `{ from, to, type: 'in' | 'relates' | 'mentions' | 'ref' }`, by node id.
  - `facts`: how many facts are drawn. `left`: how many matched `prefix` but were over `max`. `missing`: a number, the `relates_to` entries on drawn facts whose key isn't in the input.
- `graph.js` is a classic script, loaded before `app.js`. No `import` or `export`.
- Classic scripts share 1 global scope, and a name declared twice blanks the whole page. So wrap all of `graph.js` in `(() => { 'use strict'; ... globalThis.atticGraph = { groupOf, buildGraph }; })();`. Task 2 adds `layoutGraph` to that object.
- `app.js` drops its own `groupOf` and gets 1 line near the top: `const { groupOf, buildGraph } = globalThis.atticGraph;`. Task 3 adds `layoutGraph` to it.

**Edge rules:**
- `in`: each fact to its `groupOf` folder.
- `relates`: from `meta.relates_to`. 1 edge per pair, even when both facts name each other.
- `mentions`: the content holds another drawn fact's whole key. Skip it when the pair already has `relates`. `repo/a/b` must not match inside `repo/a/bc` or `repo/a/b/c`. A full stop after the key is fine. Use `indexOf`, never a regex built from a key. The character before must be absent or outside `[A-Za-z0-9_/.-]`. The one after must be absent, or outside `[A-Za-z0-9_/-]` and not a `.` followed by a word character.
- `ref`: `#123` in the content, matched with `/(?<![\w/])#(\d{1,5})(?!\d)/g`. Make the node only when 2 or more drawn facts in the same folder cite it. The same number in 2 repos gives 2 nodes.

- [ ] **Step 1: Write the failing tests** in `graph.test.mjs`:

```js
import test from 'node:test';
import assert from 'node:assert/strict';
import './graph.js';
const { buildGraph } = globalThis.atticGraph;
const fact = (key, content = '', meta = null, lsn = 1) => ({ key, content, meta, lsn, agent: 'a', commit_time_ns: 1 });
const edges = (g, type) => g.edges.filter((e) => e.type === type).map((e) => [e.from, e.to]);

test('links, mentions and shared issues', () => {
  const g = buildGraph([
    fact('repo/x/a', 'see repo/x/b. #12', { relates_to: ['repo/x/c'] }),
    fact('repo/x/b', '#12'), fact('repo/x/c', '', { relates_to: ['repo/x/a'] }),
    fact('repo/x/bc', 'repo/x/b/more'), fact('repo/y/d', '#12')]);
  assert.deepEqual(edges(g, 'relates'), [['fact:repo/x/a', 'fact:repo/x/c']]);
  assert.deepEqual(edges(g, 'mentions'), [['fact:repo/x/a', 'fact:repo/x/b']]);
  assert.deepEqual(g.nodes.filter((n) => n.type === 'ref').map((n) => n.id), ['ref:repo/x/#12']);
});
test('bad or missing links never throw', () => {
  const bad = [null, 'x', { relates_to: 'repo/x/b' }, { relates_to: [7, null, 'repo/x/a'] }];
  for (const meta of bad) assert.deepEqual(edges(buildGraph([fact('repo/x/a', '', meta), fact('repo/x/b')]), 'relates'), []);
  assert.equal(buildGraph([fact('repo/x/a', '', { relates_to: ['repo/x/gone'] })]).missing, 1);
});
test('prefix and cap', () => {
  const many = Array.from({ length: 5000 }, (_, i) => fact(`repo/x/${i}`, '', null, i));
  const g = buildGraph([...many, fact('user/s')], { prefix: 'repo/x/', max: 300 });
  assert.deepEqual([g.facts, g.left], [300, 4700]);
  assert.ok(g.nodes.some((n) => n.id === 'fact:repo/x/4999') && !g.nodes.some((n) => n.id === 'fact:repo/x/0'));
});
```

- [ ] **Step 2:** Run `node --test crates/atticdb/studio/graph.test.mjs`. Expect FAIL: `graph.js` not found.
- [ ] **Step 3:** Implement `groupOf` and `buildGraph`. Filter and cap first, then look for mentions, so the pair search stays under 300 x 300.
- [ ] **Step 4:** Run it again. Expect PASS.
- [ ] **Step 5:** Serve the file. Add `<script src="graph.js" defer></script>` before `app.js` in `index.html`. Add `/graph.js` to `PAGES` in `src/studio.rs`, now 4 entries. In `studio_forwards_reads_and_refuses_the_rest`, run the unsafe-API and timer checks over both `app.js` and `graph.js`.
- [ ] **Step 6:** Add a `node --test crates/atticdb/studio/graph.test.mjs` step to the `unit` job in `ci.yml`. GitHub's Ubuntu and macOS runners include Node.
- [ ] **Step 7:** Run `cargo test --locked -p atticdb --test it studio::`. Expect PASS. Open studio in a browser: every existing screen still loads and the console has no error.
- [ ] **Step 8:** Commit: `feat(studio): build a graph from facts`.

### Task 2: Lay it out

**Files:** `graph.js`, `graph.test.mjs`.

**Interface:** `layoutGraph(graph, { width = 1000, height = 640, steps = 200 } = {}): Map<string, { x, y }>`, by node id. A small force layout: every pair repels, edges pull, and all nodes drift to the centre. Start positions come from a node's index on a spiral, never `Math.random`, so the same store always draws the same picture.

- [ ] **Step 1: Write the failing tests:**
  - `same input, same picture`: 2 calls give deep-equal maps.
  - `every node is inside the frame`: each `x` is in `[20, width - 20]` and each `y` in `[20, height - 20]`. All are finite. Cover 0 nodes, 1 node and 300 facts.
  - `linked nodes sit closer`: 2 groups of 10 facts, linked only within each group. The mean distance inside a group is under the mean distance between groups.
- [ ] **Step 2:** Run `node --test crates/atticdb/studio/graph.test.mjs`. Expect FAIL.
- [ ] **Step 3:** Implement it. Fit the result to the frame at the end.
- [ ] **Step 4:** Run it again. Expect PASS. Time `layoutGraph` on 300 facts in the test's output. If it's over 500 ms, lower `steps`.
- [ ] **Step 5:** Commit: `feat(studio): lay out the graph`.

### Task 3: The screen

**Files:** `app.js`, `app.css`, `index.html`, `seed.sh`, `tests/it/studio.rs`.

**Interface:** `async function graphScreen(main, p)`, route `#/graph?folder=<prefix>&key=<fact key>`, registered in `SCREENS`. Follow `treeScreen` for loading, errors, the empty state and `renderId` checks. No paging.

**What the user sees:**

```text
Graph                                                    Loaded 14:20  [Refresh]
85 facts, 13 links. 2 links point to facts that are gone.
[Folder: All v]                    o fact   # issue   [] folder   -- link
+--------------------------------------------+  +-----------------------------+
|        o---o        [] repo/atticdb/       |  | repo/atticdb/scope          |
|         \  |      / |  \                   |  | first 1,000 characters      |
|          [] user/  o   o---#--o            |  | Links to: ...  Linked from: |
+--------------------------------------------+  | [Open fact]                 |
                                                +-----------------------------+
Links (text list: from, how, to)
```

- The nav item "Graph" goes after "Tree". Its icon is 3 circles joined by 2 lines, in the same 16 x 16 style.
- "Links" in the finding counts `relates`, `mentions` and `ref` edges, not folders.
- Each node is an SVG `<a>` to `#/graph?...&key=<key>`, with its full key in `<title>`. Selecting a node dims everything not joined to it. A folder node sets the folder filter. An issue node isn't a link.
- Labels show on folders, the selected node and its neighbours. With 40 facts or fewer, all labels show.
- No zoom or drag in this version. The SVG has a fixed `viewBox` and scales to the card.
- The Links card lists every link as text with links to both facts. This is the keyboard and screen reader path.
- Under 960 px the details card goes below the graph. At 390 px nothing overflows sideways.
- With facts but no links: "No links between facts yet. An agent adds one with `relates_to` in `fact_set`'s meta."
- With 0 facts: the Tree screen's empty text.
- `allFacts` stops at 50,000 facts. If it returns a cursor, say "Read the first 50,000 facts only." and leave out the count of missing links.
- Over the cap: "Showing the newest 300 of 5,000 facts. Pick a folder to see fewer."

- [ ] **Step 1: Write the failing test.** In `studio_forwards_reads_and_refuses_the_rest`, write a fact with `meta: {"relates_to": ["user/style"]}` through the store's `/v1/facts/put`. Assert that studio's `/api/v1/facts/list` returns that `meta` unchanged. Assert that `index.html` has `data-route="graph"`.
- [ ] **Step 2:** Run `cargo test --locked -p atticdb --test it studio::`. Expect FAIL on the nav item.
- [ ] **Step 3:** Implement the screen, styles and nav item.
- [ ] **Step 4:** Seed 3 linked facts in `seed.sh`, including the existing markup key as a target. `atticdb fact set` has no meta flag, so pipe JSON-RPC to `atticdb mcp`: `initialize`, `notifications/initialized`, then 3 `fact_set` calls. Use new keys only, as a fresh session can't replace a key it hasn't read. Exit 1 if the output holds `"isError":true`.
- [ ] **Step 5:** Run the cargo test again. Expect PASS.
- [ ] **Step 6: Check it by hand** on a seeded home, in VS Code's browser, at 1440 px and 390 px: select a node, use only the keyboard, filter by folder, open a fact. The markup key shows as text. The console has no CSP error. Save 1 screenshot of each width for the PR.
- [ ] **Step 7:** Commit: `feat(studio): graph screen`.

### Task 4: Docs and PR

- [ ] **Step 1:** `crates/atticdb/README.md`: add a short "Graph" part to the studio section, `/graph.js` to the route table, and `meta.relates_to` to the `fact_set` docs. State that setting a fact again without `meta` drops its links.
- [ ] **Step 2:** `README.md`: 3 sentences and the 1440 px screenshot, after "Memory tree". Use the seeded home, never a real store.
- [ ] **Step 3:** Decision log D134: links are `meta.relates_to`, Studio draws them, no graph DB, and no desktop app until users ask.
- [ ] **Step 4:** Run `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo test --locked -p atticdb` and `node --test crates/atticdb/studio/graph.test.mjs`. All pass.
- [ ] **Step 5:** Push and open PR 1. Link the issue. List each command with its result.

---

## PR 2: agents save links

This changes what every connected agent reads, so it needs its own check before merge.

### Task 5: Ask for links in `fact_set`

**Files:** `crates/atticdb/src/mcp.rs`, its tests, `crates/atticdb/README.md`.

- [ ] **Step 1: Write the failing test** in `tests/it/mcp.rs`: the `fact_set` description names `relates_to`. A `fact_set` with `meta: {"relates_to": ["repo/a"]}` comes back from `fact_get` with the same meta.
- [ ] **Step 2:** Add this to the description, before the `op_id` text: `If the fact depends on or explains other facts, pass their exact keys as meta {"relates_to": ["repo/payments/api/limits"]}. Use only keys you have read. Setting a fact again without meta drops its links.`
- [ ] **Step 3:** Run `cargo test --locked -p atticdb --test it mcp::`. Expect PASS.
- [ ] **Step 4: Check real agents.** Use a fresh `ATTICDB_HOME` with 10 seeded facts, and `copilot -p` in an empty `COPILOT_HOME`. Run 10 prompts twice: 5 where the new fact clearly depends on a seeded one, and 5 where it doesn't. That's 20 calls, the cap.
  - Pass: at least 8 of the 10 related runs save a correct key. 0 of 20 save a key that doesn't exist. All 20 save the fact.
  - Fail: don't merge. Report the counts and leave PR 1's graph as it is.
- [ ] **Step 5:** Commit `feat(mcp): ask agents to link facts`. Open PR 2 with the counts and their denominators.

---

## Release

### Task 6: Ship and check

- [ ] **Step 1:** After the owner's OK, merge PR 1 before 2027-01-01 06:00 UTC. The scheduled run publishes v0.5.0. If it misses, the next Monday patch run ships it. Don't dispatch a release by hand without the owner's OK.
- [ ] **Step 2:** Check that the release has all 5 archives and `SHA256SUMS`, and that `install-smoke` passes on Linux, macOS and Windows.
- [ ] **Step 3:** The studio tests are Unix only, and the `smoke windows-latest` job doesn't start studio. After v0.5.0 is out, add 1 step to that job in a small PR: run `atticdb studio --no-open`, fetch `/graph.js`, expect 200.
- [ ] **Step 4:** Install the macOS release and open the Graph screen on a seeded home. Confirm `doctor` shows 0.5.0.
- [ ] **Step 5:** Save 1 AtticDB note in session `atticdb`: PRs, version, PR 2's counts, follow-ups.

## Not in this plan

- A desktop app, installers and code signing.
- Backfilling links for facts that already exist.
- Links between turns, sessions or people. The pilot harness stores those in its own home, with the same `relates_to` field.
- Teams. Multi-tenancy is the next piece of work, in the private Clawdlinux/atticdb-cloud repo. It starts with the privacy gap: members of a team tenant can read each other's `user/` facts today.
