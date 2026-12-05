---
title: "Many agents, one memory: whose update survives?"
description: "We ran up to 8 agents against 6 ways to share decisions. Most lost updates without a word. Here's why, and how AtticDB refuses the stale write."
date: 2026-12-05
author: Shreyansh Sancheti
tags: agents, memory, concurrency, benchmarks, open source
image: /blog/many-agents-one-memory/hero.png
---

You run Claude Code on the API and Codex on the tests, in the same repo, at the same time.
Both keep decisions in shared memory: a notes file, a database row, or Mem0.

Claude decides the deploy region moves to eu-west and writes it down.
A second later Codex writes ap-south. It read before Claude's write landed.
Memory now says ap-south. Claude's decision is gone. Nothing errored. Nobody knows.

![Two agents read the same notes file. The second write erases the first with no error. In AtticDB the stale write is refused and the agent re-reads.](/blog/many-agents-one-memory/hero.svg)

This post measures how often that happens, with real tools, and shows the fix.

## How teams share agent context today

When several agents share decisions, they mostly use 1 of these:

- **A markdown file:** AGENTS.md, CLAUDE.md, or a memory bank folder. The agent's edit tool reads the file and writes it back.
- **The MCP reference memory server:** a knowledge graph in 1 JSON file. Each app starts its own copy of the server.
- **A database row:** read the value, then upsert the new one. The last write wins.
- **Mem0:** read a memory, then call `update` with the new text.
- **A vector store:** embed every note and search by meaning.

They all share 1 gap. The write doesn't say which version the writer saw.
So the store can't tell a careful update from one made on stale information. It accepts both.

## The test

We wrote a small benchmark. It costs $0 and runs on 1 laptop.

- K agents run at once, each as its own process, like separate apps.
- They share 4 decisions, such as `repo/demo/deploy/region`.
- Each round, an agent reads a decision, thinks for a random 10 to 30 ms, then writes a new value that names the value it read.
- An update **didn't survive** when it was acknowledged but isn't in the final value's history. It was lost **silently** when no other agent ever read it.
- 25 rounds per agent, 5 runs per setting, K = 2, 4 and 8.
- 2 controls add a stale-write check by hand, so you can see what the check alone buys.

This is a stress test. Real agents think for seconds and idle between edits, so they'd likely collide less often.
But each collision still loses an update. The rate changes. The failure doesn't.

Updates that didn't survive, median of 5 runs. In brackets, the part no other agent ever read.

| How agents share memory | 2 agents | 4 agents | 8 agents |
|---|---:|---:|---:|
| MEMORY.md, the agent's edit tool | 4% (4%) | 7% (7%) | 8% (8%) |
| MEMORY.md, a write tool that rewrites the file | 50% (16%) | 74% (32%) | 87% (43%) |
| MCP reference memory server 2.0.0 | 24% (0%) | 42% (0%) | 59% (0%) |
| SQLite, read then upsert | 24% (20%) | 43% (33%) | 63% (41.5%) |
| Mem0 OSS 2.2.1, read then update | 22% (22%) | 42% (34%) | 63% (40%) |
| Control: SQLite compare-and-set | 0% | 0% | 0% |
| AtticDB `atticdb mcp` | 0% | 0% | 0% |


