// Attachments of messages and cards, stored in chunks and served with byte ranges, after Noop's uploads.ts.
import { TARGET } from "./budget";
import { blob, blobBytes } from "./files";
import { bad, HttpError, json, notFound, randomHex } from "./http";
import { first, type Sql } from "./sql";

export const MAX_MEDIA = 25 * 1024 * 1024;
/** A SQLite row is limited to 2 MB. */
const CHUNK = 1_000_000;
/** Media this old goes, oldest first, once the database is over its storage target. */
const KEPT_WHEN_FULL = 30 * 86_400_000;
const INLINE = /^(image\/(png|jpeg|gif|webp|avif|heic|heif|bmp)|video\/[\w.+-]+|audio\/[\w.+-]+|application\/pdf|text\/(plain|markdown))(;|$)/;

export function initMedia(sql: Sql) {
  sql.exec(`CREATE TABLE IF NOT EXISTS media (id TEXT PRIMARY KEY, type TEXT NOT NULL, name TEXT NOT NULL,
    size INTEGER NOT NULL, created INTEGER NOT NULL)`);
  sql.exec("CREATE INDEX IF NOT EXISTS media_created ON media (created)");
  sql.exec("CREATE TABLE IF NOT EXISTS media_chunks (id TEXT, n INTEGER, data BLOB NOT NULL, PRIMARY KEY (id, n))");
}

/** An image's real type from its first bytes: clients often send none, `image/jpg` or `application/octet-stream`. */
function sniff(head: Uint8Array, declared: string): string {
  const ascii = (from: number, length: number) => String.fromCharCode(...head.subarray(from, from + length));
  if (head[0] === 0x89 && ascii(1, 3) === "PNG") return "image/png";
  if (head[0] === 0xff && head[1] === 0xd8 && head[2] === 0xff) return "image/jpeg";
  if (ascii(0, 4) === "GIF8") return "image/gif";
  if (ascii(0, 4) === "RIFF" && ascii(8, 4) === "WEBP") return "image/webp";
  if (ascii(0, 5) === "%PDF-") return "application/pdf";
  return declared || "application/octet-stream";
}

/** `POST /api/media`: the body is the file; `?name=` names it. */
export async function storeMedia(sql: Sql, request: Request, url: URL, now: number): Promise<Response> {
  const tooLarge = () => new HttpError(413, "file_too_large", "a file is at most 25 MB");
  if (Number(request.headers.get("content-length") ?? 0) > MAX_MEDIA) throw tooLarge();
  const data = new Uint8Array(await request.arrayBuffer());
  if (data.length > MAX_MEDIA) throw tooLarge();
  if (!data.length) throw bad("the file is empty");
  const name = (url.searchParams.get("name") ?? "").replace(/[^\p{L}\p{N}_.-]/gu, "_").slice(-100);
  const type = sniff(data.subarray(0, 16), (request.headers.get("content-type") ?? "").toLowerCase());
  const extension = /\.[A-Za-z0-9]{1,8}$/.exec(name)?.[0].toLowerCase() ?? "";
  const id = `${now}-${randomHex(8)}${extension}`;
  for (let at = 0, n = 0; at < data.length; at += CHUNK, n++)
    sql.exec("INSERT INTO media_chunks (id, n, data) VALUES (?, ?, ?)", id, n, blob(data.subarray(at, at + CHUNK)));
  sql.exec("INSERT INTO media (id, type, name, size, created) VALUES (?, ?, ?, ?, ?)", id, type, name || id, data.length, now);
  return json({ url: `/media/${id}` });
}

export function hasMedia(sql: Sql, path: string): boolean {
  return !!first(sql, "SELECT 1 AS found FROM media WHERE id = ?", path.slice("/media/".length));
}

/** The bytes `start..=end`, reading only the chunks they are in. */
function readRange(sql: Sql, id: string, start: number, end: number): Uint8Array {
  const out = new Uint8Array(end - start + 1);
  const rows = sql
    .exec(
      "SELECT n, data FROM media_chunks WHERE id = ? AND n BETWEEN ? AND ? ORDER BY n",
      id,
      Math.floor(start / CHUNK),
      Math.floor(end / CHUNK),
    )
    .toArray();
  for (const row of rows) {
    const chunk = blobBytes(row.data);
    const at = Number(row.n) * CHUNK;
    const from = Math.max(start - at, 0);
    out.set(chunk.subarray(from, end - at + 1), at + from - start);
  }
  return out;
}

/**
 * `GET /media/<id>`. Media is served from the API's own origin, so anything a browser could run as a page (HTML, SVG,
 * XML, scripts) is a download, and every response is sandboxed.
 */
export function serveMedia(sql: Sql, request: Request, id: string): Response {
  const media = first(sql, "SELECT type, name, size FROM media WHERE id = ?", id);
  if (!media) throw notFound("no such file");
  const size = Number(media.size);
  const type = media.type as string;
  const inline = INLINE.test(type);
  const headers: Record<string, string> = {
    "content-type": inline ? type : "application/octet-stream",
    "content-disposition": `${inline ? "inline" : "attachment"}; filename*=UTF-8''${encodeURIComponent(media.name as string)}`,
    "x-content-type-options": "nosniff",
    "content-security-policy": "sandbox; default-src 'none'; img-src 'self' data:; media-src 'self'; style-src 'unsafe-inline'",
    "cache-control": "private, max-age=31536000",
    "accept-ranges": "bytes",
    "content-length": String(size),
  };
  if (request.method === "HEAD") return new Response(null, { headers });
  // Players probe a file and seek with single byte ranges.
  const range = /^bytes=(\d*)-(\d*)$/i.exec(request.headers.get("range") ?? "");
  if (!range || (!range[1] && !range[2]) || request.headers.has("if-range"))
    return new Response(readRange(sql, id, 0, size - 1), { headers });
  const start = range[1] ? Number(range[1]) : Math.max(0, size - Number(range[2]));
  const end = range[1] && range[2] ? Math.min(Number(range[2]), size - 1) : size - 1;
  if (start > end) {
    headers["content-range"] = `bytes */${size}`;
    headers["content-length"] = "0";
    return new Response(null, { status: 416, headers });
  }
  headers["content-range"] = `bytes ${start}-${end}/${size}`;
  headers["content-length"] = String(end - start + 1);
  return new Response(readRange(sql, id, start, end), { status: 206, headers });
}

export function pruneMedia(sql: Sql, now: number) {
  if (sql.databaseSize <= TARGET.storageBytes) return;
  const old = sql.exec("SELECT id FROM media WHERE created < ? ORDER BY created LIMIT 200", now - KEPT_WHEN_FULL).toArray();
  for (const { id } of old) {
    sql.exec("DELETE FROM media_chunks WHERE id = ?", id);
    sql.exec("DELETE FROM media WHERE id = ?", id);
  }
}
