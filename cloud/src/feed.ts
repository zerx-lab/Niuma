// The chat feed. An event is never changed once posted; the only key a sender may repeat is its `client_id` or `id`.
import { first, type Sql, type SqlValue } from "./sql";
import { taskProject } from "./tasks";
import type { HubEvent } from "./types";

const FEED_PAGE = 100;
const FEED_MAX = 300;
/** Events kept, newest first. */
const KEPT = 20_000;

export function initFeed(sql: Sql) {
  sql.exec(`CREATE TABLE IF NOT EXISTS events (seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL, client_id TEXT,
    ref TEXT, project TEXT NOT NULL, json TEXT NOT NULL)`);
  sql.exec("CREATE UNIQUE INDEX IF NOT EXISTS events_id ON events (id)");
  sql.exec("CREATE INDEX IF NOT EXISTS events_client ON events (client_id) WHERE client_id IS NOT NULL");
  sql.exec("CREATE INDEX IF NOT EXISTS events_ref ON events (ref) WHERE ref IS NOT NULL");
  sql.exec("CREATE INDEX IF NOT EXISTS events_project ON events (project, seq)");
}

export function insertEvent(sql: Sql, event: HubEvent) {
  sql.exec(
    "INSERT INTO events (id, client_id, ref, project, json) VALUES (?, ?, ?, ?, ?)",
    event.id,
    event.client_id ?? null,
    event.ref ?? null,
    event.project ?? "",
    JSON.stringify(event),
  );
}

export function hasEvent(sql: Sql, id: string): boolean {
  return !!first(sql, "SELECT 1 AS found FROM events WHERE id = ?", id);
}

/** The event already posted with a sender's `client_id`. */
export function eventByClient(sql: Sql, clientId: string): HubEvent | null {
  const row = first(sql, "SELECT json FROM events WHERE client_id = ? ORDER BY seq LIMIT 1", clientId);
  return row ? (JSON.parse(row.json as string) as HubEvent) : null;
}

/** The project a task or card belongs to, `""` for none; `undefined` when nothing is known of it. */
export function refProject(sql: Sql, reference: string): string | undefined {
  return (
    taskProject(sql, reference) ??
    (first(sql, "SELECT project FROM events WHERE ref = ? ORDER BY seq LIMIT 1", reference)?.project as string | undefined)
  );
}

/** `GET /api/feed`: the events before `before`, oldest first. `project` `""` is the general channel, `null` all. */
export function feed(sql: Sql, before: string | null, limit: number, project: string | null): HubEvent[] {
  const where: string[] = [];
  const values: SqlValue[] = [];
  if (project !== null) {
    where.push("project = ?");
    values.push(project);
  }
  if (before) {
    where.push("seq < (SELECT seq FROM events WHERE id = ?)");
    values.push(before);
  }
  return sql
    .exec(
      `SELECT json FROM events ${where.length ? `WHERE ${where.join(" AND ")}` : ""} ORDER BY seq DESC LIMIT ?`,
      ...values,
      Math.min(Math.max(Math.trunc(limit) || FEED_PAGE, 1), FEED_MAX),
    )
    .toArray()
    .reverse()
    .map((row) => JSON.parse(row.json as string) as HubEvent);
}

export function pruneFeed(sql: Sql) {
  sql.exec("DELETE FROM events WHERE seq <= (SELECT MAX(seq) FROM events) - ?", KEPT);
}