![Bar chart of updates that didn't survive at 2, 4 and 8 agents. SQLite upsert and Mem0 lose up to 63%, a MEMORY.md edit tool up to 8%, AtticDB and SQLite compare-and-set 0%.](/blog/many-agents-one-memory/team_memory.svg)

What the numbers say:

- **Read, then overwrite, loses the most.** SQLite upserts and Mem0's `update` lost 63% of updates at 8 agents. About 40% were never read by any other agent. Neither store knows what the writer read.
- **Editing a shared file loses less, but still loses.** An edit tool that re-reads the line it changes refused most stale edits. It still lost 8% at 8 agents, in the gap between its re-read and its write. A tool that rewrites the whole file lost 87% and broke the file in 6 of 15 runs.
- **The MCP reference server keeps both values instead.** Every lost update was read first: at the end of most runs a decision held 2 values. An agent then has to guess which one is current. Our agents kept 1 and dropped the other, 59% of updates at 8 agents.
- **A version check fixes it.** SQLite compare-and-set lost 0%. So did AtticDB.

The last line is the honest one. Optimistic concurrency isn't new. Any database can do it, if you write the check yourself and every agent remembers to use it.

The difference is who does the work. With AtticDB the agent writes the way it always does. `atticdb mcp` remembers which revision the agent read and sends it with the write. No prompt change, no code change. And every revision stays readable afterwards.

The check isn't free. At 8 agents, AtticDB refused a median of 304 stale writes, and the agents retried them. A refusal costs 1 extra round trip. A silent loss costs a wrong decision you find a week later.

## Why AtticDB doesn't lose the update

AtticDB is a local memory server for coding agents, in 1 Rust binary.
It stores decisions as **facts**: a key, the current value, and every past revision with who wrote it and when.

The fix is old database wisdom called optimistic concurrency.
Each agent's connection remembers which revision of a fact it last read.
When it writes, AtticDB checks that revision is still current.
If another agent got there first, the write is refused, and the reply carries the new value.
The agent re-reads, then decides again with the full picture.

The agent doesn't have to do anything special. `atticdb mcp` tracks the revision for it.

## The rest of the "single source of truth" story

Refusing stale writes is 1 piece. We measured the others too, and we publish where we lose.

- **The current value comes first.** In a test of 150 decisions with 1 to 4 revisions each, plain embeddings put the current value first 27.8% of the time. AtticDB hybrid search does it 68.9% of the time. Asking for facts only (`kind=fact`) gets 98.0%. We missed our 99% goal: questions phrased with a synonym only old chat used get 6.7%.
- **A retry doesn't double a write.** When a reply is lost and the agent retries with the same `op_id`, AtticDB keeps 1 copy, 9 of 9 runs. A plain SQLite insert and Mem0's `add` kept 2.
- **Forget means gone.** `atticdb purge` erases forgotten records from disk. SQLite, Mem0 and AtticDB's own forget all left the bytes behind.
- **It's fast where it matters.** Semantic search over 100,000 notes answers in about 1 ms at p95 on an Apple M4, and 2.8 ms on a GitHub Linux runner.

Facts first, retry keys and purge are on main and ship in the next release.
Every number links to a committed benchmark in the repo, losses included.

## Why now

Anthropic's engineers [argue](https://ai.engineer/talks/CEvIs9y1uog-agent-skills) for 1 general agent with a shell, a filesystem and skills, instead of a fleet of custom agents.
OpenAI just open sourced [mcpfs](https://github.com/openai/mcpfs), which mounts MCP servers as files.

Skills hold the **how**: procedures that rarely change. Anthropic says skills don't capture every kind of memory.
What's missing is the **what's true now**: decisions that keep moving while many agents work at once.
That's the layer AtticDB is built for.

## Where this goes

![Local today, self-hosted for a team today, AtticDB Cloud next. Same engine and API at every step.](/blog/many-agents-one-memory/vision.svg)

- **Local:** free and open source. 1 developer, every app on the machine shares 1 store.
- **Self-hosted:** 1 store on a small VM that a whole team's agents reach over MCP or HTTP.
- **AtticDB Cloud, next:** the same engine as deployable context infrastructure, managed, with a dashboard and billing.

If your team runs more than 1 agent and wants that, [join the waitlist](https://atticdb.com).

## Try it

```sh
brew install clawdlinux/tap/atticdb
atticdb setup
```

`atticdb setup` finds Claude Code, Codex, Copilot CLI, VS Code, Cursor and others, and wires them to 1 store.
Run 2 agents on the same repo and watch the conflicts instead of the losses.

Code, benchmarks and every losing row: [github.com/Clawdlinux/atticdb](https://github.com/Clawdlinux/atticdb).
