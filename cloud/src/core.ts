// The hub: every route and socket of the one Durable Object, with what it needs of Cloudflare passed in, so tests run it
// over bun:sqlite.
import {
  emails,
  endSession,
  initAuth,
  loginCode,
  newSession,
  pruneSessions,
  sessionId,
  startLogin,
  verifyLogin,
  type Auth,
  type Mailer,
} from "./auth";
import { latestOnly, Meter } from "./budget";
import { filled, hostCommand, hubEvent, isObject, look, newMessage, object, op, optional } from "./check";
import { eventByClient, feed, hasEvent, initFeed, insertEvent, pruneFeed, refProject } from "./feed";
import {
  applyCommit,
  changesSince,
  initFiles,
  listFiles,
  MAX_FILE,
  parseCommit,
  pruneHistory,
  READABLE,
  readFile,
  validPath,
  versionOf,
  type Applied,
  type Change,
} from "./files";
import { addGuest, initGuests, listGuests, pruneGuests, removeGuest, settleRequest } from "./guests";
import { Hooks } from "./hooks";
import { bad, errorResponse, HttpError, json, notFound, readJson, sameString } from "./http";
import { Mcp } from "./mcp";
import { hasMedia, initMedia, pruneMedia, serveMedia, storeMedia } from "./media";
import { loadProjects, parseProject, projectPath } from "./projects";
import { initSecrets, putSecret, secretNames, secretValues } from "./secrets";
import { first, type Kv, type Sql } from "./sql";
import { hasOpenTask, indexTasks, initTasks, queryTasks, taskDetail } from "./tasks";
import {
  TASK_STATES,
  type HostFrame,
  type HubEvent,
  type InboxKind,
  type Language,
  type OwnerFrame,
  type Project,
  type Status,
  type TaskState,
  type TaskView,
} from "./types";

/** The part of a hibernating WebSocket the hub uses. */
export interface Peer {
  send(data: string): void;
  serializeAttachment(value: unknown): void;
  deserializeAttachment(): unknown;
}

export type SocketTag = "owner" | "host";

/** Tasks one owner socket watches at most: they are kept with the socket, which has little room. */
const MAX_WATCHED = 32;

/** The tasks an owner socket watches, or which machine a host socket is. */
export interface Attachment {
  watch?: string[];
  host?: string | null;
}

export interface Runtime {
  sql: Sql;
  /** All or nothing. */
  transaction<T>(work: () => T): T;
  sockets(tag: SocketTag): Peer[];
  now(): number;
  later(ms: number, work: () => void): void;
  /** None when no mail sender is set up. */
  mail: Mailer | null;
  /** `HUB_TOKEN`: the machines' credential and the root of the sealing keys. */
  token: string;
  /** `HUB_OWNER_EMAIL`, comma separated. */
  ownerEmail: string;
}

type Who = { role: "machine" } | { role: "client"; session: string };

interface Call {
  request: Request;
  url: URL;
  who: Who;
  /** The last segment of the path, for a `/*` route. */
  id: string;
}

type Route = [Who["role"] | "both", (call: Call) => Response | Promise<Response>];

/** A file write debounces the nudge to the machines to this. */
const NUDGE_EVERY = 1000;
/** Without a socket or a request for this long the primary is offline. */
const PRIMARY_TIMEOUT = 8 * 60_000;
const OFFLINE_NOTICE_EVERY = 10 * 60_000;
/** Heartbeat-like state is saved at most this often. */
const HOT_EVERY = 5 * 60_000;
const INBOX_PAGE = 50;
const EVENT_BATCH = 200;
/** A machine that has not answered a look or a command by then does not, as one older than them. */
const LOOK_TIMEOUT = 20_000;
const HOST_HEADER = "x-niuma-host";

const EMPTY_STATUS: Status = {
  tasks: [],
  decisions: [],
  hosts: [],
  members: [],
  runtimes: [],
  rest: { resting: false, until: null, manual: false },
  project_rest: {},
};

/** The `kv` table, read once per key and object lifetime. */
class Store implements Kv {
  private readonly cache = new Map<string, string | null>();

