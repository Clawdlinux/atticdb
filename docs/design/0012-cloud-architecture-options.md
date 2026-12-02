# 0012: Cloud architecture options

Status: options for the owner to review, 2026-11-11. Revised 2026-12-02: scoped tokens are built (#282, [0013](0013-scoped-tokens.md)), and billing, the account page, a build gate and a pricing hypothesis are added. Nothing here is decided or planned. No implementation plan until the owner picks.

## Why now, and why not build yet

- AtticDB has no paying users and no scale problem today. The owner wants the cloud shape decided so we're ready, not built.
- Azure credits are limited, so cost is a first-class column below.
- Already built: [0010](0010-hosted-mcp-endpoint.md) `POST /mcp` with token tenants, and [0013](0013-scoped-tokens.md) scoped tokens. Already decided: [0009](0009-default-memory-layer.md) local stays the main store, and hosted is for cloud agents (owner, 2026-11-11).

## When to build

Start when 3 design partners ask for hosted. Not before.

- Today (owner, 2026-12-02): 0 waitlist signups, 1 GitHub star, 53 downloads.
- "Ask" means they use AtticDB locally and want a hosted tenant for a cloud agent, a 2nd machine or a team.
- Partners don't need billing or sign-up. They get a hand-made tenant from the runbook (`docs/hosting.md` step 5), free.
- Until then the work is the local product and talking to users. This doc only keeps the shape ready.

## What a cloud user needs, in order

1. **Sign up, pay and connect an agent** without anyone hand-making a tenant.
2. **Connect from Claude's Connectors screen.** That needs OAuth, not a pasted token.
3. **See and manage their memory:** a dashboard.
4. **Pick a storage tier,** if tiers matter.
5. **Share memory with a team:** the company brain.
6. **Keep working as users grow:** scale.

Sections 1 to 5 give 2 or 3 options, what each costs, and my pick. Sections 6 to 8 cover billing, the paid sign-up flow and a pricing hypothesis. Picks are proposals.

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

### Hosted studio plus login

Studio today is a loopback bridge for 1 token. A 32-hex secret in the URL fragment guards it (`studio.rs:1-11`). Hosted, the bridge changes, not `serve`:
- Login is WorkOS AuthKit (section 1). The bridge keeps a session cookie instead of the fragment secret.
- Per request, it maps the AuthKit user to their tenant and forwards with that tenant's owner token. The token never reaches the browser, as today.
- The memory pages are the ones studio has now. Nothing new there.

### Account page

1 page, built from data we already have. No new store routes.

| Shows | From |
|---|---|
| Plan, renewal date, status | the account record (section 7), written by billing webhooks |
| Manage billing | a link to the Paddle customer portal: card, invoices, cancel ([Paddle portal](https://developer.paddle.com/concepts/sell/customer-portal/)) |
| Sessions and turns | `GET /v1/sessions` totals (`total.sessions`, `total.turns`) |
| Facts | a count from paging `GET /v1/facts/list`, cached for a few minutes |
| Tokens | names and recipes (0013 roles) from the account record. A secret shows once, at creation |
| New token, revoke | the provisioner edits `scoped_tokens` and reloads (section 7) |

Not shown: bytes per tenant. `/v1/stats` and `/metrics` span all tenants and are socket-only (`api.rs:116`). Plan limits use turns and facts until a per-tenant byte count exists.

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
| Permissions | scoped tokens, built in #282 ([0013](0013-scoped-tokens.md)): owner, member, read-only and sandbox recipes | each tenant has its own tokens today |
| Agent work | 1 store to read | 2 stores per call, so the MCP tools must merge results |

**My pick: A.** It's 1 store and 1 search, and it matches the namespaces we already use. Its gate, scoped tokens, is now built.

Left for teams, from 0013 "What it doesn't do":
- No CLI or API to mint and revoke tokens. The provisioner (section 7) is that API for hosted.
- The chat-start hook reads all of `user/`, so each member sees every member's rules.
- MCP instructions still call `team/` reserved (`mcp.rs:338`). That's a prompt change with its own eval.

## 6. Billing

The founder is in India. Stripe is invite-only for new Indian accounts since May 2024 ([Stripe support](https://support.stripe.com/questions/stripe-accounts-are-invite-only-in-india), checked 2026-12-02; [TechCrunch, 2024-05-31](https://techcrunch.com/2024/05/31/stripe-curbs-india-ambitions-over-regulatory-changes/)). Stripe's own merchant of record, Managed Payments, doesn't list India as a business location ([Stripe eligibility](https://docs.stripe.com/payments/managed-payments/eligibility), checked 2026-12-02). So we want a merchant of record (MoR) that pays out to an Indian bank. A MoR is the legal seller. It collects and files sales tax and VAT for us.

All pages below checked 2026-12-02.

| | Paddle | Lemon Squeezy |
|---|---|---|
| Open to new sellers | yes. India isn't on the unsupported list ([Paddle countries](https://www.paddle.com/help/start/intro-to-paddle/which-countries-are-supported-by-paddle)) | **no.** New store sign-ups closed 2026-11-16. Payments stop 2027-03-31 ([LS blog](https://www.lemonsqueezy.com/blog/saying-goodbye-to-lemon-squeezy)) |
| Fee | 5% + 50¢ per transaction, all-in ([Paddle pricing](https://www.paddle.com/pricing)) | 5% + 50¢, plus 1.5% outside the US and 0.5% on subscriptions ([LS fees](https://docs.lemonsqueezy.com/help/getting-started/fees)) |
| Payout to an Indian bank | monthly USD wire, $15 SWIFT fee, $100 minimum ([when paid](https://www.paddle.com/help/manage/get-paid/when-and-how-do-i-get-paid), [payout fees](https://www.paddle.com/help/manage/get-paid/is-there-a-fee-taken-for-payouts)). Payoneer also offered | bank payout only with a pre-approved Stripe India account. Else PayPal, 3% capped at $30 ([LS countries](https://docs.lemonsqueezy.com/help/getting-started/supported-countries)) |
| Subscriptions | yes | yes |
| Webhooks | HMAC-SHA256 `Paddle-Signature`, 5 s default replay window ([Paddle verify](https://developer.paddle.com/webhooks/about/signature-verification/)) | HMAC `X-Signature` ([LS signing](https://docs.lemonsqueezy.com/help/webhooks/signing-requests)) |
| Customer portal | hosted: card, invoices, cancel ([Paddle portal](https://developer.paddle.com/concepts/sell/customer-portal/)) | hosted ([LS portal](https://docs.lemonsqueezy.com/help/online-store/customer-portal)) |
| Tax | Paddle files sales tax and VAT | LS files sales tax and VAT |
| Approval | KYC plus domain review: pricing page, features, and terms, refund and privacy pages linked from the site ([Paddle domain review](https://www.paddle.com/help/start/account-verification/what-is-domain-verification)) | KYC and KYB store review. SaaS with subscriptions is "typically allowed" ([LS activation](https://docs.lemonsqueezy.com/help/getting-started/activate-your-store)) |

On a $9 plan, Paddle keeps $0.95 (about 11%). Lemon Squeezy would keep about $1.13 outside the US, before the PayPal payout cut.

**Pick: Paddle.** Lemon Squeezy is closed to new sellers, so it isn't an option. Paddle pays out to an Indian bank with no Stripe account, and its fee is flat.

Open-source fit: the code stays Apache-2.0 or MIT. What we sell is the hosted service, which is SaaS, so it fits Paddle's review. Before applying, atticdb.com needs a pricing page plus terms, refund and privacy pages. Paddle recommends a 30-day refund policy ([seller handbook](https://www.paddle.com/seller-guides/seller-handbook)).

Not covered: GST and export-of-services rules on the Paddle payout. Ask a chartered accountant before the first payout.

## 7. Billing flow

A small provisioner runs on the VM beside `serve`. It is the only writer of `atticdb.json`. It keeps 1 account record per customer: AuthKit user, Paddle customer and subscription, tenant name, plan, and token names.

1. **Checkout.** The logged-in user opens Paddle checkout from the account page. Their AuthKit user id goes in `custom_data`.
2. **Webhook.** Paddle posts `subscription.created` to the provisioner. It checks `Paddle-Signature`, then dedupes on the event id.
3. **Create.** It adds a `tenants` entry with a random 32-byte token, as `docs/hosting.md` step 5 does by hand. It saves the account record, writes the config atomically with mode 0600, and reloads `serve`.
4. **Hand over.** The account page shows the token once, with the per-app snippets from 0010.
5. **More tokens.** Members and sandboxes get `scoped_tokens` entries with the 0013 recipes. Same write and reload.
6. **Cancel.** On `subscription.canceled` the owner token is replaced by a random one nobody holds. Write tokens go. 1 read-only token stays 30 days, so the user can still export (`GET /v1/export`). Then that token goes too. In a maintenance window, the operator sets a fresh owner token. With it they forget the tenant's sessions and keys, then run `atticdb purge` ([0011](0011-purge.md)).
7. **Past due.** Nothing changes until Paddle cancels. Paddle retries the card.

The account record lives in its own file beside the config, also 0600.

**Server change: 1.** `serve` re-reads `tenants` and `scoped_tokens` on SIGHUP.
- It rebuilds `Auth` (`serve.rs:560`) and swaps it in. Today `Auth` is built once at start (`serve.rs:89`).
- If the new file fails to load, or changes anything but those 2 lists, it keeps the old config and logs why.
- `/mcp` sessions whose token is gone are dropped. Their clients get 404 and re-initialize, as 0010 already handles.

Until that ships, the provisioner can restart `serve`, as the runbook does today. That drops every `/mcp` session, and clients re-initialize. Fine for a few tenants. Not fine once restarts are daily.

Nothing else changes in `serve`. Plans, limits and accounts stay in the provisioner.

## 8. Pricing hypothesis

This is a hypothesis to test with design partners. It's not a decision.

| Plan | Price | What |
|---|---|---|
| Local | free, forever | the open-source `atticdb`, every feature |
| Hosted solo | $9/month | 1 tenant, the owner token plus 5 scoped tokens, studio and the account page |
| Hosted team | $29/month for up to 5 members, then $5 per member | 1 team tenant (section 5), a member token per person, read-only and sandbox tokens |

- Anchor: mem0's paid plans start at $19/month, and Pro is $249/month ([mem0 pricing](https://mem0.ai/pricing), checked 2026-12-02).
- Cost: the first VM is about $23/month (section 2). 3 solo users cover it.
- Test: after 30 free days, do 2 of 3 partners pay? Do teams want per-member or flat pricing?
- Limits: per-session caps from #211 for now. No byte-based plans until we count bytes per tenant.

## 9. Order of work, when the gate opens

1. ~~Fix #211 (memory caps per session).~~ Done in #271, 2026-11-30.
2. ~~Scoped tokens.~~ Done in #282 (0013), 2026-11-30.
3. Gate: 3 design partners ask for hosted (see "When to build").
4. Deploy (section 2), with hand-made tenants for the partners. Re-measure shared vs per-process with a per-call client.
5. Accounts and OAuth (section 1).
6. Billing (sections 6 and 7): Paddle review, the provisioner, and the SIGHUP reload. Paddle's review needs the site pages, so start it with step 4.
7. Dashboard and account page (section 3).
8. Team follow-ups from section 5.
9. Storage tiers only on demand (section 4).

## What this doc does not do

- No final pricing. Section 8 is a hypothesis.
- No sync between local and cloud stores (0008 design B, still rejected).
- No compliance work, such as SOC 2.
- No usage-based billing. Plans are flat.

## Owner decisions needed

1. Auth: A, B or C.
2. Hosting while on credits: A or B.
3. Dashboard: studio or a separate app.
4. Teams: 1 tenant per team, or personal plus shared.
5. Billing: Paddle, or wait for another MoR.
6. The gate: 3 design partners, or another number.
7. Which pricing hypothesis to test first.
