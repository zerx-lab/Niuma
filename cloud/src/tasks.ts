// The index of the task files, written in the commit that writes them, so the app's lists are filtered and paged by
// key without reading every file.
import { isObject, type Fields } from "./check";
import { readFile, type Change } from "./files";
import { first, type Sql, type SqlValue } from "./sql";
import {
  CLOSED_STATES,
  PRIORITIES,
  TASK_STATES,
  type HubEvent,
  type Priority,
  type TaskDetail,
  type TaskState,
  type TaskView,
  type Wait,
} from "./types";

const TASK_FILE = new RegExp(`^tasks/(${TASK_STATES.join("|")})/(T-[A-Za-z0-9]+)\\.md$`);
const DECISION_FILE = /^decisions\/(?:open|closed)\/([A-Z]-[A-Za-z0-9]+)\.md$/;
const OPEN_STATES = TASK_STATES.filter((state) => !CLOSED_STATES.includes(state));
/** The newest events a task page gets. */
const DETAIL_EVENTS = 500;

export function initTasks(sql: Sql) {
  sql.exec(`CREATE TABLE IF NOT EXISTS task_index (id TEXT PRIMARY KEY, state TEXT NOT NULL, project TEXT NOT NULL,
    key TEXT NOT NULL, parent TEXT, search TEXT NOT NULL, view TEXT NOT NULL)`);
  sql.exec("CREATE INDEX IF NOT EXISTS task_key ON task_index (key)");
  sql.exec("CREATE INDEX IF NOT EXISTS task_state ON task_index (state, key)");
  sql.exec("CREATE INDEX IF NOT EXISTS task_project ON task_index (project, key)");
  sql.exec("CREATE INDEX IF NOT EXISTS task_project_state ON task_index (project, state, key)");
  sql.exec("CREATE INDEX IF NOT EXISTS task_parent ON task_index (parent) WHERE parent IS NOT NULL");
  sql.exec("CREATE TABLE IF NOT EXISTS task_cards (task TEXT, card TEXT, PRIMARY KEY (task, card)) WITHOUT ROWID");
}

/** A document: `---`, one `key: value` line per field, `---`, body. */
export function parseDocument(text: string): { meta: Fields; body: string } {
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  const end = lines.findIndex((line, i) => i > 0 && line.trimEnd() === "---");
  if (lines[0]?.trimEnd() !== "---" || end < 0) return { meta: {}, body: text };
  const meta: Fields = {};
  for (const line of lines.slice(1, end)) {
    const colon = line.indexOf(":");
    if (colon <= 0) continue;
    const raw = line.slice(colon + 1).trim();
    let value: unknown = raw;
    try {
      // Arrays, objects, numbers, booleans and quoted strings are JSON; anything else is the text itself.
      value = JSON.parse(raw) ?? raw;
    } catch {}
    meta[line.slice(0, colon).trim()] = value;
  }
  // The one blank line before the body is not part of it, as in `niuma_core::doc`.
  return { meta, body: lines.slice(end + 1).join("\n").replace(/^\n/, "") };
}

export function taskView(state: TaskState, id: string, meta: Fields, now: number): TaskView {
  const text = (value: unknown) => (value === undefined || value === null || value === "" ? null : String(value));
  const session = isObject(meta.session) ? meta.session : {};
  const created = text(meta.created) ?? new Date(now).toISOString();
  return {
    id,
    title: text(meta.title) ?? "",
    state,
    project: text(meta.project),
    member: text(meta.member) ?? "",
    source: text(meta.source) ?? "system",
    priority: PRIORITIES.includes(meta.priority as Priority) ? (meta.priority as Priority) : "normal",
    repo: text(meta.repo),
    thread_key: text(meta.thread_key),
    branch: text(meta.branch) ?? undefined,
    host: text(meta.claimed_by) ?? text(session.host) ?? text(meta.host),
    runtime: text(meta.runtime) ?? text(session.runtime),
    model: text(meta.model),
    effort: text(meta.effort),
    decision: text(meta.decision),
    parent: text(meta.parent),
    summary: text(meta.summary),
    // Task files are written from the Rust types; the app reads this back as it is.
    wait: isObject(meta.wait) ? (meta.wait as unknown as Wait) : null,
    hold: null,
    activity: null,
    created,
    updated: text(meta.updated) ?? created,
    started: text(meta.started),
    finished: text(meta.finished),
  };
}

/** Orders tasks by their last change; jiff leaves out zero fractions, so the text of a timestamp does not sort. */
function pageKey(view: TaskView): string {
  const time = Date.parse(view.updated);
  return `${new Date(Number.isNaN(time) ? 0 : time).toISOString()} ${view.id}`;
}