  constructor(private readonly sql: Sql) {
    sql.exec("CREATE TABLE IF NOT EXISTS kv (k TEXT PRIMARY KEY, v TEXT NOT NULL)");
  }

  get(key: string): string | null {
    let value = this.cache.get(key);
    if (value === undefined) {
      value = (first(this.sql, "SELECT v FROM kv WHERE k = ?", key)?.v as string | undefined) ?? null;
      this.cache.set(key, value);
    }
    return value;
  }

  set(key: string, value: string) {
    if (this.get(key) === value) return;
    this.cache.set(key, value);
    this.save(key);
  }

  /** Holds a value in memory only, until `save`. */
  remember(key: string, value: string) {
    this.cache.set(key, value);
  }

  save(key: string) {
    this.sql.exec("INSERT OR REPLACE INTO kv (k, v) VALUES (?, ?)", key, this.cache.get(key) ?? "");
  }

  delete(key: string) {
    if (this.get(key) === null) return;
    this.cache.set(key, null);
    this.sql.exec("DELETE FROM kv WHERE k = ?", key);
  }
}

export class Core {
  readonly meter: Meter;
  private readonly sql: Sql;
  private readonly kv: Store;
  private readonly auth: Auth;
  private readonly hooks: Hooks;
  private readonly mcp: Mcp;
  private projectCache: Project[] | null = null;
  private nudgedAt = 0;
  private pendingNudge: { from: string | null } | null = null;
  private primarySavedAt = 0;
  private statusSavedAt = 0;
  private statusShape = "";
  /** The looks and commands a machine has not answered yet. */
  private readonly looks = new Map<string, (answer: Response) => void>();

  constructor(private readonly runtime: Runtime) {
    this.meter = new Meter(runtime.sql, () => runtime.now());
    const sql = (this.sql = this.meter.sql);
    this.kv = new Store(sql);
    initAuth(sql);
    initFeed(sql);
    initFiles(sql);
    initTasks(sql);
    initSecrets(sql);
    initMedia(sql);
    initGuests(sql);
    sql.exec("CREATE TABLE IF NOT EXISTS inbox (seq INTEGER PRIMARY KEY AUTOINCREMENT, json TEXT NOT NULL)");
    this.auth = {
      sql,
      kv: this.kv,
      now: () => runtime.now(),
      owners: emails(runtime.ownerEmail),
      mail: runtime.mail,
      language: () => this.language(),
    };
    this.hooks = new Hooks({
      sql,
      origin: () => this.kv.get("origin") ?? "",
      hubToken: runtime.token,
      projects: () => this.projects(),
      pushInbox: (kind) => this.toInbox(kind),
      toOwners: (frame) => this.toOwners(frame),
      kv: {
        get: (key) => this.kv.get(`hooks:${key}`),
        set: (key, value) => this.kv.set(`hooks:${key}`, value),
        delete: (key) => this.kv.delete(`hooks:${key}`),
      },
      now: () => runtime.now(),
    });
    this.mcp = new Mcp({
      sql,
      now: () => runtime.now(),
      later: (ms, work) => runtime.later(ms, work),
      level: () => this.meter.level(),
      status: () => this.status(),
      live: () => this.live(),
      ask: (host, frame) => this.ask(host, frame),
      takesGuests: () => this.kv.get("takes_guests") === "1",
      primaryOnline: () => this.primaryOnline(),
      send: (request) => this.toInbox({ type: "guest", data: request }),
    });
  }

  async fetch(request: Request): Promise<Response> {
    try {
      return await this.route(request);
    } catch (error) {
      return this.failure(error);
    } finally {
      this.meter.settle(1);
    }
  }

