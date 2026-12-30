// The shared data folder, after Noop's files.ts. Each machine mirrors it; the Worker has the authority.
//
// A commit is compare-and-swap per path: `base_version` must be the current version (0 for a path that does not exist
// or was deleted), else nothing is applied. That is how exactly one machine claims a task. Every write gets its own
// global `rev`, so `changes?since=` never splits a row; a deleted path stays as a tombstone that tells machines behind
// it about the delete.
import { latestOnly, TARGET } from "./budget";
import { isObject } from "./check";
import { bad, HttpError, sha256hex } from "./http";
import { first, type Sql, type SqlRow, type SqlValue } from "./sql";

/** Bytes per file; a SQLite row is limited to 2 MB. */
export const MAX_FILE = 1_500_000;
const PAGE_BYTES = 8_000_000;
const PAGE_ROWS = 1000;
const LIST_ROWS = 2000;
const HISTORY_DAYS = 90;
const HISTORY_ROWS = 20_000;
const HISTORY_PER_PATH = 30;

/** The folders the app may read: what the team wrote for the owner, never settings or tasks. */
export const READABLE = ["reports/", "memory/", "agents/", "policies/", "journal/"];

export interface Change {
  path: string;
  /** The version this replaces. */
  base: number;
  /** None deletes the file. */
  content: Uint8Array | null;
  hash: string | null;
}

export interface Committed {
  path: string;
  version: number;
  hash: string | null;
  deleted: boolean;
}

export function initFiles(sql: Sql) {
  sql.exec(`CREATE TABLE IF NOT EXISTS files (path TEXT PRIMARY KEY, content BLOB, hash TEXT, version INTEGER NOT NULL,
    updated TEXT NOT NULL, by TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0, rev INTEGER NOT NULL)`);
  sql.exec("CREATE INDEX IF NOT EXISTS files_rev ON files (rev)");
  // Listings read this one, so the tombstones every task move leaves behind cost nothing.
  sql.exec("CREATE INDEX IF NOT EXISTS files_live ON files (path) WHERE deleted = 0");
  sql.exec(`CREATE TABLE IF NOT EXISTS history (seq INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL,
    version INTEGER NOT NULL, hash TEXT, content BLOB, ts TEXT NOT NULL, by TEXT NOT NULL, msg TEXT NOT NULL)`);
  sql.exec("CREATE INDEX IF NOT EXISTS history_path ON history (path, version)");
}

export function b64encode(bytes: Uint8Array): string {
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(binary);
}

