// Webhooks: GitHub, Forgejo and generic hooks in, the delivery log and its routes.
import { flag, object, oneOf, optional, string } from "./check";
import { HttpError, bad, hex, json, notFound, randomHex, readJson, sameString, sha256hex } from "./http";
import { TEXT_LIMIT, cut, hasMarker, parseJson, readBody, route } from "./route";
import { first, type Sql, type SqlRow } from "./sql";
import {
  PRIORITIES,
  type Delivery,
  type DeliveryOutcome,
  type DeliveryState,
  type DeliveryView,
  type Hook,
  type HookCreated,
  type InboxKind,
  type OwnerFrame,
  type Project,
} from "./types";

const BODY_LIMIT = 5 * 1024 * 1024;
const HOUR = 3_600_000;
const DAY = 24 * HOUR;
/** Deliveries stored in any hour, so a loop cannot use up the free plan. */
const HOURLY_LIMIT = 600;
const PAYLOAD_KEPT = 7 * DAY;
const OUTCOME_KEPT = 30 * DAY;
const PREVIOUS_SECRET_KEPT = DAY;
const SECRET_KEY = "github_secret";
/** The sources that are not hooks, so no hook may take their names. */
const FORGES: readonly string[] = ["github", "forgejo"];
const OUTCOMES = ["done", "skipped", "failed"] as const;
const VIEW = "id, source, event, repo, received, state, reason, task";

export interface HooksDeps {
  sql: Sql;
  origin: () => string;
  hubToken: string;
  projects: () => Project[];
  pushInbox(kind: InboxKind): void;
  toOwners(frame: OwnerFrame): void;
  kv: {
    get(key: string): string | null;
    set(key: string, value: string): void;
    delete(key: string): void;
  };
  now: () => number;
}

/** The GitHub secret as `kv` has it: sealed, not hashed, because verifying needs the text. */
interface StoredSecret {
  secret: string;
  previous?: { secret: string; until: number };
}

/** `receive` and `api` refuse with a thrown `HttpError`. */
export class Hooks {
  private sealing?: Promise<CryptoKey>;

  constructor(private readonly deps: HooksDeps) {
    const { sql } = deps;
    sql.exec("CREATE TABLE IF NOT EXISTS hooks (id TEXT PRIMARY KEY, config TEXT NOT NULL, token_hash TEXT NOT NULL)");
    sql.exec(
      `CREATE TABLE IF NOT EXISTS deliveries (
        id TEXT PRIMARY KEY, source TEXT NOT NULL, event TEXT NOT NULL, repo TEXT,
        received INTEGER NOT NULL, state TEXT NOT NULL, reason TEXT, task TEXT, payload TEXT)`,
    );
    sql.exec("CREATE INDEX IF NOT EXISTS deliveries_received ON deliveries (received, id)");
    sql.exec("CREATE INDEX IF NOT EXISTS deliveries_payload ON deliveries (received) WHERE payload IS NOT NULL");
  }