  /** Who may open the socket the request asks for, or the refusal. */
  async upgrade(request: Request): Promise<{ tag: SocketTag; attachment: Attachment } | Response> {
    try {
      const url = new URL(request.url);
      const tag = url.pathname === "/api/host/stream" ? "host" : "owner";
      const who = await this.who(request, url, true);
      if (!who) throw new HttpError(401, "unauthorized", "sign in first");
      if (who.role !== (tag === "host" ? "machine" : "client"))
        throw new HttpError(403, "forbidden", "this socket is not for you");
      if (request.headers.get("upgrade")?.toLowerCase() !== "websocket")
        throw new HttpError(426, "upgrade_required", "a WebSocket is needed");
      return { tag, attachment: tag === "host" ? { host: request.headers.get(HOST_HEADER) } : { watch: [] } };
    } catch (error) {
      return this.failure(error);
    } finally {
      this.meter.settle(1);
    }
  }

  opened(peer: Peer, tag: SocketTag, attachment: Attachment) {
    peer.serializeAttachment(attachment);
    if (tag !== "host") return;
    // A machine that connects learns the watched tasks, and of anything that waited for it.
    if (!this.syncWatch()) {
      const tasks = JSON.parse(this.kv.get("watch") ?? "[]") as string[];
      if (tasks.length) this.send(peer, { type: "watch", tasks });
    }
    if (first(this.sql, "SELECT seq FROM inbox ORDER BY seq LIMIT 1")) this.send(peer, { type: "inbox" });
    this.meter.settle(0);
  }

  message(peer: Peer, tag: SocketTag, data: string) {
    // Incoming frames are billed as a twentieth of a request.
    try {
      if (data === "ping") return peer.send("pong");
      const frame: unknown = JSON.parse(data);
      if (!isObject(frame)) return;
      if (tag === "owner") {
        if (frame.type !== "watch" || !Array.isArray(frame.tasks)) return;
        const watch = frame.tasks.filter((task) => typeof task === "string").slice(0, MAX_WATCHED);
        peer.serializeAttachment({ watch } satisfies Attachment);
        this.syncWatch();
        return;
      }
      const { task, host, reset, entries } = frame;
      if (typeof task !== "string" || typeof host !== "string" || !Array.isArray(entries)) return;
      // Relayed to who watches the task, never stored.
      const live = JSON.stringify({ type: "live", data: { task, host, reset: reset === true, entries } });
      for (const owner of this.runtime.sockets("owner"))
        if (attached(owner).watch?.includes(task)) this.sendText(owner, live);
    } catch (error) {
      console.error(`socket frame: ${error}`);
    } finally {
      this.meter.settle(1 / 20);
    }
  }

  closed(peer: Peer, tag: SocketTag) {
    if (tag !== "owner") return;
    // The runtime may still list a closing socket, so it first stops watching.
    peer.serializeAttachment({ watch: [] } satisfies Attachment);
    this.syncWatch();
    this.meter.settle(0);
  }

  /** Once a day. */
  alarm() {
    const now = this.runtime.now();
    pruneFeed(this.sql);
    pruneHistory(this.sql, now);
    pruneSessions(this.sql, now);
    pruneMedia(this.sql, now);
    pruneGuests(this.sql, now);
    this.hooks.prune(now);
    this.meter.settle(1);
  }

  private failure(error: unknown): Response {
    if (error instanceof HttpError) return errorResponse(error);
    console.error(error);
    return json({ error: "internal", message: "the hub failed; see the Worker's log" }, 500);
  }

  private async route(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const path = url.pathname;
    this.kv.set("origin", url.origin);
    if (path.startsWith("/hook/")) return this.hooks.receive(request, path);
    if (path === "/mcp") return this.mcp.handle(request);
    const endpoint = `${request.method} ${path}`;
    if (endpoint === "POST /api/auth/start") return json(await startLogin(this.auth, await readJson(request)));
    if (endpoint === "POST /api/auth/verify") return json(await verifyLogin(this.auth, await readJson(request)));

    const who = await this.who(request, url, path === "/api/media" || path.startsWith("/media/"));
    if (!who) throw new HttpError(401, "unauthorized", "sign in first");
    if (path.startsWith("/api/hooks") || path.startsWith("/api/deliveries") || path === "/api/host/deliveries") {
      const response = await this.hooks.api(request, url, who.role);
      if (response) return response;
      throw notFound();
    }
    const slash = path.lastIndexOf("/") + 1;
    let route = this.routes[endpoint];
    let id = "";
    if (!route) {
      route = this.routes[`${request.method} ${path.slice(0, slash)}*`];
      id = path.slice(slash);
    }
    if (!route) throw notFound();
    const [role, handler] = route;
    if (role !== "both" && role !== who.role) throw new HttpError(403, "forbidden", `this is for a ${role}`);
    return handler({ request, url, who, id });
  }

