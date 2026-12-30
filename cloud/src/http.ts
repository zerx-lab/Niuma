/** A refusal with the status and code the client is told, as `{"error", "message"}`. */
export class HttpError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
    readonly extra: Record<string, unknown> = {},
  ) {
    super(message);
  }
}

export const json = (data: unknown, status = 200) => Response.json(data, { status });

export function errorResponse(e: HttpError): Response {
  const response = json({ error: e.code, message: e.message, ...e.extra }, e.status);
  if (typeof e.extra.retry_after === "number") response.headers.set("retry-after", String(e.extra.retry_after));
  return response;
}

export const bad = (message: string) => new HttpError(400, "bad_request", message);
export const notFound = (message = "not found") => new HttpError(404, "not_found", message);

export async function readJson(request: Request): Promise<unknown> {
  try {
    return await request.json();
  } catch {
    throw bad("the body is not JSON");
  }
}

export const hex = (bytes: ArrayBuffer | Uint8Array) =>
  Array.from(new Uint8Array(bytes), (byte) => byte.toString(16).padStart(2, "0")).join("");

export async function sha256hex(data: string | Uint8Array): Promise<string> {
  const bytes = typeof data === "string" ? new TextEncoder().encode(data) : data;
  return hex(await crypto.subtle.digest("SHA-256", bytes));
}

/** Takes as long for a wrong token as for a right one of the same length. */
export function sameString(a: string, b: string): boolean {
  if (a.length !== b.length) return false;
  let difference = 0;
  for (let i = 0; i < a.length; i++) difference |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return difference === 0;
}

export function randomHex(bytes: number): string {
  return hex(crypto.getRandomValues(new Uint8Array(bytes)));
}
