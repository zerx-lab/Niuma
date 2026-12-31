// The hub over bun:sqlite, with a clock, timers, mail and sockets the tests drive.
import { Database, type SQLQueryBindings } from "bun:sqlite";
import { Core, type Peer, type SocketTag } from "../src/core";
import type { Sql, SqlRow, SqlValue } from "../src/sql";
import type { HubEvent, InboxItem, Project, TaskView } from "../src/types";

export const ORIGIN = "https://niuma.example";
export const MACHINE = "machine-token";
export const OWNER = "owner@example.com";
export const START = Date.parse("2026-12-30T00:00:00Z");

/** `SqlStorage` over SQLite, counting written rows as Cloudflare bills them: the row and every index entry. */
export class TestSql implements Sql {
  private readonly db = new Database(":memory:");
  rowsWritten = 0;

  exec(query: string, ...bindings: SqlValue[]) {
    const write = /^\s*(INSERT|UPDATE|DELETE)/i.exec(query)?.[1].toUpperCase();
    const before = write ? this.changes() : 0;
    const rows = this.db
      .query(query)
      .all(...(bindings.map((value) => (value instanceof ArrayBuffer ? new Uint8Array(value) : value)) as SQLQueryBindings[]))
      .map((row) => {
        const out = row as Record<string, unknown>;
        for (const [key, value] of Object.entries(out))
          if (value instanceof Uint8Array) out[key] = value.slice().buffer;
        return out as SqlRow;
      });
    const written = write ? (this.changes() - before) * this.cost(write, query) : 0;
    this.rowsWritten += written;
    return { toArray: () => rows, rowsRead: rows.length, rowsWritten: written };
  }

  get databaseSize() {
    return this.number("SELECT page_count * page_size AS n FROM pragma_page_count, pragma_page_size");
  }

  transaction<T>(work: () => T): T {
    return this.db.transaction(work)();
  }

  private number(query: string): number {
    return this.db.query<{ n: number }, []>(query).get()!.n;
  }

  private changes(): number {
    return this.number("SELECT total_changes() AS n");
  }

  private names(pragma: string): string[] {
    return this.db
      .query<{ name: string }, []>(`SELECT name FROM ${pragma}`)
      .all()
      .map((row) => row.name);
  }

  private cost(write: string, query: string): number {
    const table = /(?:INTO|UPDATE|FROM)\s+(\w+)/i.exec(query)![1];
    // An update writes only the indexes of the columns it sets.
    const set = write === "UPDATE" ? /\bSET\b([\s\S]*?)(?:\bWHERE\b|$)/i.exec(query)![1] : null;
    const assigned = set === null ? null : new Set([...set.matchAll(/(\w+)\s*=/g)].map((match) => match[1]));
    const indexes = this.names(`pragma_index_list('${table}')`);
    return (
      1 +
      indexes.filter(
        (index) => !assigned || this.names(`pragma_index_info('${index}')`).some((column) => assigned.has(column)),
      ).length
    );
  }
}

export class FakeSocket implements Peer {
  private frames: unknown[] = [];
  private attachment: unknown = null;
  private arrived = Promise.withResolvers<void>();

  constructor(readonly tag: SocketTag) {}

  send(data: string) {
    this.frames.push(JSON.parse(data));
    this.arrived.resolve();
  }

  serializeAttachment(value: unknown) {
    this.attachment = structuredClone(value);
  }

  deserializeAttachment() {
    return this.attachment;
  }

  /** The frames received since the last call. */
  take(): unknown[] {
    this.arrived = Promise.withResolvers();
    return this.frames.splice(0);
  }

  /** `take`, once there is a frame. */
  async next(): Promise<unknown[]> {
    if (!this.frames.length) await this.arrived.promise;
    return this.take();
  }
}

export interface Options {
  /** Set up a mail sender. */
  mail?: boolean;
}

/** The JSON of an answer, unchecked: the assertions are what check it. */
export type Body = any;

export interface Answer {
  status: number;
  /** Unchecked: the assertions are what check it. Empty for an answer that is not JSON. */
  body: Body;
  response: Response;
}