  /** `POST /hook/github` and `POST /hook/<id>`; `path` is the request's path. */
  async receive(request: Request, path: string): Promise<Response> {
    if (request.method !== "POST") throw new HttpError(405, "method_not_allowed", "a webhook is a POST");
    const source = path.replace(/^\/hook\//, "");
    return source === "github" ? this.github(request) : this.generic(request, source);
  }

  /** The `/api/hooks*`, `/api/deliveries*` and `/api/host/deliveries` routes; `null` for any other. */
  async api(request: Request, url: URL, who: "client" | "machine"): Promise<Response | null> {
    const { method } = request;
    const path = url.pathname;
    if (path === "/api/hooks/github/secret") return method === "POST" ? this.newSecret() : null;
    if (path === "/api/host/deliveries") {
      if (method !== "POST") return null;
      if (who !== "machine") throw new HttpError(403, "forbidden", "only a machine reports outcomes");
      return this.outcomes(request);
    }
    const match = /^\/api\/(hooks|deliveries)(?:\/([^/]+?)(\/replay)?)?$/.exec(path);
    if (!match) return null;
    if (who !== "client") throw new HttpError(403, "forbidden", "this needs a client session");
    const [, table, segment, replay] = match;
    if (table === "deliveries") {
      if (segment === undefined) return method === "GET" ? this.list(url) : null;
      return replay && method === "POST" ? this.replay(decodeURIComponent(segment)) : null;
    }
    if (replay) return null;
    if (segment === undefined) {
      if (method === "GET") return this.hooks();
      return method === "POST" ? this.create(request) : null;
    }
    if (method === "PUT") return this.update(request, segment);
    return method === "DELETE" ? this.remove(segment) : null;
  }

  prune(now: number): void {
    const { sql } = this.deps;
    sql.exec("UPDATE deliveries SET payload = NULL WHERE received < ? AND payload IS NOT NULL", now - PAYLOAD_KEPT);
    sql.exec("DELETE FROM deliveries WHERE received < ?", now - OUTCOME_KEPT);
  }

  private async github(request: Request): Promise<Response> {
    const { headers } = request;
    const unsigned = () => new HttpError(401, "unauthorized", "the signature does not match the webhook secret");
    const signature = signatureOf(headers);
    if (!signature) throw unsigned();
    const body = await bodyOf(request);
    if (!(await this.signed(body, signature))) throw unsigned();

    const name = forgeHeader(headers, "event");
    if (!name) throw bad("no event header");
    if (name === "ping") return json({ state: "pong" });
    const id = forgeHeader(headers, "delivery");
    if (!id) throw bad("no delivery header");

    let text: string | null = new TextDecoder().decode(body);
    if (headers.get("content-type")?.startsWith("application/x-www-form-urlencoded")) {
      text = new URLSearchParams(text).get("payload");
    }
    const parsed = text === null ? null : parseJson(text);
    if (!parsed) throw bad("the body is not a JSON payload");

    const routed = route(name, parsed.value, this.deps.projects());
    if (!routed) return json({ state: "ignored" }, 202);
    // Forgejo and Gitea send GitHub's headers too, but GitHub never sends theirs.
    const source = headers.has("x-forgejo-event") || headers.has("x-gitea-event") ? "forgejo" : "github";
    return this.accept({ id, source, ...routed });
  }

  private async generic(request: Request, id: string): Promise<Response> {
    const row = first(this.deps.sql, "SELECT config, token_hash FROM hooks WHERE id = ?", id);
    const hook = row && (JSON.parse(row.config as string) as Hook);
    if (!row || !hook || hook.disabled) throw notFound("no such hook");
    const token =
      /^Bearer\s+(.+)$/i.exec(request.headers.get("authorization") ?? "")?.[1] ??
      new URL(request.url).searchParams.get("token");
    if (!token || !sameString(await sha256hex(token), row.token_hash as string)) {
      throw new HttpError(401, "unauthorized", "the token does not match the hook");
    }
    const body = await bodyOf(request);
    const text = new TextDecoder().decode(body);
    if (hasMarker(text)) return json({ state: "ignored" }, 202);

    // Ids are the sender's own, so two hooks may well use the same one.
    const key =
      request.headers.get("x-delivery-id") ??
      request.headers.get("idempotency-key") ??
      `${await sha256hex(body)}:${Math.floor(this.deps.now() / 60_000)}`;
    const parsed = body.byteLength > TEXT_LIMIT ? null : parseJson(text);
    return this.accept({
      id: `${hook.id}:${key}`,
      source: hook.id,
      event: "",
      repo: null,
      hook,
      payload: parsed ? parsed.value : { text: cut(text) },
    });
  }

  /** Stores a delivery once and hands it to the primary. No await, so nothing comes between the checks and the write. */
  private accept(accepted: Omit<Delivery, "received">): Response {
    const { sql } = this.deps;
    if (first(sql, "SELECT 1 AS known FROM deliveries WHERE id = ?", accepted.id)) {
      return json({ state: "duplicate" }, 202);
    }
    const now = this.deps.now();
    const delivery: Delivery = { ...accepted, received: iso(now) };
    const hour = first(sql, "SELECT COUNT(*) AS stored, MIN(received) AS oldest FROM deliveries WHERE received > ?", now - HOUR)!;
    if ((hour.stored as number) >= HOURLY_LIMIT) {
      const retry_after = Math.ceil(((hour.oldest as number) + HOUR - now) / 1000);
      throw new HttpError(429, "rate_limited", `more than ${HOURLY_LIMIT} deliveries in an hour`, { retry_after });
    }
    sql.exec(
      "INSERT OR IGNORE INTO deliveries (id, source, event, repo, received, state, payload) VALUES (?, ?, ?, ?, ?, 'queued', ?)",
      delivery.id,
      delivery.source,
      delivery.event,
      delivery.repo,
      now,
      JSON.stringify(delivery.payload),
    );
    const { payload: _, hook: __, ...summary } = delivery;
    this.deps.pushInbox({ type: "delivery", data: delivery });
    this.deps.toOwners({ type: "delivery", data: { ...summary, state: "queued", reason: null, task: null } });
    return json({ state: "queued" }, 202);
  }

  private list(url: URL): Response {
    const limit = Math.min(Math.max(Math.trunc(Number(url.searchParams.get("limit"))) || 50, 1), 200);
    const before = url.searchParams.get("before");
    const order = "ORDER BY received DESC, id DESC LIMIT ?";
    const rows = before
      ? this.deps.sql.exec(
          `SELECT ${VIEW} FROM deliveries WHERE (received, id) < (SELECT received, id FROM deliveries WHERE id = ?) ${order}`,
          before,
          limit,
        )
      : this.deps.sql.exec(`SELECT ${VIEW} FROM deliveries ${order}`, limit);
    return json({ deliveries: rows.toArray().map(view) });
  }

  private replay(id: string): Response {
    const { sql } = this.deps;
    const row = first(sql, `SELECT ${VIEW}, payload FROM deliveries WHERE id = ?`, id);
    if (!row) throw notFound("no such delivery");
    if (row.state === "queued") throw new HttpError(409, "conflict", "the delivery is still queued");
    if (row.payload === null) throw new HttpError(410, "gone", "its payload is no longer kept");
    const queued: DeliveryView = { ...view(row), state: "queued", reason: null, task: null };
    const { source, event, repo, received } = queued;
    let hook: Hook | undefined;
    if (!FORGES.includes(source)) {
      const config = first(sql, "SELECT config FROM hooks WHERE id = ?", source)?.config;
      if (config === undefined) throw new HttpError(410, "gone", "its hook was deleted");
      hook = JSON.parse(config as string) as Hook;
    }
    sql.exec("UPDATE deliveries SET state = 'queued', reason = NULL, task = NULL WHERE id = ?", id);
    const payload: unknown = JSON.parse(row.payload as string);
    this.deps.pushInbox({ type: "delivery", data: { id, source, event, repo, received, hook, payload } });
    this.deps.toOwners({ type: "delivery", data: queued });
    return json(queued);
  }

  private async outcomes(request: Request): Promise<Response> {
    const { outcomes } = object(await readJson(request), "the body");
    if (!Array.isArray(outcomes)) throw bad("outcomes[] is needed");
    // All are read before the first is applied, so a refused one changes nothing.
    const read = outcomes.map((item): DeliveryOutcome => {
      const from = object(item, "an outcome");
      return {
        id: string(from.id, "id"),
        state: oneOf(from.state, OUTCOMES, "state"),
        reason: optional(from.reason, "reason"),
        task: optional(from.task, "task"),
      };
    });
    for (const { id, state, reason, task } of read) {
      const row = first(
        this.deps.sql,
        `UPDATE deliveries SET state = ?, reason = ?, task = ? WHERE id = ? RETURNING ${VIEW}`,
        state,
        reason,
        task,
        id,
      );
      if (row) this.deps.toOwners({ type: "delivery", data: view(row) });
    }
    return json({});
  }

  private hooks(): Response {
    const hooks = this.deps.sql
      .exec("SELECT config FROM hooks ORDER BY id")
      .toArray()
      .map((row) => JSON.parse(row.config as string) as Hook);
    const configured = this.deps.kv.get(SECRET_KEY) !== null;
    return json({ hooks, github: { url: this.url("github"), configured } });
  }

  private async create(request: Request): Promise<Response> {
    const hook = readHook(await readJson(request));
    const token = randomHex(32);
    const added = first(
      this.deps.sql,
      "INSERT OR IGNORE INTO hooks (id, config, token_hash) VALUES (?, ?, ?) RETURNING id",
      hook.id,
      JSON.stringify(hook),
      await sha256hex(token),
    );
    if (!added) throw new HttpError(409, "conflict", `there is already a hook ${hook.id}`);
    const created: HookCreated = { hook, url: this.url(hook.id), token };
    return json(created);
  }

  private async update(request: Request, id: string): Promise<Response> {
    const hook = readHook(await readJson(request));
    if (hook.id !== id) throw bad("a hook's id never changes");
    const changed = first(this.deps.sql, "UPDATE hooks SET config = ? WHERE id = ? RETURNING id", JSON.stringify(hook), id);
    if (!changed) throw notFound("no such hook");
    return json(hook);
  }

  private remove(id: string): Response {
    if (!first(this.deps.sql, "DELETE FROM hooks WHERE id = ? RETURNING id", id)) throw notFound("no such hook");
    return json({});
  }

  private url(source: string): string {
    return `${this.deps.origin()}/hook/${source}`;
  }

  private async newSecret(): Promise<Response> {
    const secret = randomHex(32);
    const sealed = await this.seal(secret);
    const old = this.storedSecret();
    const next: StoredSecret = { secret: sealed };
    if (old) next.previous = { secret: old.secret, until: this.deps.now() + PREVIOUS_SECRET_KEPT };
    this.deps.kv.set(SECRET_KEY, JSON.stringify(next));
    return json({ url: this.url("github"), secret });
  }

  private storedSecret(): StoredSecret | null {
    const stored = this.deps.kv.get(SECRET_KEY);
    return stored === null ? null : (JSON.parse(stored) as StoredSecret);
  }

  private async signed(body: Uint8Array, signature: Uint8Array): Promise<boolean> {
    const stored = this.storedSecret();
    if (!stored) return false;
    const valid = [stored.secret];
    if (stored.previous && this.deps.now() < stored.previous.until) valid.push(stored.previous.secret);
    for (const sealed of valid) {
      const secret = utf8(await this.unseal(sealed));
      const key = await crypto.subtle.importKey("raw", secret, { name: "HMAC", hash: "SHA-256" }, false, ["verify"]);
      // `verify` compares in constant time.
      if (await crypto.subtle.verify("HMAC", key, signature, body)) return true;
    }
    return false;
  }

  private sealingKey(): Promise<CryptoKey> {
    return (this.sealing ??= (async () => {
      const token = await crypto.subtle.importKey("raw", utf8(this.deps.hubToken), "HKDF", false, ["deriveKey"]);
      return crypto.subtle.deriveKey(
        { name: "HKDF", hash: "SHA-256", salt: new Uint8Array(), info: utf8("niuma github webhook secret") },
        token,
        { name: "AES-GCM", length: 256 },
        false,
        ["encrypt", "decrypt"],
      );
    })());
  }

  private async seal(text: string): Promise<string> {
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const sealed = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, await this.sealingKey(), utf8(text));
    return hex(iv) + hex(sealed);
  }

