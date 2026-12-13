/**
 * Minimal client for the parts of the `fluctlight serve` HTTP API this package uses.
 *
 * Endpoints (all JSON, `Authorization: Bearer <key>` when a key is set):
 *   GET  /api/v1/health
 *   POST /api/v1/experience  {content, context, salience}  -> {engram_id, gate_rejected, ...}
 *   POST /api/v1/activate    {cue, limit}                  -> {recalls: [{engram_id, activation, episode}]}
 *   POST /api/v1/query       {query: {op: "forget", engram_id} | {op: "list_engrams", page, page_size}}
 *
 * Memories are scoped through the episode `context`: a memory stored with scope
 * `user-1` gets context `<contextPrefix>:user-1`, and recall only returns hits
 * whose context matches.
 */

/** Largest page `list_engrams` returns. */
const MAX_PAGE_SIZE = 200;
/** Largest recall pool requested while widening a filtered recall. */
const MAX_POOL = 4096;

export const NIL_UUID = "00000000-0000-0000-0000-000000000000";

export interface FluctlightMemoryOptions {
  /** Base URL of `fluctlight serve`. Default: `FLUCTLIGHT_SERVE_URL` or `http://127.0.0.1:8792`. */
  baseUrl?: string;
  /** Bearer token. Default: `FLUCTLIGHT_API_KEY` (unset = no Authorization header). */
  apiKey?: string;
  /** Default scope for remember/recall. Default: `"default"`. */
  scope?: string;
  /** Episode context prefix. Default: `"vercel-ai"`. */
  contextPrefix?: string;
  /** Per-request timeout in ms. Default: 30000. */
  timeoutMs?: number;
  /** Custom fetch (e.g. for proxies). Default: global fetch. */
  fetch?: typeof fetch;
}

export interface RememberResult {
  /** True when the memory got its own episode in the brain. */
  stored: boolean;
  /** The episode id, or null when the separation gate refused the text. */
  engramId: string | null;
  /** The gate's reason when it refused the text (usually: a near-copy already exists). */
  rejectedReason: string | null;
}

export interface MemoryHit {
  engramId: string;
  text: string;
  scope: string;
  /** FluctlightDB activation; higher is more relevant, no fixed range. */
  score: number;
}

export interface StoredMemory {
  engramId: string;
  text: string;
  scope: string;
  salience: number;
}

export class FluctlightHttpError extends Error {
  readonly status: number;
  readonly body: string;
  constructor(status: number, body: string, path: string) {
    super(`fluctlight serve ${path} returned HTTP ${status}: ${body}`);
    this.name = "FluctlightHttpError";
    this.status = status;
    this.body = body;
  }
}

interface ActivateResponse {
  recalls?: Array<{
    engram_id?: string;
    activation?: number;
    episode?: { content?: string; context?: string };
  }>;
}

interface ExperienceResponse {
  engram_id?: string;
  gate_rejected?: boolean;
  gate_reason?: string | null;
}

interface ListResponse {
  total?: number;
  items?: Array<{ engram_id: string; content: string; context: string; salience: number }>;
}

export class FluctlightMemory {
  readonly baseUrl: string;
  readonly scope: string;
  readonly contextPrefix: string;
  private readonly apiKey: string;
  private readonly timeoutMs: number;
  private readonly fetchImpl: typeof fetch;

  constructor(options: FluctlightMemoryOptions = {}) {
    const env = typeof process !== "undefined" ? process.env : {};
    this.baseUrl = (options.baseUrl ?? env.FLUCTLIGHT_SERVE_URL ?? "http://127.0.0.1:8792").replace(/\/+$/, "");
    this.apiKey = options.apiKey ?? env.FLUCTLIGHT_API_KEY ?? "";
    this.scope = options.scope ?? "default";
    this.contextPrefix = options.contextPrefix ?? "vercel-ai";
    this.timeoutMs = options.timeoutMs ?? 30_000;
    this.fetchImpl = options.fetch ?? fetch;
  }

  /** A view of the same server with a different default scope. */
  withScope(scope: string): FluctlightMemory {
    return new FluctlightMemory({
      baseUrl: this.baseUrl,
      apiKey: this.apiKey,
      scope,
      contextPrefix: this.contextPrefix,
      timeoutMs: this.timeoutMs,
      fetch: this.fetchImpl,
    });
  }

  contextFor(scope: string = this.scope): string {
    return `${this.contextPrefix}:${scope}`;
  }