export interface CallOptions {
  token?: string;
  body?: unknown;
  headers?: Record<string, string>;
}

export interface FileChange {
  path: string;
  base_version: number;
  content?: string;
  deleted?: boolean;
}

export class World {
  readonly sql = new TestSql();
  readonly core: Core;
  clock = START;
  readonly mails: { to: string; text: string }[] = [];
  private sockets: FakeSocket[] = [];
  private timers: { at: number; work: () => void }[] = [];

  constructor(options: Options = {}) {
    this.core = new Core({
      sql: this.sql,
      transaction: (work) => this.sql.transaction(work),
      sockets: (tag) => this.sockets.filter((socket) => socket.tag === tag),
      now: () => this.clock,
      later: (ms, work) => void this.timers.push({ at: this.clock + ms, work }),
      mail: options.mail ? async (to, _subject, text) => void this.mails.push({ to, text }) : null,
      token: MACHINE,
      ownerEmail: OWNER,
    });
  }

  advance(ms: number) {
    this.clock += ms;
    const due = this.timers.filter((timer) => timer.at <= this.clock);
    this.timers = this.timers.filter((timer) => timer.at > this.clock);
    for (const timer of due) timer.work();
  }

  async call(method: string, path: string, options: CallOptions = {}): Promise<Answer> {
    const { token, body } = options;
    const headers: Record<string, string> = { ...options.headers };
    if (token) headers.authorization = `Bearer ${token}`;
    const response = await this.core.fetch(
      new Request(ORIGIN + path, {
        method,
        headers,
        body: body === undefined ? undefined : body instanceof Uint8Array ? body : JSON.stringify(body),
      }),
    );
    const json = response.headers.get("content-type")?.startsWith("application/json");
    return { status: response.status, body: (json ? await response.clone().json() : {}) as Body, response };
  }

  machine(method: string, path: string, body?: unknown, host = "a"): Promise<Answer> {
    return this.call(method, path, { token: MACHINE, body, headers: { "x-niuma-host": host } });
  }

  /** A client session, as the app on a joined machine gets one. */
  async session(): Promise<string> {
    const { body } = await this.machine("POST", "/api/host/session", { label: "test" });
    return body.session;
  }

  commit(changes: FileChange[], host = "a"): Promise<Answer> {
    const encoded = changes.map((change) =>
      change.content === undefined ? change : { ...change, content: Buffer.from(change.content).toString("base64") },
    );
    return this.machine("POST", "/api/files/commit", { msg: "test", changes: encoded }, host);
  }

  async connect(tag: SocketTag, token: string, host = "a"): Promise<FakeSocket> {
    const path = tag === "host" ? "/api/host/stream" : `/api/stream?token=${token}`;
    const headers: Record<string, string> = { upgrade: "websocket" };
    if (tag === "host") Object.assign(headers, { authorization: `Bearer ${token}`, "x-niuma-host": host });
    const upgrade = await this.core.upgrade(new Request(ORIGIN + path, { headers }));
    if (upgrade instanceof Response) throw new Error(`upgrade refused: ${upgrade.status}`);
    const socket = new FakeSocket(upgrade.tag);
    this.sockets.push(socket);
    this.core.opened(socket, upgrade.tag, upgrade.attachment);
    return socket;
  }

  say(socket: FakeSocket, frame: unknown) {
    this.core.message(socket, socket.tag, JSON.stringify(frame));
  }

  disconnect(socket: FakeSocket) {
    this.core.closed(socket, socket.tag);
    this.sockets = this.sockets.filter((other) => other !== socket);
  }
}

/** A document of the data folder, as `niuma_core::doc` writes it. */
export function document(meta: Record<string, unknown>, body = ""): string {
  const lines = Object.entries(meta).map(
    ([key, value]) => `${key}: ${typeof value === "string" ? value : JSON.stringify(value)}`,
  );
  return `---\n${lines.join("\n")}\n---\n${body ? `\n${body}` : ""}`;
}