  private async who(request: Request, url: URL, query: boolean): Promise<Who | null> {
    const header = request.headers.get("authorization") ?? "";
    const token = header.startsWith("Bearer ")
      ? header.slice(7).trim()
      : query
        ? (url.searchParams.get("token") ?? "")
        : "";
    if (!token) return null;
    if (sameString(token, this.runtime.token)) return { role: "machine" };
    const session = await sessionId(this.auth, token);
    return session ? { role: "client", session } : null;
  }

  private readonly routes: Record<string, Route> = {
    "POST /api/auth/logout": [
      "client",
      ({ who }) => {
        if (who.role === "client") endSession(this.sql, who.session);
        return json({});
      },
    ],
    "POST /api/host/session": [
      "machine",
      async ({ request }) => {
        const { label } = object(await readJson(request), "the body");
        return json(await newSession(this.auth, filled(label, "label")));
      },
    ],
    "POST /api/host/login-code": ["machine", async () => json(await loginCode(this.auth))],
    "POST /api/host/join": [
      "client",
      async ({ request }) => {
        const { host } = object(await readJson(request), "the body");
        const name = filled(host, "host").slice(0, 60);
        // The owner sees every machine that gets the machine token.
        this.post(
          this.systemEvent(this.language() === "zh" ? `机器 ${name} 加入了团队。` : `The machine ${name} joined the team.`),
        );
        return json({ token: this.runtime.token });
      },
    ],
    "GET /api/feed": [
      "client",
      ({ url }) =>
        json({
          events: feed(
            this.sql,
            url.searchParams.get("before"),
            Number(url.searchParams.get("limit")),
            url.searchParams.get("project"),
          ),
        }),
    ],
    "POST /api/messages": ["client", ({ request }) => this.ownerMessage(request)],
    "POST /api/act": [
      "client",
      async ({ request }) => {
        this.toInbox({ type: "op", data: op(await readJson(request)) });
        return json({ queued: true, host_online: this.primaryOnline() });
      },
    ],
    "GET /api/status": ["client", () => json(this.status() ?? EMPTY_STATUS)],
    "GET /api/tasks": ["client", ({ url }) => this.listTasks(url)],
    "GET /api/tasks/*": [
      "client",
      ({ id }) => {
        const detail = taskDetail(this.sql, id);
        if (!detail) throw notFound("no such task");
        const live = this.live();
        return json({ ...live(detail), children: detail.children.map(live) });
      },
    ],
    "POST /api/look": ["client", ({ request }) => this.look(request)],
    "POST /api/hosts/command": ["client", ({ request }) => this.command(request)],
    "POST /api/host/looks/*": [
      "machine",
      async ({ request, id }) => {
        const seen = await request.text();
        // Nobody waits for one that came too late.
        this.looks.get(id)?.(new Response(seen, { headers: { "content-type": "application/json" } }));
        return json({});
      },
    ],
    "GET /api/settings": [
      "client",
      () => {
        const text = readFile(this.sql, "settings.json");
        if (text === null) return json({});
        try {
          return json(JSON.parse(text));
        } catch {
          throw new HttpError(500, "bad_settings", "settings.json is not JSON");
        }
      },
    ],
    "PUT /api/settings": [
      "client",
      async ({ request }) => {
        const settings = object(await readJson(request), "the settings");
        const text = `${JSON.stringify(settings, null, 2)}\n`;
        if (text !== readFile(this.sql, "settings.json")) this.write("settings.json", text, "settings from the app");
        return json(settings);
      },
    ],
    "GET /api/projects": ["client", () => json({ projects: this.projects() })],
    "PUT /api/projects/*": ["client", ({ request, id }) => this.putProject(request, id)],
    "DELETE /api/projects/*": [
      "client",
      ({ id }) => {
        const path = projectPath(id);
        if (!versionOf(this.sql, path)) throw notFound("no such project");
        if (hasOpenTask(this.sql, id)) throw new HttpError(409, "open_tasks", "the project still has open tasks");
        this.write(path, null, `delete project ${id}`);
        return json({});
      },
    ],
    "GET /api/files": [
      "client",
      ({ url }) => {
        const prefix = url.searchParams.get("prefix") ?? "";
        const folders = prefix ? [readable(prefix.endsWith("/") ? prefix : `${prefix}/`)] : READABLE;
        return json({ files: folders.flatMap((folder) => listFiles(this.sql, folder)) });
      },
    ],
    "GET /api/files/read": [
      "client",
      ({ url }) => {
        const content = readFile(this.sql, readable(url.searchParams.get("path") ?? ""));
        if (content === null) throw notFound("no such file");
        return json({ content });
      },
    ],
    "POST /api/media": ["both", ({ request, url }) => storeMedia(this.sql, request, url, this.runtime.now())],
    "GET /media/*": ["both", ({ request, id }) => serveMedia(this.sql, request, id)],
    "HEAD /media/*": ["both", ({ request, id }) => serveMedia(this.sql, request, id)],
    "GET /api/guests": ["client", () => json({ guests: listGuests(this.sql) })],
    "POST /api/guests": [
      "client",
      async ({ request }) => json(await addGuest(this.sql, await readJson(request), this.runtime.now())),
    ],
    "DELETE /api/guests/*": [
      "client",
      ({ id }) => {
        removeGuest(this.sql, id);
        return json({});
      },
    ],
    "GET /api/secrets": ["client", () => json({ names: secretNames(this.sql) })],
    "PUT /api/secrets": [
      "client",
      async ({ request }) => {
        await putSecret(this.sql, this.runtime.token, await readJson(request), this.runtime.now());
        return json({});
      },
    ],
    "GET /api/host/secrets": [
      "machine",
      async () => json({ secrets: await secretValues(this.sql, this.runtime.token) }),
    ],
    "GET /api/host/inbox": ["machine", ({ request, url }) => this.inbox(request, url)],
    "POST /api/host/events": ["machine", ({ request }) => this.hostEvents(request)],
    "PUT /api/host/state": ["machine", ({ request }) => this.hostState(request)],
    "GET /api/files/changes": [
      "machine",
      ({ url }) => json(changesSince(this.sql, Math.max(0, Number(url.searchParams.get("since")) || 0))),
    ],
    "POST /api/files/commit": ["machine", ({ request }) => this.hostCommit(request)],
  };

