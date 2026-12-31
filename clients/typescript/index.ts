type Meta = Record<string, unknown>;
export type Turn = { role: "user" | "assistant" | "system" | "tool"; content: string; meta?: Meta };
type Stored = { lsn: number; commit_time_ns: string; content: string; meta: Meta | null; lossy?: boolean };
export type Fact = Stored & { key: string; agent: string };
type SavedTurn = Stored & { seq: number; role: Turn["role"] };
export type Hit = (Fact & { kind: "fact" }) | (SavedTurn & { kind: "turn"; agent: string; session: string });
export type Window = {
  turns: (SavedTurn | { seq: number; lsn: number; redacted: true; purged: boolean })[];
  truncated: boolean; as_of_lsn: number; next: number | null;
};
export type Cursor = { at: number; offset: number; skip: number } &
  ({ key: string } | { agent: string; session: string; seq: number });
export type ExportPage = {
  format: "markdown"; at: number; next: Cursor | null;
  chunks: { path: string; offset: number; markdown: string }[];
};
type Receipt<T> = { outcome: "committed" } & (
  | ({ receipt_missing: false; deduplicated: boolean; txn: number } & T)
  | { receipt_missing: true; receipt: null }
);
type Write = { idemKey?: string; resume?: OutcomeUnknown };
type FactWrite = Write & { agent?: string; ifLsn?: number };
type Page = { limit?: number; maxBytes?: number };

export class AtticDBError extends Error {
  constructor(message: string, readonly idemKey?: string) {
    super(message);
    this.name = new.target.name;
  }
}
export class OutcomeUnknown extends AtticDBError {}
export class NotCommitted extends AtticDBError {}
export class Conflict extends NotCommitted {}
export class Unauthorized extends NotCommitted {}
export class HTTP402 extends NotCommitted {}
export class TooLarge extends NotCommitted {}
export class RateLimited extends NotCommitted {}

const refusals: Record<number, typeof NotCommitted> = {
  401: Unauthorized, 402: HTTP402, 413: TooLarge, 429: RateLimited,
};

function retryAfter(value: string | null) {
  if (!value) return 0;
  if (/^\d+$/.test(value)) return Number(value) * 1000;
  if (!/^[A-Za-z]{3}, \d\d [A-Za-z]{3} \d{4} \d\d:\d\d:\d\d GMT$/.test(value)) return 0;
  return Math.max(0, Date.parse(value) - Date.now()) || 0;
}

// Fetch can retain a proxy after its environment variable is deleted.
let proxySeen = false;
function proxyWarning(url: URL) {
  if (url.protocol !== "http:") return;
  const {process} = globalThis as {process?: {
    env?: Record<string, string | undefined>; versions?: {bun?: string}; execArgv?: string[];
  }};
  const env = process?.env;
  if (!env) return;
  if (env.http_proxy || env.HTTP_PROXY) {
    const flag = /--use[-_]env[-_]proxy/;
    proxySeen ||= !!process?.versions?.bun || env.NODE_USE_ENV_PROXY === "1" ||
      !!process?.execArgv?.some(arg => flag.test(arg)) || flag.test(env.NODE_OPTIONS ?? "");
  }
  if (!proxySeen) return;
  const bypass = (env.no_proxy ?? env.NO_PROXY ?? "").split(",").map(entry => entry.trim());
  if (!bypass.some(entry => entry === "*" || entry === url.host || entry === url.hostname))
    return `Refusing plain HTTP through a proxy. Set NO_PROXY=${url.hostname} or use HTTPS.`;
}

