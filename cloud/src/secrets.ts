// The team's shared secrets (API keys the runtimes need), after Noop's secrets.ts. Kept in the Worker, never in the data
// folder, sealed with AES-GCM under a key derived from HUB_TOKEN. The app writes and lists names; only machines read
// values, so a lost or hijacked session cannot take the keys out.
import { object } from "./check";
import { b64decode, b64encode } from "./files";
import { bad } from "./http";
import { first, type Sql } from "./sql";

const SECRET_NAME = /^[A-Za-z_][A-Za-z0-9_]{0,63}$/;
const SECRET_MAX = 8192;

export function initSecrets(sql: Sql) {
  sql.exec("CREATE TABLE IF NOT EXISTS secrets (name TEXT PRIMARY KEY, sealed TEXT NOT NULL, updated INTEGER NOT NULL)");
}

async function keyFor(token: string) {
  const raw = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(`niuma-secrets:v1:${token}`));
  return crypto.subtle.importKey("raw", raw, "AES-GCM", false, ["encrypt", "decrypt"]);
}

/** `iv.ciphertext`, both base64. The name is authenticated too, so a value cannot be moved to another name. */
async function seal(token: string, name: string, value: string): Promise<string> {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const sealed = await crypto.subtle.encrypt(
    { name: "AES-GCM", iv, additionalData: new TextEncoder().encode(name) },
    await keyFor(token),
    new TextEncoder().encode(value),
  );
  return `${b64encode(iv)}.${b64encode(new Uint8Array(sealed))}`;
}

/** `null` when it does not open: HUB_TOKEN changed since it was saved, or the row was altered. */
async function unseal(token: string, name: string, sealed: string): Promise<string | null> {
  const [iv, data] = sealed.split(".");
  try {
    const value = await crypto.subtle.decrypt(
      { name: "AES-GCM", iv: b64decode(iv), additionalData: new TextEncoder().encode(name) },
      await keyFor(token),
      b64decode(data),
    );
    return new TextDecoder().decode(value);
  } catch {
    return null;
  }
}

export function secretNames(sql: Sql): string[] {
  return sql
    .exec("SELECT name FROM secrets ORDER BY name")
    .toArray()
    .map((row) => row.name as string);
}

export async function secretValues(sql: Sql, token: string): Promise<Record<string, string>> {
  const values: Record<string, string> = {};
  for (const row of sql.exec("SELECT name, sealed FROM secrets").toArray()) {
    const value = await unseal(token, row.name as string, row.sealed as string);
    if (value !== null) values[row.name as string] = value;
  }
  return values;
}

/** The body of `PUT /api/secrets`; a `null` or empty value deletes. */
export async function putSecret(sql: Sql, token: string, body: unknown, now: number) {
  const { name, value } = object(body, "the secret");
  if (typeof name !== "string" || !SECRET_NAME.test(name))
    throw bad("a name is letters, digits and _, not starting with a digit");
  if (value === null || value === "") {
    if (first(sql, "SELECT 1 AS found FROM secrets WHERE name = ?", name)) sql.exec("DELETE FROM secrets WHERE name = ?", name);
    return;
  }
  if (typeof value !== "string" || value.length > SECRET_MAX) throw bad(`a value is a string up to ${SECRET_MAX} characters`);
  const sealed = await seal(token, name, value);
  sql.exec("INSERT OR REPLACE INTO secrets (name, sealed, updated) VALUES (?, ?, ?)", name, sealed, now);
}