  // Files

  /** Applies a commit, its index included, and tells who needs to know. `from` is the machine that wrote it. */
  private commit(changes: Change[], by: string, msg: string, from: string | null): Applied {
    const now = this.runtime.now();
    const result = this.runtime.transaction(() => {
      const applied = applyCommit(this.sql, changes, by, msg, now);
      if ("written" in applied) indexTasks(this.sql, applied.written, now);
      return applied;
    });
    if ("written" in result && result.written.length) {
      if (result.written.some(({ path }) => path.startsWith("projects/"))) this.projectCache = null;
      if (result.written.some(({ path }) => path === "settings.json")) this.toOwners({ type: "settings_changed" });
      this.filesChanged(from);
    }
    return result;
  }

  /** A write of the app's own, over whatever version there is. */
  private write(path: string, text: string | null, msg: string) {
    const content = text === null ? null : new TextEncoder().encode(text);
    if (content && content.length > MAX_FILE) throw new HttpError(413, "file_too_large", `${path} is too large`);
    // Read and applied without an await between, so the base cannot be stale.
    this.commit([{ path, base: versionOf(this.sql, path), content, hash: null }], "owner", msg, null);
  }

  private async hostCommit(request: Request): Promise<Response> {
    const { msg, changes } = await parseCommit(await readJson(request));
    // Over budget, heartbeats and journals wait; a machine sends their latest state again.
    if (this.meter.level() === "shed" && changes.every((change) => latestOnly(change.path)))
      throw new HttpError(429, "over_budget", "over the daily budget", { retry_after: 600 });
    const host = request.headers.get(HOST_HEADER);
    const result = this.commit(changes, host ?? "machine", msg, host);
    if ("conflicts" in result)
      return json({ error: "conflict", message: "another write came first", conflicts: result.conflicts }, 409);
    return json({ rev: result.rev, files: result.files });
  }

