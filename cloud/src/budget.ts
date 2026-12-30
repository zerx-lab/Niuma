// The Worker runs on Cloudflare's free plan. FREE is what Cloudflare allows per account per day (it resets at 00:00 UTC;
// storage is a total); the steady state stays under TARGET, a fifth of it, because the account is shared and a busy day
// costs more. The hub meters itself and sheds heartbeats before the allowance runs out, never owner messages or
// deliveries: past it every Durable Object operation of that kind fails until midnight.
import type { Cursor, Sql, SqlValue } from "./sql";

export const FREE = { requests: 100_000, rowsRead: 5_000_000, rowsWritten: 100_000, storageBytes: 5_000_000_000 };
export const TARGET = { requests: 20_000, rowsRead: 1_000_000, rowsWritten: 20_000, storageBytes: 500_000_000 };
/** Fractions of FREE: past LEAN hot state is persisted rarely; past SHED heartbeats are refused. */
export const LEAN = 0.4;
export const SHED = 0.7;

/** Files rewritten constantly whose old versions are worth nothing: append-only logs and machine heartbeats. */
export const latestOnly = (path: string) =>
  path.startsWith("journal/") ||
  path.startsWith("fleet/") ||
  path === "memory/lessons.md" ||
  path === "memory/judge-feedback.md";

export type Level = "ok" | "lean" | "shed";

export interface Usage {
  day: string;
  requests: number;
  rowsRead: number;
  rowsWritten: number;
}

/** Counts the requests of the day and the rows every query through `sql` was billed for. */
export class Meter {
  readonly sql: Sql;
  private cursors: Cursor[] = [];
  private usage: Usage = { day: "", requests: 0, rowsRead: 0, rowsWritten: 0 };
  private savedAt = 0;
  private unsaved = 0;

  constructor(
    private readonly raw: Sql,
    private readonly now: () => number,
  ) {
    const cursors = () => this.cursors;
    this.sql = {
      exec(query: string, ...bindings: SqlValue[]) {
        const cursor = raw.exec(query, ...bindings);
        cursors().push(cursor);
        return cursor;
      },
      get databaseSize() {
        return raw.databaseSize;
      },
    };
    raw.exec("CREATE TABLE IF NOT EXISTS usage (k INTEGER PRIMARY KEY, v TEXT)");
    const row = raw.exec("SELECT v FROM usage WHERE k = 0").toArray()[0];
    if (typeof row?.v === "string") this.usage = JSON.parse(row.v) as Usage;
  }

  today(): Usage {
    const day = new Date(this.now()).toISOString().slice(0, 10);
    if (this.usage.day !== day) this.usage = { day, requests: 0, rowsRead: 0, rowsWritten: 0 };
    return this.usage;
  }

  /** Adds what was spent since the last call. The counters are saved while busy, so an eviction loses little. */
  settle(requests: number) {
    const usage = this.today();
    usage.requests += requests;
    let read = 0;
    let written = 0;
    for (const cursor of this.cursors.splice(0)) {
      read += cursor.rowsRead ?? 0;
      written += cursor.rowsWritten ?? 0;
    }
    usage.rowsRead += read;
    usage.rowsWritten += written;
    this.unsaved += written + read / 50 + requests;
    const since = this.now() - this.savedAt;
    if (since > 5 * 60_000 || (since > 60_000 && this.unsaved > 50) || this.unsaved > 300) {
      this.savedAt = this.now();
      this.unsaved = 0;
      usage.rowsWritten += 1;
      this.raw.exec("INSERT OR REPLACE INTO usage (k, v) VALUES (0, ?)", JSON.stringify(usage));
    }
  }

  /** The tightest of today's allowances decides. */
  level(): Level {
    const { requests, rowsRead, rowsWritten } = this.today();
    const used = Math.max(requests / FREE.requests, rowsRead / FREE.rowsRead, rowsWritten / FREE.rowsWritten);
    return used < LEAN ? "ok" : used < SHED ? "lean" : "shed";
  }
}
