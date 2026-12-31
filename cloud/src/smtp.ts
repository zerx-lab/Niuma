// Enough SMTP over cloudflare:sockets to send one UTF-8 text mail, after Noop's smtp.ts.
//   port 465 → implicit TLS · 587 or secure: false → STARTTLS · localhost with starttls: false → plain (local tests)
import { connect } from "cloudflare:sockets";

export interface SmtpConfig {
  host: string;
  port?: number;
  secure?: boolean;
  starttls?: boolean;
  user?: string;
  pass?: string;
  from?: string;
}

const encoder = new TextEncoder();

function base64(text: string): string {
  let binary = "";
  for (const byte of encoder.encode(text)) binary += String.fromCharCode(byte);
  return btoa(binary);
}

/** The address in `Name <a@b>`. */
const address = (value: string) => value.match(/<([^>]+)>/)?.[1] ?? value.trim();

/** One UTF-8 text mail, headers and body. */
export function mimeMessage(from: string, to: string, subject: string, text: string): string {
  return [
    `From: ${from}`,
    `To: ${to}`,
    `Subject: =?UTF-8?B?${base64(subject)}?=`,
    `Date: ${new Date().toUTCString().replace("GMT", "+0000")}`,
    `Message-ID: <${crypto.randomUUID()}@${address(from).split("@")[1] ?? "niuma"}>`,
    "MIME-Version: 1.0",
    "Content-Type: text/plain; charset=utf-8",
    "Content-Transfer-Encoding: base64",
    "",
    // Base64 lines never start with a dot, so SMTP needs no stuffing.
    ...(base64(text).match(/.{1,76}/g) ?? []),
  ].join("\r\n");
}

class Connection {
  private buffer = "";
  private readonly decoder = new TextDecoder();
  private reader!: ReadableStreamDefaultReader<Uint8Array>;
  private writer!: WritableStreamDefaultWriter<Uint8Array>;

  constructor(socket: Socket) {
    this.attach(socket);
  }

  attach(socket: Socket) {
    this.reader = socket.readable.getReader();
    this.writer = socket.writable.getWriter();
    this.buffer = "";
  }

  release() {
    this.reader.releaseLock();
    this.writer.releaseLock();
  }

  private async line(): Promise<string> {
    for (;;) {
      const end = this.buffer.indexOf("\r\n");
      if (end >= 0) {
        const line = this.buffer.slice(0, end);
        this.buffer = this.buffer.slice(end + 2);
        return line;
      }
      const { value, done } = await this.reader.read();
      if (done) throw new Error("smtp: connection closed");
      this.buffer += this.decoder.decode(value, { stream: true });
    }
  }

  /** Reads a reply, which may span lines (`250-…`), and throws unless it has the code. */
  async reply(code: number): Promise<string[]> {
    const lines: string[] = [];
    let line: string;
    do {
      line = await this.line();
      lines.push(line);
    } while (/^\d{3}-/.test(line));
    if (Number(line.slice(0, 3)) !== code) throw new Error(`smtp: expected ${code}, got ${lines.join(" | ").slice(0, 300)}`);
    return lines;
  }

  send(text: string) {
    return this.writer.write(encoder.encode(`${text}\r\n`));
  }

  async command(text: string, code: number) {
    await this.send(text);
    return this.reply(code);
  }
}

export async function sendMail(config: SmtpConfig, to: string, subject: string, text: string) {
  const port = config.port ?? 465;
  const implicit = config.secure ?? port === 465;
  // Credentials never travel in the clear over the internet.
  const plain = !implicit && config.starttls === false && (config.host === "localhost" || config.host === "127.0.0.1");
  let socket = connect(
    { hostname: config.host, port },
    { secureTransport: implicit ? "on" : plain ? "off" : "starttls", allowHalfOpen: false },
  );
  const connection = new Connection(socket);
  const timer = setTimeout(() => void socket.close().catch(() => {}), 20_000);
  try {
    await connection.reply(220);
    let hello = await connection.command("EHLO niuma", 250);
    if (!implicit && !plain) {
      await connection.command("STARTTLS", 220);
      connection.release();
      socket = socket.startTls();
      connection.attach(socket);
      hello = await connection.command("EHLO niuma", 250);
    }
    if (config.user) {
      const offered = hello.join(" ").toUpperCase();
      if (/AUTH[ =][^\r\n]*PLAIN/.test(offered) && !/AUTH[ =][^\r\n]*LOGIN/.test(offered)) {
        await connection.command(`AUTH PLAIN ${base64(`\0${config.user}\0${config.pass ?? ""}`)}`, 235);
      } else {
        await connection.command("AUTH LOGIN", 334);
        await connection.command(base64(config.user), 334);
        await connection.command(base64(config.pass ?? ""), 235);
      }
    }
    const from = config.from || config.user || `niuma@${config.host}`;
    await connection.command(`MAIL FROM:<${address(from)}>`, 250);
    await connection.command(`RCPT TO:<${address(to)}>`, 250);
    await connection.command("DATA", 354);
    await connection.command(`${mimeMessage(from, to, subject, text)}\r\n.`, 250);
    await connection.send("QUIT").catch(() => {});
  } finally {
    clearTimeout(timer);
    await socket.close().catch(() => {});
  }
}