  /** Nudges the other machines, at most once a second. */
  private filesChanged(from: string | null) {
    if (this.pendingNudge) {
      if (this.pendingNudge.from !== from) this.pendingNudge.from = null;
      return;
    }
    const wait = this.nudgedAt + NUDGE_EVERY - this.runtime.now();
    if (wait <= 0) return this.nudge(from);
    const pending = (this.pendingNudge = { from });
    this.runtime.later(wait, () => {
      this.pendingNudge = null;
      this.nudge(pending.from);
    });
  }

  private nudge(from: string | null) {
    this.nudgedAt = this.runtime.now();
    for (const host of this.runtime.sockets("host"))
      if (from === null || attached(host).host !== from) this.send(host, { type: "files" });
  }

  private projects(): Project[] {
    return (this.projectCache ??= loadProjects(this.sql, this.runtime.now()));
  }

  private async putProject(request: Request, slug: string): Promise<Response> {
    const body = object(await readJson(request), "the project");
    const projects = this.projects();
    const created = body.created ?? projects.find((project) => project.slug === slug)?.created;
    const project = parseProject({ ...body, created }, slug, this.runtime.now());
    for (const other of projects) {
      if (other.slug === slug) continue;
      const repo = other.repos.find((repo) => project.repos.includes(repo));
      if (repo)
        throw new HttpError(409, "repo_taken", `${repo} already belongs to project ${other.name} (${other.slug})`, {
          project: other.slug,
        });
    }
    this.write(projectPath(slug), `${JSON.stringify(project, null, 2)}\n`, `project ${slug} from the app`);
    return json(project);
  }

  private language(): Language {
    try {
      const settings: unknown = JSON.parse(readFile(this.sql, "settings.json") ?? "{}");
      return isObject(settings) && isObject(settings.owner) && settings.owner.language === "en" ? "en" : "zh";
    } catch {
      return "zh";
    }
  }

  // Tasks and status

  private status(): Status | null {
    const text = this.kv.get("status");
    return text === null ? null : (JSON.parse(text) as Status);
  }

  /** Adds what only the running team knows, from its last status: why a task waits and what it does now. */
  private live(): <T extends TaskView>(task: T) => T {
    const tasks = new Map((this.status()?.tasks ?? []).map((task) => [task.id, task]));
    return (task) => {
      const now = tasks.get(task.id);
      return now ? { ...task, hold: now.hold, activity: now.activity } : task;
    };
  }

  private listTasks(url: URL): Response {
    const params = url.searchParams;
    const state = params.get("state") || null;
    if (state !== null && !TASK_STATES.includes(state as TaskState)) throw bad(`unknown state ${state}`);
    const page = queryTasks(this.sql, {
      project: params.get("project"),
      state: state as TaskState | null,
      text: params.get("q") ?? "",
      before: params.get("before") || null,
      limit: Math.min(Math.max(Math.trunc(Number(params.get("limit"))) || 50, 1), 200),
    });
    return json({ tasks: page.tasks.map(this.live()), next: page.next });
  }

  // Feed and inbox

  private systemEvent(text: string): HubEvent {
    return {
      id: crypto.randomUUID(),
      ts: new Date(this.runtime.now()).toISOString(),
      from: "hub",
      kind: "system",
      text,
    };
  }

  private post(event: HubEvent) {
    insertEvent(this.sql, event);
    this.toOwners({ type: "event", data: event });
  }

