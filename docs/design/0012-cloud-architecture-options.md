# 0012: Cloud architecture options

Status: options for the owner to review, 2026-11-11. Nothing here is decided or planned. No implementation plan until the owner picks.

## Why now, and why not build yet

- AtticDB has no paying users and no scale problem today. The owner wants the cloud shape decided so we're ready, not built.
- Azure credits are limited, so cost is a first-class column below.
- Already built: [0010](0010-hosted-mcp-endpoint.md) `POST /mcp` with token tenants. Already decided: [0009](0009-default-memory-layer.md) local stays the main store, and hosted is for cloud agents (owner, 2026-11-11).

## What a cloud user needs, in order

1. **Sign up and connect an agent** without anyone hand-making a tenant.
2. **Connect from Claude's Connectors screen.** That needs OAuth, not a pasted token.
3. **See and manage their memory:** a dashboard.
4. **Pick a storage tier,** if tiers matter.
5. **Share memory with a team:** the company brain.
6. **Keep working as users grow:** scale.

Each section below gives 2 or 3 options, what each costs, and my pick. Picks are proposals.

## 1. Accounts and OAuth

Claude's Connectors need OAuth 2.0 with DCR or CIMD client registration. A static bearer header is beta for a few organizations only ([Claude connector auth](https://claude.com/docs/connectors/building/authentication)).

| | A: build OAuth into `serve` | B: Auth0 | C: WorkOS AuthKit |
|---|---|---|---|
| What we run | authorization server, login, password reset, email | nothing; `serve` checks Auth0's tokens | nothing; `serve` checks AuthKit's tokens |
| MCP support | ours to build: discovery, DCR or CIMD, PKCE, refresh | "Auth for MCP" GA since May 2026, CIMD and DCR ([Auth0](https://auth0.com/blog/auth0-auth-for-mcp-servers-generally-available/)) | AuthKit acts as an OAuth server for MCP; check its current MCP docs before picking |
| Price at our size | our time | check Auth0's free tier before picking | free up to 1M monthly active users ([IDSync summary of WorkOS pricing, July 2026](https://idsync.com/guides/workos-pricing)) |
| Lock-in | none | medium | medium |
| Risk | auth bugs are security bugs | low | low |

**My pick: C, then re-check B.** Both remove the riskiest code from us. AuthKit's free tier covers us far past launch. A is only worth it if a customer must run fully offline, which is the open-source version's job, not the cloud's.

What changes in `serve` for B or C: `api::check` accepts a signed access token, maps its subject to a tenant, and keeps today's static tokens for CLI agents. That's the only server change.

## 2. Where it runs

0c measured 1 shared `serve` process at up to 16,000 tenants on an 8 vCPU L8s_v3, with the connection cap raised. Per-process ran to 6,000 ([TENANTS.md](../../bench/TENANTS.md)). That's provisional until re-measured with a per-call client (0009).

| | A: 1 small Azure VM | B: Fly.io Machine plus volume | C: Azure L-series per 10k tenants |
|---|---|---|---|
| First 10 users | B2als_v2 + 16 GiB Premium SSD v2 + IP: about $23/month (retail prices, Central India, 2026-11-11) | shared-cpu-4x 1 GB ($8.78) + 10 GB volume ($1.50) + IPv4 ($2): about $12/month ([Fly pricing](https://fly.io/pricing/)) | too big for now |
| Durability | managed disk, replicated by Azure | volume on 1 host; snapshots daily. Unverified for our fsync rules, so test with `atticdb verify` and the crash sims first | managed disk |
| Uses our credits | yes | no, separate bill | yes |
| Growth path | resize, then C | more Machines, 1 per tenant group | add VMs, place tenants |

**My pick: A while on credits, keep B in mind if credits run out.** A matches the runbook we wrote (`docs/hosting.md`) and the disk we benchmarked. B is cheaper, but its single-host volume needs our own durability check first.

## 3. Dashboard

| | A: grow `atticdb studio` into the dashboard | B: separate web app (Next.js on Vercel, beside atticdb.com) |
|---|---|---|
| What exists | studio already shows sessions, facts, history and forget, read from the store's HTTP API | the marketing site is already on Vercel |
| Work | add login (from section 1), a tenant switcher, tokens and billing pages | everything from scratch, plus a backend for it |
| Same UI local and cloud | yes | no |

**My pick: A.** 1 UI for the open-source and cloud users keeps the product the same thing in both places, as 0008 asked.

## 4. Storage tiers ("fast storage")

What a user can feel: write latency and how long a search or window takes. The store's reads are already sub-millisecond on a small tenant (LoCoMo p50 0.11 ms). So tiers only matter for big tenants.

| | A: 1 tier | B: standard and fast | C: dedicated |
|---|---|---|---|
| Disk | Premium SSD v2 for everyone | standard: shared VM on Premium SSD v2. Fast: a VM with local NVMe, plus sealed segments shipped to blob storage | 1 VM per customer |
| What fast buys | nothing | lower write latency. Not sized yet: run `bench/h2h.sh` on both disks before offering it | isolation, own region |
| Data-loss window | none past fsync | NVMe is lost on deallocate, so the window is the segment-shipping interval | none |

**My pick: A until a customer asks.** Nobody has hit a speed limit yet, and B adds a data-loss window we'd have to explain. C is the enterprise offer, priced per customer.

## 5. Company brain

0009 already reserves `team/` and plans `kb/` pages curated by the user's agent.

| | A: 1 tenant per team | B: personal tenants plus a shared team tenant |
|---|---|---|
| Layout | `team/`, `repo/<repo>/`, `kb/`, and `user/<member>/` per person | each person keeps theirs; agents read team and personal tenants |
| Permissions | needs scoped tokens (#35): member, admin, read-only | each tenant has its own tokens today |
| Agent work | 1 store to read | 2 stores per call, so the MCP tools must merge results |

**My pick: A.** It's 1 store and 1 search, and it matches the namespaces we already use. Scoped tokens (#35) become the gate for teams.

## 6. Order of work, when the owner says go

1. ~~Fix #211 (memory caps per session).~~ Done in #271, 2026-11-30.
2. Accounts and OAuth (section 1).
3. Deploy (section 2), and re-measure shared vs per-process with a per-call client.
4. Dashboard (section 3).
5. Scoped tokens, then teams (section 5).
6. Storage tiers only on demand (section 4).

## What this doc does not do

- No pricing for customers. That needs the deploy cost first.
- No sync between local and cloud stores (0008 design B, still rejected).
- No compliance work, such as SOC 2.

## Owner decisions needed

1. Auth: A, B or C.
2. Hosting while on credits: A or B.
3. Dashboard: studio or a separate app.
4. Teams: 1 tenant per team, or personal plus shared.