  private async unseal(sealed: string): Promise<string> {
    const bytes = fromHex(sealed);
    const text = await crypto.subtle.decrypt(
      { name: "AES-GCM", iv: bytes.subarray(0, 12) },
      await this.sealingKey(),
      bytes.subarray(12),
    );
    return new TextDecoder().decode(text);
  }
}

async function bodyOf(request: Request): Promise<Uint8Array> {
  const body = await readBody(request, BODY_LIMIT);
  if (!body) throw new HttpError(413, "too_large", "a webhook body is at most 5 MB");
  return body;
}

/** GitHub and Forgejo send `sha256=<hex>`; Forgejo and Gitea also the bare hex. */
function signatureOf(headers: Headers): Uint8Array | null {
  const prefixed = headers.get("x-hub-signature-256");
  const digits =
    prefixed === null
      ? (headers.get("x-forgejo-signature") ?? headers.get("x-gitea-signature"))
      : prefixed.startsWith("sha256=")
        ? prefixed.slice("sha256=".length)
        : null;
  return digits && /^[0-9a-f]{64}$/i.test(digits) ? fromHex(digits) : null;
}

function forgeHeader(headers: Headers, what: "event" | "delivery"): string | null {
  return headers.get(`x-github-${what}`) ?? headers.get(`x-forgejo-${what}`) ?? headers.get(`x-gitea-${what}`);
}