  private async ownerMessage(request: Request): Promise<Response> {
    const message = newMessage(await readJson(request));
    // No await from here on, so a retry cannot slip in between the check and the write.
    if (message.client_id !== null) {
      const posted = eventByClient(this.sql, message.client_id);
      if (posted) return json(posted);
    }
    if (message.attachments.some((path) => !hasMedia(this.sql, path))) throw bad("an attachment does not exist");
    const event: HubEvent = { ...this.systemEvent(message.text), from: "owner", kind: "owner" };
    if (message.client_id !== null) event.client_id = message.client_id;
    if (message.reply_to !== null) event.ref = message.reply_to;
    // A reply is part of its task's project, whatever the app shows now.
    const project =
      (message.reply_to === null ? undefined : refProject(this.sql, message.reply_to)) ?? message.project;
    if (project) event.project = project;
    if (message.thread && message.reply_to !== null) event.thread = true;
    if (message.attachments.length) event.attachments = message.attachments;
    this.post(event);
    this.toInbox({ type: "message", data: event });
    if (!this.primaryOnline()) this.offlineNotice(event);
    return json(event);
  }

  private offlineNotice(message: HubEvent) {
    const now = this.runtime.now();
    if (now - Number(this.kv.get("offline_notice") ?? 0) < OFFLINE_NOTICE_EVERY) return;
    this.kv.set("offline_notice", String(now));
    const notice = this.systemEvent(
      this.language() === "zh"
        ? "收到。主机现在不在线，上线后会马上处理。"
        : "Got it. The primary machine is offline; this will be handled as soon as it is back.",
    );
    if (message.ref) notice.ref = message.ref;
    if (message.project) notice.project = message.project;
    if (message.thread) notice.thread = true;
    this.post(notice);
  }

  private toInbox(kind: InboxKind) {
    this.sql.exec("INSERT INTO inbox (json) VALUES (?)", JSON.stringify(kind));
    const hosts = this.runtime.sockets("host");
    const primary = this.kv.get("primary");
    const named = hosts.filter((host) => attached(host).host === primary);
    for (const host of named.length ? named : hosts) this.send(host, { type: "inbox" });
  }

  private primaryOnline(): boolean {
    const primary = this.kv.get("primary");
    const connected = this.runtime.sockets("host").some((socket) => {
      const { host } = attached(socket);
      return !primary || !host || host === primary;
    });
    return connected || this.runtime.now() - Number(this.kv.get("primary_seen") ?? 0) < PRIMARY_TIMEOUT;
  }

  private seePrimary(name: string | null) {
    if (name) this.kv.set("primary", name);
    const now = this.runtime.now();
    this.kv.remember("primary_seen", String(now));
    if (now - this.primarySavedAt < HOT_EVERY) return;
    this.primarySavedAt = now;
    this.kv.save("primary_seen");
  }

  private inbox(request: Request, url: URL): Response {
    this.seePrimary(request.headers.get(HOST_HEADER));
    // A `niumad` that does not know guests cannot read their requests, and one it cannot read holds up all behind it.
    const guests = url.searchParams.get("guests") === "1";
    this.kv.set("takes_guests", guests ? "1" : "0");
    const after = Number(url.searchParams.get("after")) || 0;
    if (after > 0) this.sql.exec("DELETE FROM inbox WHERE seq <= ?", after);
    const items = this.sql
      .exec("SELECT seq, json FROM inbox ORDER BY seq LIMIT ?", INBOX_PAGE)
      .toArray()
      .map((row) => ({ seq: Number(row.seq), ...(JSON.parse(row.json as string) as InboxKind) }))
      .filter((item) => guests || item.type !== "guest");
    return json({ items });
  }

  private async hostEvents(request: Request): Promise<Response> {
    const { events } = object(await readJson(request), "the body");
    if (!Array.isArray(events) || events.length > EVENT_BATCH) throw bad(`events[] of at most ${EVENT_BATCH} is needed`);
    for (const event of events.map(hubEvent)) {
      if (hasEvent(this.sql, event.id)) continue;
      this.post(event);
      const settled = settleRequest(this.sql, event);
      if (settled) this.mcp.settled(settled);
    }
    return json({});
  }