function parseReply(data: string) {
  // Node 20 rounds integers before a JSON reviver runs. Quote only record timestamps, not metadata.
  const tokens = /\\.|"commit_time_ns"\s*:\s*(\d+)|["{}]/g;
  let depth = 0, quoted = false, start = 0, exact = "";
  for (let match; (match = tokens.exec(data));) {
    const [token, ns] = match;
    if (token === '"') quoted = !quoted;
    if (quoted) continue;
    if (token === "{") depth++;
    if (token === "}") depth--;
    if (ns && depth === 2) {
      exact += data.slice(start, tokens.lastIndex - ns.length) + `"${ns}"`;
      start = tokens.lastIndex;
    }
  }
  return JSON.parse(exact + data.slice(start));
}

export class Client {
  #url: string;
  #token: string;

  constructor(url: string, token: string, readonly retryDeadline = 30) {
    const base = new URL(url);
    if (base.username || base.password || base.pathname !== "/" || base.search || base.hash)
      throw new TypeError("Use only the server origin, e.g. https://example.org, without a path or credentials");
    if (base.protocol === "http:" && base.hostname === "localhost") base.hostname = "127.0.0.1";
    if (base.protocol !== "https:" && !(base.protocol === "http:" && ["127.0.0.1", "[::1]"].includes(base.hostname)))
      throw new TypeError("Use HTTPS or loopback HTTP");
    const warning = proxyWarning(base);
    if (warning) throw new TypeError(warning);
    if (!/^[ -~]+$/.test(token)) throw new TypeError("Token must be printable ASCII");
    this.#url = base.origin;
    this.#token = token;
  }

  append(agent: string, session: string, turns: readonly Turn[], options: Write = {}) {
    return this.#request<Receipt<{ first_lsn: number; last_lsn: number; seqs: number[] }>>(
      "append", {agent, session, turns}, options);
  }

  async window(agent: string, session: string, options: Page & { last?: number; sinceSeq?: number }) {
    const {last, sinceSeq, limit = 1000, maxBytes} = options;
    const page = await this.#request<Window>("window", {
      agent, session, last, since_seq: sinceSeq, limit: options.limit, max_bytes: maxBytes,
    });
    const end = page.turns.at(-1);
    if (!end && page.truncated) throw new AtticDBError("No turn fits in this window. Increase maxBytes and retry.");
    const more = page.truncated || page.turns.length === Math.min(limit, 1000);
    page.next = sinceSeq != null && end && more ? end.seq + 1 : null;
    return page;
  }

  search(query: string, options: Page & {
    before?: number; order?: "newest" | "relevance" | "hybrid"; kind?: "turn" | "fact";
  } = {}) {
    const {limit, before, order, kind, maxBytes} = options;
    return this.#request<{hits: Hit[]; next: number | null}>("search",
      {q: query, limit, before, order, kind, max_bytes: maxBytes});
  }

  factPut(key: string, content: string, options: FactWrite & {meta?: Meta} = {}) {
    const {agent, meta, ifLsn} = options;
    return this.#request<Receipt<{lsn: number}>>("facts/put", {key, content, agent, meta, if_lsn: ifLsn}, options);
  }

  async factGet(key: string) {
    return (await this.#request<{fact: Fact | null}>("facts/get", {key})).fact;
  }

  factList(prefix = "", {after, limit, maxBytes}: Page & {after?: string} = {}) {
    return this.#request<{facts: Fact[]; next: string | null}>("facts/list", {prefix, after, limit, max_bytes: maxBytes});
  }

  factDelete(key: string, options: FactWrite = {}) {
    return this.#request<Receipt<{lsn: number}>>("facts/delete", {key, agent: options.agent, if_lsn: options.ifLsn}, options);
  }

  export({after, maxBytes}: {after?: Cursor; maxBytes?: number} = {}) {
    const query: Meta = {format: "markdown", max_bytes: maxBytes};
    for (const [key, value] of Object.entries(after ?? {}))
      query[["at", "skip", "offset"].includes(key) ? key : "after_" + key] = value;
    return this.#request<ExportPage>("export", query);
  }

  async #request<T>(path: string, fields: Meta, write?: Write): Promise<T> {
    const key = write && (write.resume?.idemKey ?? write.idemKey ?? crypto.randomUUID().replaceAll("-", ""));
    const url = new URL("/v1/" + path, this.#url);
    const headers = new Headers({Authorization: "Bearer " + this.#token});
    if (write) headers.set("Content-Type", "application/json");
    else for (const [k, v] of Object.entries(fields)) if (v != null) url.searchParams.set(k, String(v));
    const body = write ? JSON.stringify({...fields, idem_key: key}, (field, value) => {
      if (/\p{Surrogate}/u.test(field) || (typeof value === "string" && /\p{Surrogate}/u.test(value)))
        throw write.resume ?? new NotCommitted("not_committed: request contains a lone surrogate", key);
      return value;
    }) : undefined;
    const deadline = performance.now() + this.retryDeadline * 1000;
    let unknown = !!write?.resume;
    let detail = "less than 2 s left";
    let transportCode = "";
    let failure = write ? NotCommitted : AtticDBError;
    for (let backoff = 50; deadline - performance.now() >= 2000; backoff = Math.min(backoff * 2, 2000)) {
      // Bun reads proxy settings again on each fetch.
      const warning = proxyWarning(url);
      if (warning) {
        detail = warning;
        failure = write ? NotCommitted : AtticDBError;
        break;
      }
      let status = 0, after = 0;
      let reply: Meta = {};
      try {
        const response = await fetch(url, {
          method: write ? "POST" : "GET", headers, body, redirect: "manual",
          signal: AbortSignal.timeout(Math.ceil(deadline - performance.now())),
        });
        status = response.status;
        if (status === 429) after = retryAfter(response.headers.get("Retry-After"));
        const data = await response.text();
        try { reply = parseReply(data); }
        catch { if (refusals[status]) reply = {error: data.trim()}; else throw new Error(); }
        if (!reply || typeof reply !== "object" || Array.isArray(reply)) throw new Error();
        if (!write && status === 200) return reply as T;
        if (write && reply.outcome === "committed")
          return {...reply, receipt_missing: !(path === "append" ? "seqs" in reply : "txn" in reply)} as T;
        detail = [status, reply.error, reply.message].filter(Boolean).join(" ");
        failure = write && reply.error === "conflict" ? Conflict : refusals[status] ?? (write ? NotCommitted : AtticDBError);
        // Only an explicit commit can settle a previous unknown.
        const outcome = "outcome" in reply ? reply.outcome : refusals[status] && "not_committed";
        if (write && outcome !== "not_committed") unknown = true;
        if (!unknown && status !== 429) break;
      } catch (error) {
        // Some runtimes expose a failed connect. An opaque fetch error proves nothing.
        const cause = (error instanceof Error ? error.cause ?? error : {}) as {syscall?: string; code?: string};
        const code = cause.code ?? "";
        const unsent = cause.syscall === "connect" || cause.syscall === "getaddrinfo" ||
          /^(ECONNREFUSED|ConnectionRefused|ENOTFOUND|EAI_AGAIN|UND_ERR_CONNECT_TIMEOUT)$/.test(code) ||
          /^(ERR_TLS_CERT_|CERT_|DEPTH_ZERO_SELF_SIGNED_CERT|SELF_SIGNED_CERT_IN_CHAIN|UNABLE_TO_VERIFY_|UNABLE_TO_GET_ISSUER_CERT)/.test(code);
        detail = (unsent ? "connect failed" : "transport error or malformed reply") + (code ? `: ${code}` : "");
        if (!write) throw new AtticDBError(detail);
        if (!unsent && code) transportCode = code;
        if (!unsent) unknown = true;
      }
      if (performance.now() + Math.max(after, backoff) + 2000 > deadline) break;
      const delay = Math.max(after, backoff * (1 + Math.random()) / 2);
      await new Promise(resolve => setTimeout(resolve, delay));
    }
    if (transportCode && !detail.includes(transportCode)) detail = `${transportCode}; ${detail}`;
    if (unknown) throw new OutcomeUnknown(`unknown: the write may be saved (${detail})`, key);
    throw new failure(write ? `not_committed: nothing was written (${detail})` : `GET /v1/${path} failed (${detail})`, key);
  }
}
