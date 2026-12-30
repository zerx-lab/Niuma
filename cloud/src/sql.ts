// The part of Cloudflare's SqlStorage the hub uses, so tests can hand it bun:sqlite.
export type SqlValue = ArrayBuffer | string | number | null;

export type SqlRow = Record<string, SqlValue>;

export interface Cursor {
  toArray(): SqlRow[];
  /** What Cloudflare bills; a test double may not count them. */
  readonly rowsRead?: number;
  readonly rowsWritten?: number;
}

export interface Sql {
  exec(query: string, ...bindings: SqlValue[]): Cursor;
  /** In bytes. */
  readonly databaseSize: number;
}

/** Small named values the hub keeps between requests. */
export interface Kv {
  get(key: string): string | null;
  set(key: string, value: string): void;
  delete(key: string): void;
}

export function first(sql: Sql, query: string, ...bindings: SqlValue[]): SqlRow | undefined {
  return sql.exec(query, ...bindings).toArray()[0];
}
