// Guests: tools of others that the owner lets see and talk to the team over `/mcp`. A guest's token is no session: it
// opens nothing under `/api/`. What a guest asks for waits in the inbox, and the primary's answer settles its request.
import { integer, object, oneOf, strings } from "./check";
import { bad, HttpError, notFound, randomHex, sha256hex } from "./http";
import { projectPath } from "./projects";
import { versionOf } from "./files";
import { first, type Sql, type SqlRow } from "./sql";
import type { GuestAct, HubEvent } from "./types";

/**
 * `read`: tasks, cards, reports and what a run did, in short. `steps`: a run's prompts, thoughts and tool output too.
 * `talk`: words for a task, questions, new tasks. `answer`: decision cards, never in the owner's name. `start`: its new
 * tasks need no approval, and its words reopen finished ones.
 */
export const SCOPES = ["read", "steps", "talk", "answer", "start"] as const;
export type Scope = (typeof SCOPES)[number];

export interface Guest {
  name: string;
  scopes: Scope[];
  /** The projects it sees; none is all of them, and the work of no project. */
  projects: string[];
  created: number;
  expires: number | null;
  seen: number | null;
}

export interface GuestRequestView {
  request: string;
  state: "queued" | "done" | "failed";
  /** What came of it, in words. */
  text: string;
  /** The task or card it is about. */
  ref: string | null;
}

const DAY = 86_400_000;
const PREFIX = "nmg_";
const NAME = /^[a-z0-9]+(-[a-z0-9]+)*$/;
const SEEN_EVERY = 3_600_000;
const REQUESTS_KEPT = 30 * DAY;
/** The `client_id` of the event that settles a request. */
const OUTCOME = /^guest:([0-9a-f-]{36}):(done|failed)$/;

export function initGuests(sql: Sql) {
  sql.exec(`CREATE TABLE IF NOT EXISTS guests (name TEXT PRIMARY KEY, token TEXT NOT NULL UNIQUE, scopes TEXT NOT NULL,
    projects TEXT NOT NULL, created INTEGER NOT NULL, expires INTEGER, seen INTEGER)`);
  sql.exec(`CREATE TABLE IF NOT EXISTS guest_requests (id TEXT PRIMARY KEY, guest TEXT NOT NULL, state TEXT NOT NULL,
    text TEXT NOT NULL, ref TEXT, created INTEGER NOT NULL)`);
}

const guestOf = (row: SqlRow): Guest => ({
  name: row.name as string,
  scopes: JSON.parse(row.scopes as string) as Scope[],
  projects: JSON.parse(row.projects as string) as string[],
  created: Number(row.created),
  expires: row.expires === null ? null : Number(row.expires),
  seen: row.seen === null ? null : Number(row.seen),
});

export function listGuests(sql: Sql): Guest[] {
  return sql.exec("SELECT * FROM guests ORDER BY name").toArray().map(guestOf);
}

/** `POST /api/guests`: the token is shown this once. */
export async function addGuest(sql: Sql, body: unknown, now: number): Promise<Guest & { token: string }> {
  const o = object(body, "the guest");
  const name = o.name;
  if (typeof name !== "string" || name.length > 32 || !NAME.test(name))
    throw bad("a guest's name is lowercase letters, digits and dashes, at most 32");
  const scopes = [...new Set<Scope>(["read", ...strings(o.scopes, "scopes").map((s) => oneOf(s, SCOPES, "a scope"))])];
  const projects = [...new Set(strings(o.projects, "projects"))];
  for (const slug of projects) if (!versionOf(sql, projectPath(slug))) throw bad(`there is no project ${slug}`);
  const days = integer(o.days, "days", 0, 0, 3650);
  const expires = days ? now + days * DAY : null;
  const token = PREFIX + randomHex(32);
  const hash = await sha256hex(token);
  if (first(sql, "SELECT 1 AS found FROM guests WHERE name = ?", name))
    throw new HttpError(409, "guest_exists", `there is a guest ${name} already`);
  sql.exec(
    "INSERT INTO guests (name, token, scopes, projects, created, expires) VALUES (?, ?, ?, ?, ?, ?)",
    name,
    hash,
    JSON.stringify(scopes),
    JSON.stringify(projects),
    now,
    expires,
  );
  return { name, scopes, projects, created: now, expires, seen: null, token };
}

export function removeGuest(sql: Sql, name: string) {
  if (!first(sql, "SELECT 1 AS found FROM guests WHERE name = ?", name)) throw notFound("no such guest");
  sql.exec("DELETE FROM guests WHERE name = ?", name);
  // A later guest of the same name must not read them.
  sql.exec("DELETE FROM guest_requests WHERE guest = ?", name);
}

export async function guestByToken(sql: Sql, token: string, now: number): Promise<Guest | null> {
  if (!token.startsWith(PREFIX)) return null;
  const row = first(sql, "SELECT * FROM guests WHERE token = ?", await sha256hex(token));
  if (!row) return null;
  const guest = guestOf(row);
  if (guest.expires !== null && guest.expires <= now) return null;
  if (now - (guest.seen ?? 0) > SEEN_EVERY) sql.exec("UPDATE guests SET seen = ? WHERE name = ?", now, guest.name);
  return guest;
}

export const sees = (guest: Guest, project: string | null) =>
  !guest.projects.length || (project !== null && guest.projects.includes(project));

export function openRequest(sql: Sql, guest: Guest, act: GuestAct, now: number): string {
  const id = crypto.randomUUID();
  const ref = "task" in act ? act.task : "card" in act ? act.card : null;
  sql.exec(
    "INSERT INTO guest_requests (id, guest, state, text, ref, created) VALUES (?, ?, 'queued', '', ?, ?)",
    id,
    guest.name,
    ref,
    now,
  );
  return id;
}

export function requestView(sql: Sql, guest: Guest, id: string): GuestRequestView | null {
  const row = first(sql, "SELECT state, text, ref FROM guest_requests WHERE id = ? AND guest = ?", id, guest.name);
  if (!row) return null;
  return {
    request: id,
    state: row.state as GuestRequestView["state"],
    text: row.text as string,
    ref: row.ref as string | null,
  };
}

/** Settles the request an event of the primary answers; its id, or null for any other event. */
export function settleRequest(sql: Sql, event: HubEvent): string | null {
  const [, id, state] = OUTCOME.exec(event.client_id ?? "") ?? [];
  if (!id) return null;
  sql.exec(
    "UPDATE guest_requests SET state = ?, text = ?, ref = COALESCE(?, ref) WHERE id = ?",
    state,
    event.text,
    event.ref ?? null,
    id,
  );
  return id;
}

export function pruneGuests(sql: Sql, now: number) {
  sql.exec("DELETE FROM guest_requests WHERE created < ?", now - REQUESTS_KEPT);
}
