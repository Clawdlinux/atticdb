# Agent Memory Competitive Landscape (As of October 31, 2026)

**Summary for AtticDB:** Every major VC-backed agent memory vendor (Mem0, Zep, Supermemory, Redis, Letta) centers on **LLM-extracted semantic/graph memory**, which requires LLM/embedding inference on write (sync or background worker) and does not guarantee `fdatasync` durability when acknowledging writes. Only local-first coding-agent tools (Claude Code's markdown files, Engram's SQLite+FTS5 Go binary) avoid mandatory cloud stacks, leaving a clear positioning gap for **AtticDB** as a single-binary Rust database with `fdatasync`-acknowledged turn/fact durability and zero-LLM-on-write latency. Visually, several competitors (Zep, Supermemory, Letta) have already pivoted away from dark purple SaaS toward light editorial/academic paper or monospace lab aesthetics.

---

### 1. Mem0 (Open Source + Managed Platform / OpenMemory)
| Attribute | Findings |
| :--- | :--- |
| **1. Positioning** | *"AI memory that persists across sessions and agents. Drop-in memory infrastructure for AI agents and apps."* ([mem0.ai](https://mem0.ai)) |
| **2. Architecture & License** | Dual-store: vector DB (Qdrant/pgvector/Chroma/etc.) + optional graph store for entity linking; runs LLM extraction on `add`. Self-hosted Python/TS SDK or managed cloud. **Apache-2.0** ([github.com/mem0ai/mem0](https://github.com/mem0ai/mem0)). |
| **3. Hosted Pricing (seen Oct 31, 2026)** | Simplified Oct 26, 2026 (Starter/Growth/Pro retired for new signups): **Free ($0/mo):** Unlimited end users; first 30 days 10,000 adds + 1,000 retrievals/mo (model calls on Mem0); with BYOK LLM key: 50,000 adds + 10,000 retrievals/mo + usage-based overage with cap. **Custom (Contact sales):** Volume limits, Graph memory, Dream consolidation, SSO/SLA, on-prem ([mem0.ai/pricing](https://mem0.ai/pricing), [docs.mem0.ai/platform/pricing](https://docs.mem0.ai/platform/pricing)). |
| **4. Durability Claims** | **Unverified** (`fdatasync`/fsync-on-ack not claimed). Platform MCP docs list `get_event_status` to poll async memory operations; April 2026 v3 uses "Single-pass ADD-only extraction" so memories accumulate without overwrite ([github.com/mem0ai/mem0](https://github.com/mem0ai/mem0), [docs.mem0.ai/platform/mem0-mcp](https://docs.mem0.ai/platform/mem0-mcp)). |
| **5. LLM/Embed on Write & Latency** | **Yes**—requires 1 LLM extraction call + embedding on every `add` (BYOK docs estimate $3.55–$5.34 per 1,000 adds) ([docs.mem0.ai/platform/pricing](https://docs.mem0.ai/platform/pricing)). Published retrieval p50 latency: **0.88s** (LoCoMo), **1.09s** (LongMemEval) ([github.com/mem0ai/mem0](https://github.com/mem0ai/mem0)). |
| **6. MCP & Coding Agents** | Hosted MCP (`https://mcp.mem0.ai/mcp`) via `npx mcp-add` + OpenMemory plugin; integrates with **Claude Code, Codex, Cursor, Windsurf, VS Code, OpenCode, Claude Desktop** ([docs.mem0.ai/platform/mem0-mcp](https://docs.mem0.ai/platform/mem0-mcp), [mem0.ai/openmemory](https://mem0.ai/openmemory)). |
| **7. Website Design** | Headline: *"AI memory that persists across sessions and agents"*. Light off-white (`#FAF9F8` / `#F7F7FA`) + dark-mode (`#0D0C14`) Framer site with soft lavender/violet (`#9B8DFF`, `#CBB2FF`) and warm gold (`#F1C96C`) accents; `Inter Display`, `Mona Sans`, `EB Garamond`, `Chivo Mono` ([mem0.ai](https://mem0.ai)). |

### 2. Zep / Graphiti
| Attribute | Findings |
| :--- | :--- |
| **1. Positioning** | Zep: *"Reliable agents need the right context. Zep unifies business data, documents, and conversations into shared, governed context"* ([getzep.com](https://www.getzep.com)). Graphiti: *"A Framework for Building Temporal Knowledge Graphs"* ([github.com/getzep/graphiti](https://github.com/getzep/graphiti)). |
| **2. Architecture & License** | Bi-temporal context graph (Entities, Validity-windowed Facts, Episodes). **Graphiti** (self-hosted Python) requires **Neo4j 5.26**, **FalkorDB 1.1.2**, or **Amazon Neptune + OpenSearch** (Kuzu deprecated). **Zep Cloud / BYOC** runs on **Konig** (proprietary graph DB). Graphiti is **Apache-2.0**; Zep Cloud is proprietary ([github.com/getzep/graphiti](https://github.com/getzep/graphiti)). |
| **3. Hosted Pricing (seen Oct 31, 2026)** | Credit-based (unlimited memories/retrievals/users on paid tiers): **Free ($0/mo):** 10,000 credits/mo. **Flex ($125/mo):** 50,000 credits ($25/10k extra), 600 RPM, 5 projects, 5 Context MCP seats. **Flex Plus ($375/mo):** 200,000 credits ($75/40k extra), 1,000 RPM, 10 projects, 15 MCP seats, Observations, Webhooks. **Enterprise (Custom):** Custom credits, VPC/BYOK, SOC 2 II, HIPAA ([getzep.com/pricing](https://www.getzep.com/pricing/)). |
| **4. Durability Claims** | **Unverified** (no `fdatasync`/disk-ack guarantee published). Emphasizes logical immutability: superseded facts are invalidated via temporal timestamps rather than deleted, preserving episode lineage ([github.com/getzep/graphiti](https://github.com/getzep/graphiti)). |
| **5. LLM/Embed on Write & Latency** | **Yes**—episode ingestion requires structured-output LLM calls + embeddings (throttled via `SEMAPHORE_LIMIT=10` to avoid LLM 429s). Retrieval requires **no LLM summarization**; claims **<200ms** production retrieval ([github.com/getzep/graphiti](https://github.com/getzep/graphiti)). |
| **6. MCP & Coding Agents** | Graphiti ships an unauthenticated reference Docker MCP server (`mcp_server/`); Zep Cloud prices "Context MCP Server seats" (5 on Flex, 15 on Flex Plus) for MCP clients like Claude and Cursor ([github.com/getzep/graphiti](https://github.com/getzep/graphiti), [getzep.com/pricing](https://www.getzep.com/pricing/)). |
| **7. Website Design** | Headline: *"Reliable agents need the right context"*. Warm editorial cream (`#FAF9F5`, `#EDEAE3`), royal plum (`#4F2D7F`), warm taupe (`#C9A68D`), classical 19th-century Albert Bierstadt landscape paintings, serif display (`Reckless Standard`, `Martina Plantijn`) + `PP Neue Montreal` ([getzep.com](https://www.getzep.com)). |

### 3. Letta (formerly MemGPT / Letta Code)
| Attribute | Findings |
| :--- | :--- |
| **1. Positioning** | *"Letta is an AI research lab in San Francisco building machines that learn... experiential agents that remember everything, learn continuously, and improve themselves over time."* ([letta.com](https://www.letta.com)) |
| **2. Architecture & License** | Stateful agent harness (`@letta-ai/letta-code`) with editable in-context **Memory Blocks** and **MemFS** (Git-backed context repository synced via `/memory-repository`). Runs locally (`letta server`) or on Letta Cloud. **Apache-2.0** ([github.com/letta-ai/letta-code](https://github.com/letta-ai/letta-code)). |
| **3. Hosted Pricing (seen Oct 31, 2026)** | **Free ($0/mo):** 3 stateful agents, 5 MiB/memory repo, BYOK + limited Letta Auto. **Pro ($20/mo):** 20 stateful agents, 50 MiB/memory repo, remote sandboxes, Letta Auto quota + pay-as-you-go overage. **Teams Pro / Enterprise:** Custom/shared org agents. **Developer API Plan:** Usage-based credits + $0.00015/sec server tool CPU ([docs.letta.com/pricing](https://docs.letta.com/pricing)). |
| **4. Durability Claims** | Context and memory blocks are versioned and tracked in **Git** via MemFS (auditable commit history and remote push), but no `fdatasync`-on-write database guarantee is claimed ([github.com/letta-ai/letta-code](https://github.com/letta-ai/letta-code)). |
| **5. LLM/Embed on Write & Latency** | **Yes**—agents actively rewrite their own memory blocks via LLM tool calls during execution or background `/sleeptime` ("dreaming") reflection. Write/read latency **unverified** ([github.com/letta-ai/letta-code](https://github.com/letta-ai/letta-code)). |
| **6. MCP & Coding Agents** | Letta Code **is** a standalone CLI coding agent (`npm i -g @letta-ai/letta-code`) and consumes MCP servers; also integrates with ChatGPT/Codex BYOK plans, Slack, Telegram, Discord ([github.com/letta-ai/letta-code](https://github.com/letta-ai/letta-code)). |
| **7. Website Design** | Headline: *"Letta is an AI research lab in San Francisco building machines that learn."* Sparse brutalist research-memo layout: matte charcoal (`#202020`), light gray monospace text (`#C9CDD1`, `Fira Code` 13px), burnt orange (`#EC6242`) and deep indigo (`#0707AC`) rock-landscape banner ([letta.com](https://www.letta.com)). |

### 4. LangMem / LangGraph Memory Store
| Attribute | Findings |
| :--- | :--- |
| **1. Positioning** | *"LangMem helps agents learn and adapt from their interactions over time."* ([langchain-ai.github.io/langmem](https://langchain-ai.github.io/langmem/)) |
| **2. Architecture & License** | Python SDK providing "hot path" memory tools (`create_manage_memory_tool`, `create_search_memory_tool`) + background memory manager backed by LangGraph `BaseStore` (`InMemoryStore` or `AsyncPostgresStore` with pgvector). Local or LangSmith/LangGraph Cloud. **MIT** ([github.com/langchain-ai/langmem](https://github.com/langchain-ai/langmem)). |
| **3. Hosted Pricing (seen Oct 31, 2026)** | Bundled in LangSmith/LangGraph Platform: **Developer ($0/seat/mo):** 1 seat, 5k traces/mo, 7 Fleet LSUs. **Plus ($39/seat/mo):** Unlimited seats, 10k traces/mo, 1 free Small Serverless deployment, then metered in LangChain Standard Units ($1.00/LSU: DB Compute 0.177 LSU/vCPU-hr, DB Memory 0.025 LSU/GiB-hr). **Enterprise:** Custom ([langchain.com/pricing](https://www.langchain.com/pricing)). |
| **4. Durability Claims** | `InMemoryStore` loses data on restart; production persistence delegates to PostgreSQL (`AsyncPostgresStore`). No explicit `fdatasync` claim beyond standard Postgres semantics ([langchain-ai.github.io/langmem](https://langchain-ai.github.io/langmem/)). |
| **5. LLM/Embed on Write & Latency** | **Yes**—extracting/consolidating memories invokes an LLM (hot-path tool or background manager), and indexed `BaseStore` writes call an embedding model. Latency claims **unverified** ([langchain-ai.github.io/langmem](https://langchain-ai.github.io/langmem/)). |
| **6. MCP & Coding Agents** | Library/framework primitive for custom LangGraph agents; no standalone first-party coding-agent MCP server (**unverified**). |
| **7. Website Design** | LangMem uses standard white/indigo Material for MkDocs ([langchain-ai.github.io/langmem](https://langchain-ai.github.io/langmem/)). LangChain main site uses dark forest-teal/slate with mint-green checkmarks and enterprise UI cards ([langchain.com/pricing](https://www.langchain.com/pricing)). |

### 5. Supermemory
| Attribute | Findings |
| :--- | :--- |
| **1. Positioning** | *"supermemory is building the default engine for memory and continual learning for agents."* ([supermemory.ai](https://supermemory.ai)) |
| **2. Architecture & License** | Custom **`learner-1`** model extracts/merges/forgets facts into a vector-graph database + User Profiles + SuperRAG + SMFS. Runs on managed cloud or **Supermemory Local** (`supermemory-server` binary/Docker on `localhost:6767` with local `Xenova/bge-base-en-v1.5` embeddings). Repo license: **MIT** ([supermemory.ai](https://supermemory.ai), [github.com/supermemoryai/supermemory](https://github.com/supermemoryai/supermemory)). |
| **3. Hosted Pricing (seen Oct 31, 2026)** | Credit plans + SM token consumption (Memory: $0.005/1K plain-text SM tokens; Search: $0.005/1K queries): **Free ($0/mo):** $5 credits, 1 seat. **Pro ($19/mo):** $20 credits, 3 seats. **Max ($100/mo):** $130 credits, Gmail connector. **Scale ($399/mo):** $600 credits, unlimited seats, OCR PDF, S3/crawler, SOC 2/HIPAA, self-hosted option. **Enterprise:** Custom ([supermemory.ai/pricing](https://supermemory.ai/pricing)). |
| **4. Durability Claims** | **Unverified** (no `fdatasync` guarantee published). Local mode stores state in `~/.supermemory` or a Docker volume; emphasizes automatic forgetting of expired facts and contradiction resolution ([github.com/supermemoryai/supermemory](https://github.com/supermemoryai/supermemory)). |
| **5. LLM/Embed on Write & Latency** | **Yes**—`learner-1` (cloud) or configured LLM + local/cloud embedder processes ingested content to extract facts and update profiles. Published latency: **~50ms** user profiles (README); production median **187ms server / 356ms E2E** (Search), **166ms server / 248ms E2E** (Profile) ([supermemory.ai](https://supermemory.ai), [github.com/supermemoryai/supermemory](https://github.com/supermemoryai/supermemory)). |
| **6. MCP & Coding Agents** | Hosted/open-source MCP (`https://mcp.supermemory.ai/mcp`) + dedicated plugins for **Claude Code, Codex, Cursor, Windsurf, VS Code, Muse Code, OpenCode, OpenClaw, Hermes, Claude Desktop** ([github.com/supermemoryai/supermemory](https://github.com/supermemoryai/supermemory)). |
| **7. Website Design** | Headline: *"supermemory is building the default engine for memory and continual learning for agents."* Technical paper aesthetic: cool newsprint gray (`#F4F4F6`), deep ink (`#0B1015`), electric cobalt blue (`#0562EF`), left-rail index navigation, animated dotted-grid SVG schematics, `Geist` / `Geist Mono` / `Space Grotesk` ([supermemory.ai](https://supermemory.ai)). |

### 6. Redis Agent Memory (Redis Iris + V0 OSS Server)
| Attribute | Findings |
| :--- | :--- |
| **1. Positioning** | *"Agentic memory for consistent experiences"* / *"Redis Agent Memory is Redis's managed memory layer for AI agents"* ([redis.io/agent-memory](https://redis.io/agent-memory/), [github.com/redis/agent-memory-server](https://github.com/redis/agent-memory-server)). |
| **2. Architecture & License** | Two-tier model: **Session memory** (ordered events with TTL + auto-summarization in Redis) and **Long-term memory** (background-extracted facts + vector embeddings in Redis). Managed **Redis Iris** service on Redis Cloud/K8s; legacy OSS server in `V0/` (no longer actively maintained) uses Redis + Docket workers + LiteLLM. **Apache-2.0** ([github.com/redis/agent-memory-server](https://github.com/redis/agent-memory-server), [redis.io/docs](https://redis.io/docs/latest/develop/ai/context-engine/agent-memory/)). |
| **3. Hosted Pricing (seen Oct 31, 2026)** | In **Public Preview** on Redis Cloud: **Free Quick-Create tier** runs on a Free 30MB Redis Cloud database with BYOK LLM credentials; standalone per-call/per-GB Agent Memory tier pricing beyond standard Redis Cloud database plans is **unverified** ([redis.io/docs](https://redis.io/docs/latest/operate/iris/agent-memory/create-service/)). |
| **4. Durability Claims** | Session and long-term memories use configurable **TTLs**; underlying durability depends on Redis Cloud / Redis Enterprise persistence (in-memory first, AOF/RDB), not synchronous per-write `fdatasync` by default (**unverified** for Iris service) ([redis.io/docs](https://redis.io/docs/latest/develop/ai/context-engine/agent-memory/)). |
| **5. LLM/Embed on Write & Latency** | Session writes append to Redis in-memory and **asynchronously** trigger background LLM extraction/summarization + vector embedding so the live agent loop isn't blocked. Exact ms latency **unverified** ([github.com/redis/agent-memory-server](https://github.com/redis/agent-memory-server)). |
| **6. MCP & Coding Agents** | `V0` OSS server includes an SSE/stdio MCP server (`agent-memory mcp`); managed Redis Iris docs currently highlight Python SDK, TypeScript SDK, and REST API (MCP support in managed Iris **unverified**) ([github.com/redis/agent-memory-server/blob/main/V0/README.md](https://github.com/redis/agent-memory-server/blob/main/V0/README.md)). |
| **7. Website Design** | Headline/Banner: *"86.5% accuracy. ~$0.07 per session. See how Redis stacks up in the Agent Memory Benchmark."* Dark "midnight/dusk" theme (`#091A23`), signature Redis red (`#FF4438`), `Space Grotesk` + `Space Mono` typography ([redis.io/agent-memory](https://redis.io/agent-memory/)). |

### 7. Cognee
| Attribute | Findings |
| :--- | :--- |
| **1. Positioning** | *"Memory for Agents, Teams, and People. Connect Slack, GitHub, Linear to Cognee and help agents recall what your company knows."* ([cognee.ai](https://www.cognee.ai)) |
| **2. Architecture & License** | Tri-store pipeline (`remember`, `recall`, `improve`, `forget`): relational (**SQLite/Postgres**), vector (**LanceDB/PGVector**), and graph (**Ladybug/Neo4j/Kuzu**, or single-Postgres demo). Supports local keyless extraction via **GLiNER** + local embeddings, or cloud LLMs. Local Python/Docker or **Cognee Cloud** (scales to zero when idle). **Apache-2.0** ([github.com/topoteretes/cognee](https://github.com/topoteretes/cognee), [docs.cognee.ai/cognee-cloud/overview](https://docs.cognee.ai/cognee-cloud/overview)). |
| **3. Hosted Pricing (seen Oct 31, 2026)** | **Open Source Local ($0):** Free forever. **Enterprise BYOC Engagements:** Fixed-scope VPC deployments (Startup 12-mo heavily discounted for pre-Series B; Enterprise 6-mo, 12-mo recommended, 24-mo)—exact dollar prices **unverified** (not listed publicly). Self-serve Cognee Cloud (`platform.cognee.ai`, running on `gpt-oss-120b`) dollar rates **unverified** ([cognee.ai/pricing](https://www.cognee.ai/pricing)). |
| **4. Durability Claims** | v1.6.0 (Sept 2026) notes "pipeline recovery preserves completed documents after crashes"; no per-write `fdatasync` guarantee claimed ([github.com/topoteretes/cognee](https://github.com/topoteretes/cognee)). |
| **5. LLM/Embed on Write & Latency** | Always runs entity/graph extraction + embedding on `remember`—either via **local GLiNER + local embedder** (no LLM API call) or cloud LLM (`LLM_API_KEY`). Latency claims **unverified** ([github.com/topoteretes/cognee](https://github.com/topoteretes/cognee)). |
| **6. MCP & Coding Agents** | Ships MCP server (`cognee-mcp`) + dedicated marketplace plugins (`topoteretes/cognee-integrations`) for **Claude Code, Codex (via hooks), Cursor, Cline, OpenClaw** ([github.com/topoteretes/cognee](https://github.com/topoteretes/cognee)). |
| **7. Website Design** | Headline: *"Memory for Agents, Teams, and People"*. Pitch-black (`#000000`) background, crisp white text, emerald green (`oklch(69.6% .17 162.48)`) and royal blue (`oklch(62.3% .214 259.815)`) accents, 3-step deployment cards (`5 min Local`, `1 day Connect`, `1 week Production`) ([cognee.ai](https://www.cognee.ai)). |

### 8. Claude Code Built-in Memory (`CLAUDE.md` / Auto Memory / API Memory Tool)
| Attribute | Findings |
| :--- | :--- |
| **1. Positioning** | *"Give Claude persistent instructions with CLAUDE.md or AGENTS.md files, and let Claude accumulate learnings automatically with auto memory."* ([code.claude.com/docs/en/memory](https://code.claude.com/docs/en/memory)) |
| **2. Architecture & License** | **1) `CLAUDE.md` / `AGENTS.md` / `.claude/rules/*.md`:** User-written plain-text markdown files. **2) Auto memory:** Claude-written markdown notes (`user`, `feedback`, `project`, `reference` frontmatter types) stored locally at `~/.claude/projects/<project>/memory/` (first 200 lines / 25KB loaded at session start). **3) API Memory Tool:** Client-side `/memories` file operations handler. **Proprietary** ([code.claude.com/docs/en/memory](https://code.claude.com/docs/en/memory), [platform.claude.com](https://platform.claude.com/docs/en/agents-and-tools/tool-use/memory-tool)). |
| **3. Hosted Pricing (seen Oct 31, 2026)** | Included at no extra charge in Claude Code / Claude API; consumes normal input/output tokens when loaded into context ([code.claude.com/docs/en/memory](https://code.claude.com/docs/en/memory)). |
| **4. Durability Claims** | Standard OS filesystem writes to local markdown files; no transactional database or `fdatasync` guarantee (**unverified**) ([code.claude.com/docs/en/memory](https://code.claude.com/docs/en/memory)). |
| **5. LLM/Embed on Write & Latency** | No embedding DB; the active session LLM decides when to write a markdown note to disk. Zero retrieval latency (loaded directly from disk at startup or via file read) ([code.claude.com/docs/en/memory](https://code.claude.com/docs/en/memory)). |
| **6. MCP & Coding Agents** | Native to **Claude Code**; reads `AGENTS.md` (v2.1.277+) and imports rules from **Cursor, GitHub Copilot, Windsurf, Cline, Devin** via `/init` or `/import` ([code.claude.com/docs/en/memory](https://code.claude.com/docs/en/memory)). |
| **7. Website Design** | Headline: *"How Claude remembers your project"*. Warm parchment/ivory light mode and warm charcoal dark mode with terracotta/clay orange accents, clean Mintlify documentation layout ([code.claude.com/docs/en/memory](https://code.claude.com/docs/en/memory)). |

### 9. OpenAI ChatGPT Memory & Codex CLI Memory
| Attribute | Findings |
| :--- | :--- |
| **1. Positioning** | ChatGPT: *"When Memory is enabled, ChatGPT can remember relevant preferences and details from your chats and other available sources."* ([help.openai.com](https://help.openai.com/en/articles/8590148-memory-in-chatgpt)). Codex CLI: *"Codex CLI is a coding agent from OpenAI that runs locally on your computer."* ([github.com/openai/codex](https://github.com/openai/codex)). |
| **2. Architecture & License** | **ChatGPT:** Cloud-hosted **Saved Memories**, **Memory Summary**, chat history, and connected app sources (e.g., Gmail)—**Proprietary**. **Codex CLI:** Local Rust binary reading hierarchical `AGENTS.md` files, local session transcripts, and MCP servers (**Apache-2.0**) ([help.openai.com](https://help.openai.com/en/articles/8590148-memory-in-chatgpt), [github.com/openai/codex](https://github.com/openai/codex)). |
| **3. Hosted Pricing (seen Oct 31, 2026)** | Included with ChatGPT accounts (Free, Plus, Pro, Business, Edu, Enterprise) or OpenAI API key usage; no standalone memory SKU ([github.com/openai/codex](https://github.com/openai/codex)). |
| **4. Durability Claims** | **Unverified** (opaque cloud storage for ChatGPT; local files for Codex CLI). |
| **5. LLM/Embed on Write & Latency** | ChatGPT uses model inference to synthesize/update Saved Memories and Memory Summaries; latency **unverified** ([help.openai.com](https://help.openai.com/en/articles/8590148-memory-in-chatgpt)). |
| **6. MCP & Coding Agents** | Codex CLI configures MCP servers in `~/.codex/config.toml` and supports lifecycle hooks (`features.hooks = true`); runs in terminal, VS Code, Cursor, Windsurf ([github.com/openai/codex](https://github.com/openai/codex), [github.com/topoteretes/cognee](https://github.com/topoteretes/cognee)). |
| **7. Website Design** | Minimalist monochrome black-and-white editorial layout with soft warm-gray cards and system/sans typography ([learn.chatgpt.com/docs](https://learn.chatgpt.com/docs)). |

### 10. Notable Local Coding-Agent Competitor: Engram (`Gentleman-Programming/engram`)
| Attribute | Findings |
| :--- | :--- |
| **1. Positioning** | *"One binary — Memory without a stack... Project-aware — The right memory for the right repo"* ([github.com/Gentleman-Programming/engram](https://github.com/Gentleman-Programming/engram)). |
| **2. Architecture & License** | Closest direct architecture to AtticDB: single **Go binary** backed by local **SQLite + FTS5** (`~/.engram/engram.db`), plus optional chunked Git Sync and optional Engram Cloud replication. **MIT** ([github.com/Gentleman-Programming/engram](https://github.com/Gentleman-Programming/engram)). |
| **3. Hosted Pricing (seen Oct 31, 2026)** | OSS local binary + Git Sync are **Free ($0)**; Engram Cloud pricing is **unverified** ([github.com/Gentleman-Programming/engram](https://github.com/Gentleman-Programming/engram)). |
| **4. Durability Claims** | Local SQLite database is authoritative with `engram doctor`/`repair` commands; explicit `fdatasync`-per-ack guarantee is **unverified** ([github.com/Gentleman-Programming/engram](https://github.com/Gentleman-Programming/engram)). |
| **5. LLM/Embed on Write & Latency** | **No LLM or embedding call on write**—agents call MCP tools directly and Engram indexes text in SQLite FTS5 locally. Latency numbers **unverified** ([github.com/Gentleman-Programming/engram](https://github.com/Gentleman-Programming/engram)). |
| **6. MCP & Coding Agents** | Built-in MCP stdio/HTTP server + CLI/TUI; integrates with **Claude Code, Codex, VS Code (Copilot), Cursor, Windsurf, Gemini CLI, OpenCode, Antigravity** ([github.com/Gentleman-Programming/engram](https://github.com/Gentleman-Programming/engram)). |
| **7. Website Design** | GitHub-first project with ASCII architecture diagrams and dark/amber brain-circuit emblem ([github.com/Gentleman-Programming/engram](https://github.com/Gentleman-Programming/engram)). |

### 11. Glen (`tryglen.com`, added December 8, 2026)
| Attribute | Findings |
| :--- | :--- |
| **1. Positioning** | *"Your agents finally learn and never forget."* Backed by Y Combinator. Records agent sessions and connects to team apps ([tryglen.com](https://tryglen.com)). |
| **2. Architecture & License** | Hosted service at `app.tryglen.com`. Recalls in a parallel thread and injects context while the agent works. Answers from Slack, any MCP client or the web app. Per-memory access control at recall. License **unverified** ([tryglen.com](https://tryglen.com)). |
| **3. Hosted Pricing (seen Dec 8, 2026)** | Free: 15,000 memories, up to 3 people. Personal: 250,000 memories + integrations. Team: no limits + integrations. Dollar prices **unverified** ([tryglen.com](https://tryglen.com)). |
| **4. Durability Claims** | **Unverified**. |
| **5. LLM/Embed on Write & Latency** | **Unverified**. Claims 21% faster merge and 29% fewer tokens on 100 replayed PRs ([tryglen.com](https://tryglen.com)). |
| **6. MCP & Coding Agents** | Claude Code, Codex, Cursor, Pi and custom agents ([tryglen.com](https://tryglen.com)). |

### 12. AlwaysOn Memory (`always-on.cloud`, added December 8, 2026)
| Attribute | Findings |
| :--- | :--- |
| **1. Positioning** | Hosted project memory for AI coding tools and chat apps over MCP ([always-on.cloud](https://always-on.cloud)). |
| **2. Architecture & License** | 1 SQLite Durable Object per workspace. Markdown pages, handoffs and inbox messages. Explicit writes, no background capture. Edits replace pages in place with no older versions. Keyword search with SQLite FTS5, no embeddings ([always-on.cloud/docs/concepts/how-it-works](https://always-on.cloud/docs/concepts/how-it-works)). License **unverified**. |
| **3. Hosted Pricing (seen Dec 8, 2026)** | Free $0 (150 pages, 300 requests/day), Pro Solo $12/mo (2,500 pages), Team $39/mo (up to 5 seats, 10,000 pages). No overage fees; OAuth app count is gated by plan (1/5/15) ([always-on.cloud/docs/reference/plans-and-limits](https://always-on.cloud/docs/reference/plans-and-limits)). |
| **4. Durability Claims** | **Unverified**. |
| **5. LLM/Embed on Write & Latency** | No extraction step stated; writes are explicit. Latency **unverified**. |
| **6. MCP & Coding Agents** | Hosted Streamable HTTP MCP with 17 tools. OAuth 2.1 PKCE for ChatGPT, Claude, Grok and other chat apps; bearer keys for 13 editors and CLIs ([always-on.cloud/docs/reference/mcp-protocol](https://always-on.cloud/docs/reference/mcp-protocol)). |

### 13. bettermemory (`better-memory/bettermemory`, added December 8, 2026)
| Attribute | Findings |
| :--- | :--- |
| **1. Positioning** | *"OpenClaw's and Hermes's memory for any agent. Runs inside your app."* Open-sourced by the Glen team on Dec 8, 2026 ([github.com/better-memory/bettermemory](https://github.com/better-memory/bettermemory)). |
| **2. Architecture & License** | TypeScript library, no hosted service. Memory is `SOUL.md`, `USER.md`, `MEMORY.md`, daily notes and past sessions. Files by default; SQLite or Postgres in 1 line. **MIT** ([github.com/better-memory/bettermemory](https://github.com/better-memory/bettermemory)). |
| **3. Hosted Pricing** | None, it is a library. |
| **4. Durability Claims** | **Unverified**. |
| **5. LLM/Embed on Write & Latency** | The agent edits memory files with tool calls. Search is BM25, with optional vectors through a user-supplied embed function ([github.com/better-memory/bettermemory](https://github.com/better-memory/bettermemory)). |
| **6. MCP & Coding Agents** | Adapters for Vercel AI SDK, Claude Agent SDK, OpenAI Agents SDK, plus Claude Code, Codex and Pi plugins. No MCP server listed ([github.com/better-memory/bettermemory](https://github.com/better-memory/bettermemory)). |

---

## 4 Praised Dev-Tool / Database Sites (Non-Dark-Purple-Gradient)

1. **MotherDuck** ([motherduck.com](https://motherduck.com)) — **Warm Retro-Tactile Light Mode:** Uses warm cream/ivory backgrounds, high-energy tangerine orange (`#FF9538`) and yellow accents, `Aeonik Mono` + `Inter` typography, and playful isometric hardware/duck illustrations instead of dark SaaS glow.
2. **Oxide Computer** ([oxide.computer](https://oxide.computer)) — **Industrial Hardware Datasheet:** Matte charcoal surfaces paired with oxidized copper-green (`#48D597`) hairlines, `Suisse Intl` + `GT America Mono`, and numbered CAD-style technical schematics (`Fig. 1`, `Fig. 2`) that look like an engineering manual.
3. **DuckDB** ([duckdb.org](https://duckdb.org)) — **Utilitarian Swiss Grid:** Stark black-and-white documentation-grade grid with high-visibility safety yellow (`#FFF000`) accents, crisp 1px borders, instant OS/language install tabs, and zero decorative gradients.
4. **TigerBeetle** ([tigerbeetle.com](https://tigerbeetle.com)) — **Safety-Critical Systems Engineering:** Heavy condensed industrial display type (`Big Shoulders` 800 + `Azeret Mono` + `Work Sans`), warm amber (`#FFA55C`) and mint (`#93FCB5`) highlights, live 700x deterministic simulation counters, and Jepsen/SSD fault citations front-and-center—ideal inspiration for AtticDB's `fdatasync` durability story.