export function b64decode(text: string): Uint8Array {
  const binary = atob(text);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

export function blobBytes(value: SqlValue | undefined): Uint8Array {
  return value instanceof ArrayBuffer ? new Uint8Array(value) : new Uint8Array(0);
}

/** Durable Object SQLite binds BLOBs as `ArrayBuffer`. */
export function blob(bytes: Uint8Array): ArrayBuffer {
  return bytes.slice().buffer as ArrayBuffer;
}

/** Relative and normalized, so a machine that writes it stays inside its data folder. */
export function validPath(path: unknown): path is string {
  if (typeof path !== "string" || !path || path.length > 512 || path.includes("\\") || path.includes("\0")) return false;
  return path.split("/").every((part) => part && part !== "." && part !== ".." && part !== ".git");
}

/** The exclusive upper bound of a prefix in a range scan: `a/` → `a0`. */
export const prefixEnd = (prefix: string) =>
  prefix.slice(0, -1) + String.fromCharCode(prefix.charCodeAt(prefix.length - 1) + 1);

function changeOf(value: unknown): Change {
  const fields = isObject(value) ? value : {};
  const path = fields.path;
  if (!validPath(path)) throw bad("a change needs a valid path");
  const base = fields.base_version;
  if (typeof base !== "number" || !Number.isInteger(base) || base < 0) throw bad(`bad base_version for ${path}`);
  if (fields.deleted === true) return { path, base, content: null, hash: null };
  if (typeof fields.content !== "string") throw bad(`content (base64) or deleted: true is needed for ${path}`);
  let content: Uint8Array;
  try {
    content = b64decode(fields.content);
  } catch {
    throw bad(`the content of ${path} is not base64`);
  }
  if (content.length > MAX_FILE)
    throw new HttpError(413, "file_too_large", `${path} is ${content.length} bytes; the limit is ${MAX_FILE}`);
  return { path, base, content, hash: null };
}

/** The body of `POST /api/files/commit`. */
export async function parseCommit(body: unknown): Promise<{ msg: string; changes: Change[] }> {
  if (!isObject(body) || !Array.isArray(body.changes) || !body.changes.length) throw bad("changes[] is needed");
  const changes = body.changes.map(changeOf);
  if (new Set(changes.map((change) => change.path)).size !== changes.length) throw bad("a path is changed twice");
  for (const change of changes) if (change.content) change.hash = await sha256hex(change.content);
  return { msg: typeof body.msg === "string" ? body.msg.slice(0, 500) : "", changes };
}

export function head(sql: Sql): number {
  return Number(first(sql, "SELECT MAX(rev) AS rev FROM files")?.rev ?? 0);
}

const rowOf = (sql: Sql, path: string) => first(sql, "SELECT version, deleted FROM files WHERE path = ?", path);

/** The version a writer has to name as base: 0 when absent or deleted. */
const liveVersion = (row: SqlRow | undefined) => (row && !row.deleted ? Number(row.version) : 0);

export function versionOf(sql: Sql, path: string): number {
  return liveVersion(rowOf(sql, path));
}

export type Applied = { conflicts: string[] } | { rev: number; files: Committed[]; written: Change[] };

/** Checks every base, then applies all. Synchronous, so no other request can come between. */
export function applyCommit(sql: Sql, changes: Change[], by: string, msg: string, now: number): Applied {
  const rows = changes.map((change) => rowOf(sql, change.path));
  const conflicts = changes.filter((change, i) => liveVersion(rows[i]) !== change.base).map((change) => change.path);
  if (conflicts.length) return { conflicts };
  let rev = head(sql);
  const ts = new Date(now).toISOString();
  const full = sql.databaseSize > TARGET.storageBytes;
  const files: Committed[] = [];
  const written: Change[] = [];
  for (const [i, change] of changes.entries()) {
    const { path, content, hash } = change;
    const row = rows[i];
    const live = liveVersion(row) > 0;
    if (!content && !live) {
      files.push({ path, version: Number(row?.version ?? 0), hash: null, deleted: true });
      continue;
    }
    const version = Number(row?.version ?? 0) + 1;
    rev += 1;
    const data = content ? blob(content) : null;
    // A file rewritten in place leaves `path` and `deleted` alone, so `files_live` is not written (index rows are
    // billed): heartbeats and journals, most of the writes, never touch it.
    if (data && live)
      sql.exec(
        "UPDATE files SET content = ?, hash = ?, version = ?, updated = ?, by = ?, rev = ? WHERE path = ?",
        data,
        hash,
        version,
        ts,
        by,
        rev,
        path,
      );
    else
      sql.exec(
        `INSERT INTO files (path, content, hash, version, updated, by, deleted, rev) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT (path) DO UPDATE SET content = excluded.content, hash = excluded.hash, version = excluded.version,
           updated = excluded.updated, by = excluded.by, deleted = excluded.deleted, rev = excluded.rev`,
        path,
        data,
        hash,
        version,
        ts,
        by,
        data ? 0 : 1,
        rev,
      );
    if (!latestOnly(path) && !(full && path.startsWith("reports/")))
      sql.exec(
        "INSERT INTO history (path, version, hash, content, ts, by, msg) VALUES (?, ?, ?, ?, ?, ?, ?)",
        path,
        version,
        hash,
        data,
        ts,
        by,
        msg,
      );
    files.push({ path, version, hash, deleted: !content });
    written.push(change);
  }
  return { rev, files, written };
}

/** One page of `GET /api/files/changes?since=`. */
export function changesSince(sql: Sql, since: number) {
  const files: Record<string, unknown>[] = [];
  let size = 0;
  let last = since;
  let more = false;
  // One row at a time, so a page never loads more than its byte budget.
  for (;;) {
    const row = first(
      sql,
      "SELECT path, content, hash, version, deleted, rev FROM files WHERE rev > ? ORDER BY rev LIMIT 1",
      last,
    );
    if (!row) break;
    const content = row.deleted ? null : blobBytes(row.content);
    if (files.length && (files.length >= PAGE_ROWS || size + (content?.length ?? 0) > PAGE_BYTES)) {
      more = true;
      break;
    }
    files.push({
      path: row.path,
      version: Number(row.version),
      hash: row.hash,
      deleted: !!row.deleted,
      content: content ? b64encode(content) : null,
      rev: Number(row.rev),
    });
    size += content?.length ?? 0;
    last = Number(row.rev);
  }
  return { rev: last, more, files };
}

/** The text of a live file. */
export function readFile(sql: Sql, path: string): string | null {
  const row = first(sql, "SELECT content FROM files WHERE path = ? AND deleted = 0", path);
  return row ? new TextDecoder().decode(blobBytes(row.content)) : null;
}

export function listFiles(sql: Sql, prefix: string) {
  return sql
    .exec(
      `SELECT path, LENGTH(content) AS size, updated FROM files INDEXED BY files_live
       WHERE deleted = 0 AND path >= ? AND path < ? ORDER BY path LIMIT ?`,
      prefix,
      prefixEnd(prefix),
      LIST_ROWS,
    )
    .toArray()
    .map((row) => ({ path: row.path as string, size: Number(row.size ?? 0), updated: row.updated as string }));
}

/** Once a day: it reads the whole history. */
export function pruneHistory(sql: Sql, now: number) {
  const cutoff = new Date(now - HISTORY_DAYS * 86_400_000).toISOString();
  sql.exec(
    `DELETE FROM history WHERE (ts < ? OR seq <= (SELECT MAX(seq) FROM history) - ?)
     AND seq NOT IN (SELECT MAX(seq) FROM history GROUP BY path)`,
    cutoff,
    HISTORY_ROWS,
  );
  sql.exec(
    `DELETE FROM history WHERE seq IN (SELECT seq FROM (SELECT seq,
       ROW_NUMBER() OVER (PARTITION BY path ORDER BY seq DESC) AS n FROM history) WHERE n > ?)`,
    sql.databaseSize > TARGET.storageBytes ? 1 : HISTORY_PER_PATH,
  );
}
