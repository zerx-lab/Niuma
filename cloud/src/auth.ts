// Signing in, after Noop's: only the owner, with a one-time code that is mailed, or shown by `niumad login` when no mail
// sender is set up. Sessions are stored as hashes.
import { object } from "./check";
import { bad, HttpError, randomHex, sameString, sha256hex } from "./http";
import { first, type Kv, type Sql } from "./sql";
import type { Language } from "./types";

/** 31 letters and digits that cannot be misread (no 0/O, 1/I/L): 31^8 ≈ 8.5e11 codes. */
const CODE_ALPHABET = "ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const CODE_LENGTH = 8;
const CODE_TTL = 10 * 60_000;
const CODE_TRIES = 5;
const RESEND = 60_000;
/** Wrong guesses a UTC day, across every code; past it nobody can verify until the next day. */
const FAILS_PER_DAY = 20;
const SESSION_IDLE = 30 * 86_400_000;
const SEEN_EVERY = 3_600_000;

export type Mailer = (to: string, subject: string, text: string) => Promise<void>;

export interface Auth {
  sql: Sql;
  kv: Kv;
  now: () => number;
  /** `HUB_OWNER_EMAIL`, lowercase. */
  owners: string[];
  mail: Mailer | null;
  language: () => Language;
}

interface Code {
  hash: string;
  expires: number;
  attempts: number;
}

export function initAuth(sql: Sql) {
  sql.exec(
    "CREATE TABLE IF NOT EXISTS sessions (id TEXT PRIMARY KEY, label TEXT NOT NULL, created INTEGER NOT NULL, seen INTEGER NOT NULL)",
  );
}

export const emails = (list: string) =>
  list
    .split(",")
    .map((email) => email.trim().toLowerCase())
    .filter(Boolean);

function newCode(): string {
  let code = "";
  const byte = new Uint8Array(1);
  while (code.length < CODE_LENGTH) {
    // Bytes of 248 (8 × 31) and up are drawn again, so every character is as likely.
    crypto.getRandomValues(byte);
    if (byte[0] < 248) code += CODE_ALPHABET[byte[0] % CODE_ALPHABET.length];
  }
  return code;
}

function failures(auth: Auth): { day: string; n: number } {
  const day = new Date(auth.now()).toISOString().slice(0, 10);
  const stored = JSON.parse(auth.kv.get("login_fails") ?? "null") as { day: string; n: number } | null;
  return stored?.day === day ? stored : { day, n: 0 };
}

function refuseLocked(auth: Auth) {
  if (failures(auth).n >= FAILS_PER_DAY)
    throw new HttpError(429, "locked", "too many wrong codes today; signing in is locked until 00:00 UTC");
}

function saveCode(auth: Auth, hash: string) {
  auth.kv.set("code", JSON.stringify({ hash, expires: auth.now() + CODE_TTL, attempts: 0 } satisfies Code));
}

function ownerEmail(auth: Auth, value: unknown): string {
  const email = typeof value === "string" ? value.trim().toLowerCase() : "";
  if (!email) throw bad("an email address is needed");
  if (!auth.owners.includes(email)) throw new HttpError(403, "not_owner", "this address may not sign in");
  return email;
}

/** `POST /api/auth/start` */
export async function startLogin(auth: Auth, body: unknown): Promise<{ delivery: "email" | "cli" }> {
  const email = ownerEmail(auth, object(body, "the body").email);
  // Without mail the code is made by `niumad login`; making one here would only replace that one.
  if (!auth.mail) return { delivery: "cli" };
  const code = newCode();
  const hash = await sha256hex(code);
  // No await from here to the writes, so two requests cannot both pass.
  refuseLocked(auth);
  const wait = Number(auth.kv.get("code_sent") ?? 0) + RESEND - auth.now();
  if (wait > 0)
    throw new HttpError(429, "too_soon", "wait a minute before asking for another code", {
      retry_after: Math.ceil(wait / 1000),
    });
  auth.kv.set("code_sent", String(auth.now()));
  saveCode(auth, hash);
  const zh = auth.language() === "zh";
  try {
    await auth.mail(
      email,
      zh ? "Niuma 登录验证码" : "Niuma sign-in code",
      zh
        ? `验证码：${code}\n\n10 分钟内有效。如果不是你本人在登录，忽略这封邮件即可。`
        : `Your code: ${code}\n\nIt works for 10 minutes. If you did not ask for it, ignore this mail.`,
    );
  } catch (error) {
    console.error(`sign-in mail: ${error}`);
    auth.kv.delete("code");
    auth.kv.delete("code_sent");
    throw new HttpError(502, "mail_failed", "the code could not be mailed; try again later");
  }
  return { delivery: "email" };
}

/** `POST /api/host/login-code` */
export async function loginCode(auth: Auth): Promise<{ code: string }> {
  const code = newCode();
  saveCode(auth, await sha256hex(code));
  return { code };
}

/** `POST /api/auth/verify` */
export async function verifyLogin(auth: Auth, body: unknown): Promise<{ session: string }> {
  const { email, code } = object(body, "the body");
  ownerEmail(auth, email);
  // Case, spaces and dashes do not matter when typing it.
  const hash = await sha256hex(typeof code === "string" ? code.toUpperCase().replace(/[\s-]/g, "") : "");
  refuseLocked(auth);
  const stored = JSON.parse(auth.kv.get("code") ?? "null") as Code | null;
  if (!stored || stored.expires <= auth.now() || stored.attempts >= CODE_TRIES)
    throw new HttpError(401, "code_expired", "the code no longer works; ask for a new one");
  if (!sameString(hash, stored.hash)) {
    auth.kv.set("code", JSON.stringify({ ...stored, attempts: stored.attempts + 1 }));
    const { day, n } = failures(auth);
    auth.kv.set("login_fails", JSON.stringify({ day, n: n + 1 }));
    refuseLocked(auth);
    throw new HttpError(401, "wrong_code", "that is not the code");
  }
  auth.kv.delete("code");
  return newSession(auth, "app");
}

export async function newSession(auth: Auth, label: string): Promise<{ session: string }> {
  const session = randomHex(32);
  const id = await sha256hex(session);
  auth.sql.exec(
    "INSERT INTO sessions (id, label, created, seen) VALUES (?, ?, ?, ?)",
    id,
    label.slice(0, 200),
    auth.now(),
    auth.now(),
  );
  return { session };
}

/** The id of the session a token opens; one left unused for 30 days is gone. */
export async function sessionId(auth: Auth, token: string): Promise<string | null> {
  if (!/^[0-9a-f]{64}$/.test(token)) return null;
  const id = await sha256hex(token);
  const row = first(auth.sql, "SELECT seen FROM sessions WHERE id = ?", id);
  if (!row) return null;
  const idle = auth.now() - Number(row.seen);
  if (idle > SESSION_IDLE) {
    endSession(auth.sql, id);
    return null;
  }
  if (idle > SEEN_EVERY) auth.sql.exec("UPDATE sessions SET seen = ? WHERE id = ?", auth.now(), id);
  return id;
}

export function endSession(sql: Sql, id: string) {
  sql.exec("DELETE FROM sessions WHERE id = ?", id);
}

export function pruneSessions(sql: Sql, now: number) {
  sql.exec("DELETE FROM sessions WHERE seen < ?", now - SESSION_IDLE);
}