function readHook(value: unknown): Hook {
  const from = object(value, "a hook");
  const id = string(from.id, "id");
  if (!/^[a-z0-9-]+$/.test(id) || FORGES.includes(id)) {
    throw bad("a hook id is a-z, 0-9 and -, and not github or forgejo");
  }
  return {
    id,
    name: string(from.name, "name"),
    project: optional(from.project, "project"),
    member: optional(from.member, "member"),
    priority: oneOf(from.priority, PRIORITIES, "priority", "normal"),
    instructions: string(from.instructions, "instructions"),
    disabled: flag(from.disabled, "disabled"),
  };
}

function view(row: SqlRow): DeliveryView {
  return {
    id: row.id as string,
    source: row.source as string,
    event: row.event as string,
    repo: row.repo as string | null,
    received: iso(row.received as number),
    state: row.state as DeliveryState,
    reason: row.reason as string | null,
    task: row.task as string | null,
  };
}

function iso(ms: number): string {
  return new Date(ms).toISOString();
}

function utf8(text: string): Uint8Array {
  return new TextEncoder().encode(text);
}

function fromHex(digits: string): Uint8Array {
  const bytes = new Uint8Array(digits.length / 2);
  for (let i = 0; i < bytes.length; i++) bytes[i] = Number.parseInt(digits.slice(2 * i, 2 * i + 2), 16);
  return bytes;
}