  private async hostState(request: Request): Promise<Response> {
    const body = object(await readJson(request), "the status");
    if (!Array.isArray(body.tasks) || !Array.isArray(body.hosts)) throw bad("a status has tasks and hosts");
    // Only the primary writes it, from the Rust types, and the app reads it back as it is.
    const status = body as unknown as Status;
    const primary = status.hosts.find((host) => host.primary)?.name;
    this.seePrimary(optional(primary, "name") ?? request.headers.get(HOST_HEADER));
    const text = JSON.stringify(status);
    if (text === this.kv.get("status")) return json({});
    this.kv.remember("status", text);
    // Saved at once when something happened; heartbeats and activity only now and then. An evicted object loses at most
    // those, and the primary sends them again.
    const shape = JSON.stringify(status, (key, value: unknown) =>
      key === "seen" || key === "load" || key === "activity" ? undefined : value,
    );
    const now = this.runtime.now();
    const level = this.meter.level();
    const since = now - this.statusSavedAt;
    if ((level === "ok" && shape !== this.statusShape) || since >= (level === "shed" ? 6 * HOT_EVERY : HOT_EVERY)) {
      this.statusSavedAt = now;
      this.statusShape = shape;
      this.kv.save("status");
    }
    this.toOwners({ type: "status", data: status });
    return json({});
  }

  private async look(request: Request): Promise<Response> {
    const body = object(await readJson(request), "the body");
    const id = crypto.randomUUID();
    const task = filled(body.task, "task");
    return this.ask(filled(body.host, "host"), { type: "look", id, task, look: look(body.look) });
  }

  /** Has a machine update or restart its daemon. */
  private async command(request: Request): Promise<Response> {
    const body = object(await readJson(request), "the body");
    const id = crypto.randomUUID();
    return this.ask(filled(body.host, "host"), { type: "command", id, command: hostCommand(body.command) });
  }

  /** Asks a machine over its socket; it answers with a request of its own. Nothing of it is stored. */
  private ask(host: string, frame: Extract<HostFrame, { id: string }>): Promise<Response> {
    // A connection that was lost may still be listed next to the new one.
    const peers = this.runtime.sockets("host").filter((peer) => attached(peer).host === host);
    if (!peers.length) throw new HttpError(503, "host_offline", `${host} is not connected`);
    const { promise, resolve } = Promise.withResolvers<Response>();
    const answer = (response: Response) => {
      if (this.looks.delete(frame.id)) resolve(response);
    };
    this.looks.set(frame.id, answer);
    this.runtime.later(LOOK_TIMEOUT, () =>
      answer(errorResponse(new HttpError(504, "host_silent", `${host} did not answer`))),
    );
    for (const peer of peers) this.send(peer, frame);
    return promise;
  }

  // Sockets

  private send(peer: Peer, frame: HostFrame | OwnerFrame) {
    this.sendText(peer, JSON.stringify(frame));
  }

  private sendText(peer: Peer, text: string) {
    try {
      peer.send(text);
    } catch {
      // It is closing; its client reconnects and loads what it missed.
    }
  }

  private toOwners(frame: OwnerFrame) {
    const text = JSON.stringify(frame);
    for (const owner of this.runtime.sockets("owner")) this.sendText(owner, text);
  }

  /** Tells the machines which tasks are watched, when that set changed; whether it did. */
  private syncWatch(): boolean {
    const watched = this.runtime.sockets("owner").flatMap((owner) => attached(owner).watch ?? []);
    const tasks = [...new Set(watched)].sort();
    const text = JSON.stringify(tasks);
    if (text === (this.kv.get("watch") ?? "[]")) return false;
    this.kv.set("watch", text);
    for (const host of this.runtime.sockets("host")) this.send(host, { type: "watch", tasks });
    return true;
  }
}

function attached(peer: Peer): Attachment {
  return (peer.deserializeAttachment() ?? {}) as Attachment;
}

/** A path under the folders the app may read. */
function readable(path: string): string {
  if (!validPath(path.replace(/\/$/, "")) || !READABLE.some((folder) => path.startsWith(folder)))
    throw new HttpError(403, "forbidden", "the app may read reports/, memory/, agents/, policies/ and journal/");
  return path;
}