  private scopeOf(context: string | undefined): string | null {
    const prefix = `${this.contextPrefix}:`;
    return context && context.startsWith(prefix) ? context.slice(prefix.length) : null;
  }

  private async request<T>(method: "GET" | "POST", path: string, body?: unknown): Promise<T> {
    const headers: Record<string, string> = {};
    if (body !== undefined) headers["Content-Type"] = "application/json";
    if (this.apiKey) headers.Authorization = `Bearer ${this.apiKey}`;
    const res = await this.fetchImpl(`${this.baseUrl}${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(this.timeoutMs),
    });
    const text = await res.text();
    if (!res.ok) throw new FluctlightHttpError(res.status, text, path);
    return (text ? JSON.parse(text) : {}) as T;
  }

  /** True when the server answers `/api/v1/health` with 200. */
  async health(): Promise<boolean> {
    try {
      await this.request("GET", "/api/v1/health");
      return true;
    } catch {
      return false;
    }
  }

  /** Store `text` as an episode in `scope`. */
  async remember(text: string, options: { scope?: string; salience?: number } = {}): Promise<RememberResult> {
    const content = text.trim();
    if (!content) throw new Error("cannot remember empty text");
    const out = await this.request<ExperienceResponse>("POST", "/api/v1/experience", {
      content,
      context: this.contextFor(options.scope),
      salience: options.salience ?? 0.7,
    });
    const id = out.engram_id ?? "";
    const stored = Boolean(id) && id !== NIL_UUID && !out.gate_rejected;
    return {
      stored,
      engramId: stored ? id : null,
      rejectedReason: stored ? null : (out.gate_reason ?? "not stored"),
    };
  }

  /**
   * Memories ranked by FluctlightDB activation of `query`.
   * `scope: null` searches every scope under this client's context prefix.
   */
  async recall(query: string, options: { scope?: string | null; limit?: number } = {}): Promise<MemoryHit[]> {
    const limit = options.limit ?? 5;
    if (limit <= 0 || !query.trim()) return [];
    const wanted = options.scope === undefined ? this.scope : options.scope;
    // The scope filter applies after ranking, so widen the pool until enough
    // hits pass it or the server has no more to give.
    for (let pool = Math.max(limit * 4, 16); ; pool = Math.min(pool * 4, MAX_POOL)) {
      const out = await this.request<ActivateResponse>("POST", "/api/v1/activate", { cue: query, limit: pool });
      const recalls = out.recalls ?? [];
      const hits: MemoryHit[] = [];
      for (const r of recalls) {
        const scope = this.scopeOf(r.episode?.context);
        if (scope === null || (wanted !== null && scope !== wanted) || !r.engram_id) continue;
        hits.push({ engramId: r.engram_id, text: r.episode?.content ?? "", scope, score: Number(r.activation ?? 0) });
        if (hits.length >= limit) break;
      }
      if (hits.length >= limit || recalls.length < pool || pool >= MAX_POOL) return hits;
    }
  }

  /** Forget one episode. Returns whether the server removed it. */
  async forget(engramId: string): Promise<boolean> {
    const out = await this.request<{ removed?: boolean }>("POST", "/api/v1/query", {
      query: { op: "forget", engram_id: engramId },
    });
    return Boolean(out.removed);
  }

  /**
   * Every stored memory in `scope` (`null` = all scopes under the prefix).
   * Pages through `list_engrams`, so it reads the whole brain; fine for small
   * brains, slow for large ones.
   */
  async list(options: { scope?: string | null; pageSize?: number } = {}): Promise<StoredMemory[]> {
    const wanted = options.scope === undefined ? this.scope : options.scope;
    const requested = options.pageSize ?? MAX_PAGE_SIZE;
    if (!Number.isInteger(requested) || requested < 1) throw new Error(`pageSize must be a positive integer, got ${requested}`);
    // The server caps list_engrams pages; a larger size would end paging after one short page.
    const pageSize = Math.min(requested, MAX_PAGE_SIZE);
    const out: StoredMemory[] = [];
    for (let page = 0; ; page++) {
      const res = await this.request<ListResponse>("POST", "/api/v1/query", {
        query: { op: "list_engrams", page, page_size: pageSize },
      });
      const items = res.items ?? [];
      for (const it of items) {
        const scope = this.scopeOf(it.context);
        if (scope === null || (wanted !== null && scope !== wanted)) continue;
        out.push({ engramId: it.engram_id, text: it.content, scope, salience: it.salience });
      }
      if (items.length < pageSize || (page + 1) * pageSize >= (res.total ?? 0)) break;
    }
    return out;
  }
}
