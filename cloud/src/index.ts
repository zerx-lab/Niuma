// Niuma's coordination plane, in the owner's own Cloudflare account (free plan): one Durable Object with SQLite holds the
// files, the feed, the inbox, webhook deliveries, status, media and logins. Machines only call out to it.
import { EmailMessage } from "cloudflare:email";
import { DurableObject } from "cloudflare:workers";
import { Core, type SocketTag } from "./core";
import type { Mailer } from "./auth";
import { mimeMessage, sendMail, type SmtpConfig } from "./smtp";

interface Env {
  HUB: DurableObjectNamespace<Hub>;
  HUB_TOKEN?: string;
  HUB_OWNER_EMAIL?: string;
  /** JSON: `{host, port, secure, starttls, user, pass, from}`. */
  HUB_SMTP?: string;
  /** Cloudflare Email Routing; sends only to the account's verified addresses. */
  EMAIL?: SendEmail;
  /** An address on a domain with Email Routing on. */
  HUB_MAIL_FROM?: string;
}

const DAY = 86_400_000;

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const { pathname } = new URL(request.url);
    if (!/^\/(api|media|hook)\//.test(pathname) && pathname !== "/mcp")
      return Response.json({ error: "not_found", message: "not found" }, { status: 404 });
    if (!env.HUB_TOKEN)
      return Response.json({ error: "not_set_up", message: "the HUB_TOKEN secret is not set" }, { status: 500 });
    return env.HUB.get(env.HUB.idFromName("hub")).fetch(request);
  },
};

/** SMTP when it is set up, else Cloudflare's own mail, else none. */
function mailer(env: Env): Mailer | null {
  if (env.HUB_SMTP) {
    try {
      const config = JSON.parse(env.HUB_SMTP) as SmtpConfig;
      if (config.host) return (to, subject, text) => sendMail(config, to, subject, text);
    } catch {
      console.error("HUB_SMTP is not JSON");
    }
  }
  const { EMAIL: email, HUB_MAIL_FROM: from } = env;
  if (!email || !from) return null;
  return async (to, subject, text) => {
    await email.send(new EmailMessage(from, to, mimeMessage(`Niuma <${from}>`, to, subject, text)));
  };
}

export class Hub extends DurableObject<Env> {
  private readonly core: Core;
  private alarmSet = false;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    // Keepalives are answered without waking the object.
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
    this.core = new Core({
      sql: ctx.storage.sql,
      transaction: (work) => ctx.storage.transactionSync(work),
      sockets: (tag) => ctx.getWebSockets(tag),
      now: Date.now,
      later: (ms, work) => void setTimeout(work, ms),
      mail: mailer(env),
      token: env.HUB_TOKEN ?? "",
      ownerEmail: env.HUB_OWNER_EMAIL ?? "",
    });
  }

  async fetch(request: Request): Promise<Response> {
    if (!this.alarmSet) {
      if ((await this.ctx.storage.getAlarm()) === null) await this.ctx.storage.setAlarm(Date.now() + DAY);
      this.alarmSet = true;
    }
    const { pathname } = new URL(request.url);
    if (pathname !== "/api/stream" && pathname !== "/api/host/stream") return this.core.fetch(request);
    const upgrade = await this.core.upgrade(request);
    if (upgrade instanceof Response) return upgrade;
    const [client, server] = Object.values(new WebSocketPair());
    this.ctx.acceptWebSocket(server, [upgrade.tag]);
    this.core.opened(server, upgrade.tag, upgrade.attachment);
    return new Response(null, { status: 101, webSocket: client });
  }

  async alarm() {
    await this.ctx.storage.setAlarm(Date.now() + DAY);
    this.core.alarm();
  }

  private tag(socket: WebSocket): SocketTag {
    return this.ctx.getTags(socket).includes("host") ? "host" : "owner";
  }

  webSocketMessage(socket: WebSocket, message: string | ArrayBuffer) {
    if (typeof message === "string") this.core.message(socket, this.tag(socket), message);
  }

  webSocketClose(socket: WebSocket, code: number) {
    this.core.closed(socket, this.tag(socket));
    // 1005 and 1006 report a close without a code and may not be sent back.
    socket.close(code === 1005 || code === 1006 ? 1000 : code);
  }

  webSocketError(socket: WebSocket) {
    this.core.closed(socket, this.tag(socket));
  }
}