/** Brings the index up to what a commit wrote. */
export function indexTasks(sql: Sql, written: Change[], now: number) {
  const removed: { id: string; state: string }[] = [];
  for (const { path, content } of written) {
    const task = TASK_FILE.exec(path);
    if (task) {
      const [, state, id] = task;
      if (!content) {
        removed.push({ id, state });
        continue;
      }
      const view = taskView(state as TaskState, id, parseDocument(new TextDecoder().decode(content)).meta, now);
      const search = [id, view.title, view.summary, view.thread_key, view.repo].filter(Boolean).join("\n").toLowerCase();
      sql.exec(
        `INSERT INTO task_index (id, state, project, key, parent, search, view) VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT (id) DO UPDATE SET state = excluded.state, project = excluded.project, key = excluded.key,
           parent = excluded.parent, search = excluded.search, view = excluded.view`,
        id,
        state,
        view.project ?? "",
        pageKey(view),
        view.parent,
        search,
        JSON.stringify(view),
      );
      continue;
    }
    const card = DECISION_FILE.exec(path);
    if (card && content) {
      const { tasks } = parseDocument(new TextDecoder().decode(content)).meta;
      for (const id of Array.isArray(tasks) ? tasks : [])
        if (typeof id === "string") sql.exec("INSERT OR IGNORE INTO task_cards (task, card) VALUES (?, ?)", id, card[1]);
    }
  }
  // A move deletes the file in the folder it leaves; the row already names the new one, whichever came first.
  for (const { id, state } of removed) sql.exec("DELETE FROM task_index WHERE id = ? AND state = ?", id, state);
}

export interface TaskQuery {
  /** `""` is the tasks without a project, `null` every task. */
  project: string | null;
  state: TaskState | null;
  text: string;
  before: string | null;
  limit: number;
}

export function queryTasks(sql: Sql, query: TaskQuery): { tasks: TaskView[]; next: string | null } {
  const where: string[] = [];
  const values: SqlValue[] = [];
  const filter = (clause: string, value: SqlValue) => {
    where.push(clause);
    values.push(value);
  };
  if (query.project !== null) filter("project = ?", query.project);
  if (query.state) filter("state = ?", query.state);
  if (query.before) filter("key < ?", query.before);
  if (query.text) filter("instr(search, ?) > 0", query.text.toLowerCase());
  const rows = sql
    .exec(
      `SELECT key, view FROM task_index ${where.length ? `WHERE ${where.join(" AND ")}` : ""} ORDER BY key DESC LIMIT ?`,
      ...values,
      query.limit + 1,
    )
    .toArray();
  const page = rows.slice(0, query.limit);
  return {
    tasks: page.map((row) => JSON.parse(row.view as string) as TaskView),
    next: rows.length > query.limit ? (page[page.length - 1].key as string) : null,
  };
}

/** The project of a task, `""` for none; `undefined` when there is no such task. */
export function taskProject(sql: Sql, id: string): string | undefined {
  return first(sql, "SELECT project FROM task_index WHERE id = ?", id)?.project as string | undefined;
}

export function hasOpenTask(sql: Sql, project: string): boolean {
  const marks = OPEN_STATES.map(() => "?").join(", ");
  return !!first(sql, `SELECT 1 AS open FROM task_index WHERE project = ? AND state IN (${marks}) LIMIT 1`, project, ...OPEN_STATES);
}

export function taskDetail(sql: Sql, id: string): TaskDetail | null {
  const row = first(sql, "SELECT state, view FROM task_index WHERE id = ?", id);
  if (!row) return null;
  const view = JSON.parse(row.view as string) as TaskView;
  const file = readFile(sql, `tasks/${row.state as string}/${id}.md`);
  const refs = new Set([id]);
  if (view.decision) refs.add(view.decision);
  for (const { card } of sql.exec("SELECT card FROM task_cards WHERE task = ?", id).toArray()) refs.add(card as string);
  const events = sql
    .exec(
      "SELECT json FROM events WHERE ref IN (SELECT value FROM json_each(?)) ORDER BY seq DESC LIMIT ?",
      JSON.stringify([...refs]),
      DETAIL_EVENTS,
    )
    .toArray()
    .reverse()
    .map((event) => JSON.parse(event.json as string) as HubEvent);
  const children = sql
    .exec("SELECT view FROM task_index WHERE parent = ? ORDER BY key DESC", id)
    .toArray()
    .map((child) => JSON.parse(child.view as string) as TaskView);
  return { ...view, body: file === null ? "" : parseDocument(file).body, events, children };
}
