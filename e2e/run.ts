// The whole system on this machine: the Worker in workerd, `niumad` as its own process, agents that speak ACP v1 and v2
// (`fake-agent`). Nothing leaves the machine and nothing outside a temporary folder is written.
//
//   bun e2e/run.ts          all scenarios
//   bun e2e/run.ts --keep   leaves the temporary folder for a look at it
//   bun e2e/run.ts --serve  stays up afterwards, so that the app can be opened on it, until Ctrl+C
import { $, type Subprocess } from "bun";
import { copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dir, "..");
const base = mkdtempSync(join(tmpdir(), "niuma-e2e-"));
const port = 18_000 + Math.floor(Math.random() * 2_000);
const hub = `http://127.0.0.1:${port}`;
const TOKEN = "e2e-token";
const EMAIL = "me@example.com";
const target = JSON.parse(await $`cargo metadata --format-version 1 --no-deps`.cwd(root).quiet().text()).target_directory;
const niumad = join(target, "debug/niumad");
const agent = join(target, "debug/fake-agent");
const running = new Set<Subprocess>();

type Json = any;

function start(command: string[], options: { cwd?: string; env?: Record<string, string>; log: string }): Subprocess {
  const out = Bun.file(join(base, options.log));
  const child = Bun.spawn(command, {
    cwd: options.cwd,
    env: { ...process.env, ...options.env },
    stdin: "ignore",
    stdout: out,
    stderr: out,
  });
  running.add(child);
  child.exited.then(() => running.delete(child));
  return child;
}

async function until<T>(what: string, probe: () => Promise<T | undefined | false | null>, seconds = 60): Promise<T> {
  const end = Date.now() + seconds * 1000;
  let last: unknown;
  while (Date.now() < end) {
    try {
      const value = await probe();
      if (value) return value;
      last = undefined;
    } catch (error) {
      last = error;
    }
    await Bun.sleep(250);
  }
  throw new Error(`timed out: ${what}${last ? ` (${last})` : ""}`);
}

let session = "";
async function api(method: string, path: string, body?: Json, headers: Record<string, string> = {}): Promise<Json> {
  const response = await fetch(hub + path, {
    method,
    headers: { authorization: `Bearer ${session}`, "content-type": "application/json", ...headers },
    body: body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body),
  });
  const text = await response.text();
  if (!response.ok) throw new Error(`${method} ${path}: ${response.status} ${text}`);
  return text ? JSON.parse(text) : null;
}

function check(condition: unknown, what: string): asserts condition {
  if (!condition) throw new Error(what);
}

const act = (op: Json) => api("POST", "/api/act", op);
const tasks = async (): Promise<Json[]> => (await api("GET", "/api/status")).tasks;
const byTitle = (title: string) => async () => (await tasks()).find((task) => task.title === title);
const inState = (title: string, state: string, seconds = 60) =>
  until(`「${title}」 is ${state}`, async () => (await tasks()).find((t) => t.title === title && t.state === state), seconds);
const feed = async (project: string): Promise<Json[]> =>
  (await api("GET", `/api/feed?project=${project}&limit=100`)).events;
const task = (title: string, fields: Json = {}) =>
  act({ op: "create_task", title, details: title, member: "lead", project: "demo", ...fields });

// ---- agents

const finish = (result: Json) => ({ mcp_call: { server: "niuma", tool: "finish", arguments: result } });
const done = (summary: string) => finish({ status: "done", summary });
const scripts: Record<string, { protocols: string; turns: Json[][] }> = {
  v1: {
    protocols: "1",
    turns: [[{ thought: "想一想" }, { tool: { title: "cat README", kind: "read" } }, { message: "看完了" }, done("v1 做完了")]],
  },
  v2: {
    protocols: "2",
    turns: [[{ plan: [{ content: "第一步", status: "completed" }] }, { message: "好了" }, done("v2 做完了")]],
  },
  asks: {
    protocols: "1,2",
    turns: [
      [finish({ status: "needs_decision", summary: "两种做法", question: "用哪种？", options: ["改配置", "改代码"], recommendation: "改代码" })],
      [{ message: "收到选择" }, done("按选择做完了")],
    ],
  },
  forgets: { protocols: "1", turns: [[{ message: "我好像做完了" }], [done("提醒之后才交结果")]] },
  pushes: { protocols: "2", turns: [[{ permission: { command: "git push origin main" } }, done("推送被拦下")]] },
  slow: { protocols: "2", turns: [[{ message: "开始" }, { sleep_ms: 6000 }, { message: "还在做" }, done("慢任务做完了")]] },
  // Longer than a daemon that stops waits for a turn.
  long: { protocols: "2", turns: [[{ message: "开始" }, { sleep_ms: 120_000 }, done("没有被打断")], [done("接着做完了")]] },
  // The first turn is written when the task is made: it names a time.
  waits: { protocols: "2", turns: [[done("还没写好")]] },
  brain: {
    protocols: "2",
    turns: [[{ message: JSON.stringify({ calls: [{ tool: "create_task", args: { title: "聊天派的活" } }], reply: "这就安排" }) }]],
  },
};

function runtimes() {
  const off = ["claude", "codex", "omp", "gemini", "opencode", "copilot", "qwen", "kimi", "goose", "cursor", "vibe", "amp"];
  const all: Json = Object.fromEntries(off.map((id) => [id, { disabled: true }]));
  mkdirSync(join(base, "agents"), { recursive: true });
  for (const [id, { protocols, turns }] of Object.entries(scripts)) {
    const script = join(base, "agents", `${id}.json`);
    writeFileSync(script, JSON.stringify(turns));
    all[id] = {
      name: id,
      command: [agent],
      env: {
        FAKE_PROTOCOLS: protocols,
        FAKE_SCRIPT: script,
        FAKE_LOG: join(base, "agents", `${id}.log`),
        FAKE_STATE: join(base, "agents", `${id}-state`),
      },
    };
  }
  return all;
}

// ---- machines

const homeOf = (host: string) => join(base, host);
const envOf = (host: string) => ({ NIUMA_HOME: homeOf(host), NIUMA_GH: "/usr/bin/false", NO_COLOR: "1" });
const cli = async (host: string, ...args: string[]) => {
  const child = Bun.spawn([niumad, ...args], { env: { ...process.env, ...envOf(host) }, stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [out, err, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
  check(code === 0, `niumad ${args.join(" ")}: ${out}${err}`);
  return out;
};
const boot = (host: string, env = {}) => start([niumad, "run"], { env: { ...envOf(host), ...env }, log: `${host}.log` });

/** The second machine's own program, which an update replaces. */
const installed = join(base, "bin", "niumad");
const releases = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: (request) => release(new URL(request.url).pathname) });
let archive = new Uint8Array();
let sum = "";
const [arch, os] = [process.arch === "arm64" ? "aarch64" : "x86_64", process.platform === "darwin" ? "apple-darwin" : "unknown-linux-gnu"];
const asset = `niumad-${arch}-${os}.tar.gz`;
const NEXT = "9.8.7";

/** GitHub's answers about the latest release. */
function release(path: string): Response {
  if (path === `/${asset}`) return new Response(archive);
  if (path === "/SHA256SUMS") return new Response(`${sum}  ${asset}\n`);
  const assets = [asset, "SHA256SUMS"].map((name) => ({ name, browser_download_url: `${releases.url}${name}` }));
  return Response.json({ tag_name: `v${NEXT}`, html_url: `${releases.url}`, assets });
}

/** Builds these sources as version `NEXT`, in a workspace that differs in nothing else, and releases that. */
async function publish() {
  const next = join(target, "e2e-next");
  mkdirSync(next, { recursive: true });
  for (const name of ["crates", "src", "templates", "cloud", "assets"])
    if (!existsSync(join(next, name))) symlinkSync(join(root, name), join(next, name));
  const manifest = readFileSync(join(root, "Cargo.toml"), "utf8").replace(/^version = ".*"$/m, `version = "${NEXT}"`);
  writeFileSync(join(next, "Cargo.toml"), manifest);
  copyFileSync(join(root, "Cargo.lock"), join(next, "Cargo.lock"));
  await $`cargo build -p niumad --target-dir ${join(next, "target")}`.cwd(next).quiet();
  const packed = join(base, asset);
  await $`tar -czf ${packed} -C ${join(next, "target/debug")} niumad`.quiet();
  archive = new Uint8Array(readFileSync(packed));
  sum = new Bun.CryptoHasher("sha256").update(archive).digest("hex");
}

const hostNamed = async (name: string): Promise<Json> => (await api("GET", "/api/status")).hosts.find((h: Json) => h.name === name);
const command = (host: string, command: string) => api("POST", "/api/hosts/command", { host, command });

async function world(): Promise<Subprocess> {
  start(
    [
      "bunx", "wrangler", "dev", "--port", String(port), "--persist-to", join(base, "worker"),
      "--var", `HUB_TOKEN:${TOKEN}`, "--var", `HUB_OWNER_EMAIL:${EMAIL}`, "--show-interactive-dev-session=false",
    ],
    { cwd: join(root, "cloud"), log: "worker.log" },
  );
  await until("the Worker answers", async () => (await fetch(`${hub}/api/status`)).status === 401);

  const repo = join(base, "repo");
  await $`git init -q -b main ${repo} && git -C ${repo} -c user.name=e2e -c user.email=e2e@example.com commit -q --allow-empty -m first`.quiet();
  const home = homeOf("main-mac");
  mkdirSync(join(home, "data"), { recursive: true });
  for (const folder of ["agents", "memory", "policies"]) cpSync(join(root, "templates", folder), join(home, "data", folder), { recursive: true });
  writeFileSync(join(home, "niuma.toml"), `hub = "${hub}"\ntoken = "${TOKEN}"\nhost = "main-mac"\nprimary = true\n`);

  session = JSON.parse(await cli("main-mac", "app-session")).session;
  const settings = JSON.parse(readFileSync(join(root, "templates/settings.json"), "utf8"));
  await api("PUT", "/api/settings", {
    ...settings,
    owner: { ...settings.owner, name: "Zero", github: "zero" },
    runtimes: runtimes(),
    runtime_order: ["v2"],
    brain: { runtime: "brain", model: null },
    judge: { enabled: false, runtime: null, model: null },
    rest: { ...settings.rest, windows: [] },
    idle: { ...settings.idle, mode: "off", projects: [] },
    routines: {},
    hosts: { "main-mac": { max_parallel: 4, priority: 0, tags: [] } },
    // What else this computer does must not hold the tasks back.
    resources: { mem_min_pct: 0, mem_low_pct: 0, disk_hard_min_gb: 0, load_mid: 1, load_high: 1 },
  });
  for (const [slug, name, repos] of [["demo", "演示", ["zerx-lab/niuma"]], ["other", "另一个", []]] as const)
    await api("PUT", `/api/projects/${slug}`, { slug, name, repos, folders: { "main-mac": repo }, created: new Date().toISOString() });
  const daemon = boot("main-mac");
  await until("the primary reports itself", async () => (await api("GET", "/api/status")).hosts.length === 1);
  return daemon;
}

// ---- scenarios

let daemon: Subprocess;
let spare: Subprocess;
let secret = "";

async function deliver(id: string, event: string, payload: Json, key = secret) {
  const body = JSON.stringify({
    repository: { full_name: "Zerx-Lab/Niuma", default_branch: "main" },
    sender: { login: "zero", type: "User" },
    ...payload,
  });
  const signature = `sha256=${new Bun.CryptoHasher("sha256", key).update(body).digest("hex")}`;
  const response = await fetch(`${hub}/hook/github`, {
    method: "POST",
    headers: { "content-type": "application/json", "x-github-event": event, "x-github-delivery": id, "x-hub-signature-256": signature },
    body,
  });
  return response.status;
}
const issue = (number: number, title: string, login = "zero", association = "OWNER") => ({
  action: "opened",
  sender: { login, type: "User" },
  issue: {
    number, title, body: "启动就崩", labels: [], state: "open", user: { login, type: "User" },
    author_association: association, html_url: `https://github.com/zerx-lab/niuma/issues/${number}`,
  },
});
/** Turns the owner's switch, and waits until the team follows it. */
async function rest(on: boolean) {
  const settings = await api("GET", "/api/settings");
  const manual = on ? { mode: "rest", until: new Date(Date.now() + 3_600_000).toISOString() } : null;
  await api("PUT", "/api/settings", { ...settings, rest: { ...settings.rest, manual } });
  await until("the team follows the switch", async () => (await api("GET", "/api/status")).rest.resting === on);
}
const issueTasks = async (number: number) => (await tasks()).filter((t) => t.thread_key?.endsWith(`#${number}`));

/** Makes a task that runs on the machine named and no other. */
async function pinned(title: string, host: string, runtime: string) {
  // A rest holds it until it is meant for that machine.
  await rest(true);
  await task(title, { runtime, project: "other" });
  const { id } = await until("the task", byTitle(title));
  await act({ op: "reassign", id, member: null, host, runtime: null });
  await until("it is pinned", async () => (await byTitle(title)())?.host === host);
  await rest(false);
  return id as string;
}

/** Has a task run and another one wait on the second machine while `interrupt` stops its daemon; both go on after it. */
async function across(name: string, interrupt: () => Promise<void>) {
  const [run, wait] = [`${name}时在跑`, `${name}时在等`];
  const due = new Date(Date.now() + 90_000).toISOString();
  const parked = finish({ status: "waiting", summary: "等一下", wait: { reason: "time", on: "到点", until: due } });
  writeFileSync(join(base, "agents", "waits.json"), JSON.stringify([[parked], [done("等到了")]]));
  // One after the other: a busy machine runs a single task at a time.
  await pinned(wait, "spare-box", "waits");
  await inState(wait, "waiting", 60);
  const id = await pinned(run, "spare-box", "long");
  await inState(run, "active", 60);
  await until("the agent is at work", async () => {
    const log = readFileSync(join(base, "agents", "long.log"), "utf8");
    const opened = log.indexOf(`work/${id}`);
    return opened >= 0 && log.includes('"session/prompt"', opened);
  });
  const active = readFileSync(join(homeOf("spare-box"), "data", "tasks", "active", `${id}.md`), "utf8");
  const before = active.match(/^session: (.*)$/m)?.[1];
  check(before, "the running task has a session");
  check((await byTitle(wait)())?.state === "waiting", "the other one still waits");

  await interrupt();
  const [ran, waited] = await Promise.all([inState(run, "done", 150), inState(wait, "done", 150)]);
  check(ran.summary === "接着做完了", `it went on in its session: ${ran.summary}`);
  check(waited.summary === "等到了", `the wait went on in its session: ${waited.summary}`);
  const after = readFileSync(join(homeOf("spare-box"), "data", "tasks", "done", `${id}.md`), "utf8");
  check(after.includes(`session: ${before}`), "the session is the same one");
  check(!/^attempt: [1-9]/m.test(after), "no failed attempt is counted");
}

const scenarios: [string, () => Promise<void>][] = [
  ["ACP v1 and v2 agents each finish a task", async () => {
    await task("用 v1 做", { runtime: "v1" });
    await task("用 v2 做", { runtime: "v2" });
    const [one, two] = await Promise.all([inState("用 v1 做", "done"), inState("用 v2 做", "done")]);
    check(one.summary === "v1 做完了" && two.summary === "v2 做完了", "the summaries come from `finish`");
    await until("the runtimes show the protocol they agreed on", async () => {
      const seen = Object.fromEntries((await api("GET", "/api/status")).runtimes.map((r: Json) => [r.id, r.protocol]));
      return seen.v1 === 1 && seen.v2 === 2;
    });
  }],
  ["the owner reads a task's workspace on its machine", async () => {
    const { id, host } = await inState("用 v2 做", "done");
    const look = (at: Json, machine = host) => api("POST", "/api/look", { host: machine, task: id, look: at });
    const { type, data } = await look({ type: "workspace" });
    check(type === "workspace" && data.kind === "worktree", `it has a worktree: ${JSON.stringify(data)}`);
    check(existsSync(data.path) && !data.kept_until, "it is there, and stays: no remote has its commits");
    writeFileSync(join(data.path, "笔记.md"), "看得到\n");
    const top = await look({ type: "folder", path: "" });
    check(top.data.entries.some((entry: Json) => entry.name === "笔记.md"), "the file is listed");
    const file = await look({ type: "file", path: "笔记.md" });
    check(file.data.text === "看得到\n", "the file can be read");
    check((await look({ type: "file", path: "../../../niuma.toml" })).type === "missing", "nothing outside can");
    check((await look({ type: "workspace" })).data.uncommitted === 1, "the new file counts as not committed");
    const away = await look({ type: "workspace" }, "nobody").catch((error) => String(error));
    check(/503 .*host_offline/.test(away), `a machine that is away is said to be: ${away}`);
  }],
  ["each project has a channel of its own", async () => {
    await task("另一个项目的活", { project: "other", runtime: "v2" });
    await inState("另一个项目的活", "done");
    const [demo, other] = [await feed("demo"), await feed("other")];
    check(demo.some((e) => e.text.includes("v1 做完了")), "the result is in its project's channel");
    check(demo.every((e) => e.project === "demo") && other.length > 0 && other.every((e) => e.project === "other"), "channels do not mix");
  }],
  ["a decision card waits, and the answer goes on in the same session", async () => {
    await task("要拿主意", { runtime: "asks" });
    const card = await until("the card", async () =>
      (await api("GET", "/api/status")).decisions.find((c: Json) => c.question === "用哪种？"));
    check(card.project === "demo", "the card belongs to the project");
    await act({ op: "answer_decision", id: card.id, answer: "B" });
    const closed = await inState("要拿主意", "done");
    check(closed.summary === "按选择做完了", `the second turn finished it, not "${closed.summary}"`);
    const answered = (await feed("demo")).find((e) => e.ref === card.id && e.answered);
    check(answered?.answered.by === "owner" && answered.answered.answer.includes("改代码"), "the feed says how it was answered");
  }],
  ["an agent that forgets to finish is reminded", async () => {
    await task("忘了交结果", { runtime: "forgets" });
    check((await inState("忘了交结果", "done")).summary === "提醒之后才交结果", "the reminder led to a result");
  }],
  ["a push to the default branch is refused", async () => {
    await task("偷偷推送", { runtime: "pushes" });
    const pushed = await inState("偷偷推送", "done");
    const log = readFileSync(join(homeOf("main-mac"), "sessions", `${pushed.id}.jsonl`), "utf8");
    check(/reject/i.test(log), `the permission was refused:\n${log}`);
  }],
  ["a message in a project's channel becomes a task of that project", async () => {
    await api("POST", "/api/messages", { text: "帮我安排一件事", project: "demo", client_id: "m-1" });
    await until("the reply", async () => (await feed("demo")).some((e) => e.text === "这就安排"));
    const made = await until("the task", byTitle("聊天派的活"));
    check(made.project === "demo", `it is in demo, not ${made.project}`);
    await act({ op: "cancel_task", id: made.id, done: false });
  }],
  ["a webhook makes one task, however often it is sent", async () => {
    secret = (await api("POST", "/api/hooks/github/secret", {})).secret;
    check((await deliver("d-1", "issues", issue(7, "崩溃"), "wrong")) === 401, "a wrong signature is refused");
    check((await deliver("d-1", "issues", issue(7, "崩溃"))) < 300, "the delivery is accepted");
    await until("the issue's task", async () => (await issueTasks(7)).length === 1);
    await deliver("d-1", "issues", issue(7, "崩溃"));
    await deliver("d-2", "issues", issue(7, "崩溃"));
    await until("the second delivery is settled", async () => {
      const { deliveries } = await api("GET", "/api/deliveries");
      return deliveries.length === 2 && deliveries.every((row: Json) => row.state !== "queued");
    });
    const made = await issueTasks(7);
    check(made.length === 1 && made[0].project === "demo", "one task, in the repository's project");
  }],
  ["a stranger's issue waits for the owner", async () => {
    await deliver("d-3", "issues", issue(8, "陌生人的 issue", "stranger", "NONE"));
    const made = await until("the proposed task", async () => (await issueTasks(8))[0]);
    check(made.state === "proposed", `it is proposed, not ${made.state}`);
  }],
  ["during a rest only the owner's urgent task runs, and a digest follows", async () => {
    await rest(true);
    await task("平常的活", { runtime: "v2" });
    await task("急活", { runtime: "v2", priority: "urgent" });
    await inState("急活", "done");
    const held = await until("the task", byTitle("平常的活"));
    check(held.state === "inbox" && held.hold?.reason === "rest", `it waits for the rest: ${JSON.stringify(held.hold)}`);
    await deliver("d-4", "issues", issue(9, "休息时来的 issue"));
    const later = await until("the issue's task", async () => (await issueTasks(9))[0]);
    check(later.state === "inbox" && later.hold?.reason === "rest", "a webhook's task waits too");
    await rest(false);
    await inState("平常的活", "done");
    await until("the digest", async () => (await feed("demo")).some((e) => e.kind === "digest"));
  }],
  ["a guest follows, talks to and continues tasks over MCP, but never as the owner", async () => {
    const added = await cli("main-mac", "guest", "add", "codex", "--allow", "steps,talk,answer");
    const token = added.match(/nmg_[0-9a-f]{64}/)?.[0];
    check(token, `the token is shown: ${added}`);
    const use = async (name: string, args: Json = {}): Promise<Json> => {
      const response = await fetch(`${hub}/mcp`, {
        method: "POST",
        headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } }),
      });
      const { result, error } = await response.json() as Json;
      check(result && !result.isError, `${name}: ${JSON.stringify(error ?? result)}`);
      return JSON.parse(result.content[0].text);
    };

    // Finished work: its result, and what the run did.
    const { tasks: [old] } = await use("list_tasks", { query: "用 v2 做", state: "done" });
    check((await use("get_task", { task: old.id })).summary === "v2 做完了", "the result is there");
    const brief = await use("get_steps", { task: old.id });
    check(brief.entries.some((e: Json) => e.text === "好了") && !brief.entries.some((e: Json) => e.type === "prompt"), "steps in short");
    const full = await use("get_steps", { task: old.id, detail: true });
    check(full.entries.some((e: Json) => e.type === "prompt"), "steps in detail");
    check((await use("get_steps", { task: old.id, after: full.next })).entries.length === 0, "nothing follows the last one");

    // New work waits for the owner.
    const made = await use("create_task", { title: "外部提的活", project: "demo" });
    check(made.state === "done" && made.ref, `the task is made in the call: ${JSON.stringify(made)}`);
    check((await use("get_task", { task: made.ref })).state === "proposed", "it waits for approval");
    await act({ op: "approve_task", id: made.ref });
    await inState("外部提的活", "done");

    // A card: the answer continues the task and opens no gate.
    await task("外部来回答", { runtime: "asks" });
    const blocked = await inState("外部来回答", "blocked");
    const { card, next } = await use("get_task", { task: blocked.id });
    check(card?.open && next.includes("answer_decision"), `it says how to go on: ${next}`);
    check((await use("answer_decision", { card: card.id, answer: "A" })).state === "done", "the answer is taken");
    await inState("外部来回答", "done");
    const closed = await use("get_decision", { card: card.id });
    check(closed.answered_by === "guest", `the answer is the guest's: ${closed.answered_by}`);

    // A wait: words end it.
    const due = new Date(Date.now() + 3_600_000).toISOString();
    const parked = finish({ status: "waiting", summary: "等人", wait: { reason: "time", on: "一小时后", until: due } });
    writeFileSync(join(base, "agents", "waits.json"), JSON.stringify([[parked], [done("提前接着做完了")]]));
    await task("外部来催", { runtime: "waits" });
    const waiting = await inState("外部来催", "waiting");
    check((await use("message_task", { task: waiting.id, text: "现在就可以继续" })).state === "done", "the words are taken");
    check((await inState("外部来催", "done")).summary === "提前接着做完了", "it went on at once");

    // The brain's script tries to create a task, which a question may not.
    const chat = async () => (await use("list_tasks", { query: "聊天派的活" })).tasks.length;
    const count = await chat();
    const asked = await use("ask_team", { question: "现在在做什么？" });
    await until("the question is settled", async () => (await use("get_request", { request: asked.request })).state !== "queued");
    check((await chat()) === count, "a question creates nothing");

    await cli("main-mac", "guest", "remove", "codex");
    check(await use("get_status").then(() => false, () => true), "a removed guest is out");
  }],
  ["a killed daemon picks its task up again", async () => {
    await task("中途被杀", { runtime: "slow" });
    await inState("中途被杀", "active");
    await Bun.sleep(1500);
    daemon.kill("SIGKILL");
    await daemon.exited;
    daemon = boot("main-mac");
    await inState("中途被杀", "done", 90);
  }],
  ["a second machine joins and runs what is meant for it", async () => {
    const code = (await cli("main-mac", "login")).match(/：([A-Z2-9]{8})/)?.[1];
    check(code, "niumad login prints a code");
    await cli("spare-box", "join", hub, "--email", EMAIL, "--code", code, "--host", "spare-box");
    mkdirSync(join(base, "bin"));
    copyFileSync(niumad, installed);
    spare = start([installed, "run"], { env: { ...envOf("spare-box"), NIUMA_RELEASES: `${releases.url}latest` }, log: "spare-box.log" });
    await until("both machines report", async () => (await api("GET", "/api/status")).hosts.length === 2, 90);
    const id = await pinned("给第二台机器", "spare-box", "v2");
    await inState("给第二台机器", "done", 90);
    const log = join(homeOf("spare-box"), "sessions", `${id}.jsonl`);
    check(existsSync(log), "it ran on the second machine");
    const file = join(homeOf("spare-box"), "data", "projects", "demo.json");
    await until("the shared files are on it", async () => existsSync(file));
  }],
  ["a machine restarted from the app goes on with its running and waiting tasks", async () => {
    const pid = spare.pid;
    await across("重启", async () => {
      check((await command("spare-box", "restart")).type === "accepted", "it takes the command");
      await until("it says so", async () => (await hostNamed("spare-box")).upkeep.state === "restarting");
      check((await command("spare-box", "update").catch(() => ({ type: "busy" }))).type === "busy", "one command at a time");
      await until("it is back", async () => (await hostNamed("spare-box")).upkeep.state === "ready", 90);
    });
    check(spare.exitCode === null && spare.pid === pid, "it is still the process that was started");
    const away = await command("nobody", "restart").catch((error) => String(error));
    check(/503 .*host_offline/.test(away), `a machine that is away is said to be: ${away}`);
  }],
  ["a download that is not what was released changes nothing", async () => {
    await publish();
    const good = sum;
    sum = "0".repeat(64);
    await command("spare-box", "update");
    const failed = await until("the failure", async () => {
      const { upkeep, version } = await hostNamed("spare-box");
      return upkeep.state === "failed" && { message: upkeep.message, version };
    });
    check(failed.message.includes("校验和") && failed.version !== NEXT, `it says why: ${failed.message}`);
    sum = good;
  }],
  ["a machine updated from the app goes on with its running and waiting tasks", async () => {
    await across("更新", async () => {
      check((await command("spare-box", "update")).type === "accepted", "it takes the command");
      await until("it runs the new version", async () => {
        const { upkeep, version } = await hostNamed("spare-box");
        return version === NEXT && upkeep.state === "ready";
      }, 120);
    });
    check((await $`${installed} --version`.text()).trim() === `niumad ${NEXT}`, "the program was replaced");
    check(!existsSync(join(homeOf("spare-box"), "update.json")) && !existsSync(join(homeOf("spare-box"), "niumad.old")), "nothing is left of the update");
  }],
  ["an updated primary deploys its Worker, and says so when it cannot", async () => {
    const folder = join(base, "wrangler");
    const [log, signedIn] = [join(folder, "log"), join(folder, "signed-in")];
    mkdirSync(folder);
    // Stands in for bun in the Worker's folder only.
    const fake = `#!/bin/sh
case "$PWD" in */main-mac/cloud) ;; *) exec "${process.execPath}" "$@" ;; esac
echo "$*" >> "${log}"
case "$*" in
  "run wrangler whoami"*) [ -e "${signedIn}" ] ;;
  "run wrangler secret list"*) echo '[{"name":"HUB_TOKEN","type":"secret_text"}]' ;;
  "run wrangler deploy") printf 'Deployed niuma triggers (1 sec)\\n  https://niuma.e2e.workers.dev\\n' ;;
esac
`;
    writeFileSync(join(folder, "bun"), fake, { mode: 0o755 });
    const record = join(homeOf("main-mac"), "worker.json");
    const asked = (): string[] => readFileSync(log, "utf8").trim().split("\n");
    daemon.kill("SIGTERM");
    await daemon.exited;
    check(!existsSync(record), "a Worker that this machine did not deploy is left alone");
    writeFileSync(record, JSON.stringify({ hub, digest: "old", version: "0.0.1" }));
    daemon = boot("main-mac", { PATH: `${folder}:${process.env.PATH}` });
    const { upkeep } = await until("the failure", async () => {
      const host = await hostNamed("main-mac");
      return host.upkeep.state === "deploy_failed" && host;
    });
    check(upkeep.message === "没有登录 Cloudflare", `it says why: ${upkeep.message}`);
    check(!asked().includes("run wrangler deploy"), "nothing was deployed");

    writeFileSync(signedIn, "");
    check((await command("main-mac", "restart")).type === "accepted", "a restart tries again");
    await until("the deploy", async () => JSON.parse(readFileSync(record, "utf8")).version !== "0.0.1", 90);
    await until("it is ready", async () => (await hostNamed("main-mac")).upkeep.state === "ready");
    check(!asked().some((line) => /secret put|login/.test(line)), "the secrets stay as they are");

    const before = asked().length;
    await command("main-mac", "restart");
    await until("it restarts", async () => (await hostNamed("main-mac")).upkeep.state === "restarting");
    await until("it is back", async () => (await hostNamed("main-mac")).upkeep.state === "ready", 90);
    await task("部署之后", { runtime: "v2" });
    await inState("部署之后", "done");
    check(asked().length === before, "the same Worker is not deployed twice");
  }],
];

let failed = 0;
try {
  daemon = await world();
  for (const [name, run] of scenarios) {
    const from = Date.now();
    try {
      await run();
      console.log(`ok    ${name} (${((Date.now() - from) / 1000).toFixed(1)}s)`);
    } catch (error) {
      failed += 1;
      console.log(`FAIL  ${name}\n      ${error instanceof Error ? error.message : error}`);
    }
  }
  if (process.argv.includes("--serve")) {
    const home = homeOf("app");
    mkdirSync(home, { recursive: true });
    writeFileSync(join(home, "app.json"), JSON.stringify({ url: hub, session }), { mode: 0o600 });
    console.log(`open the app on it: NIUMA_HOME=${home} cargo run`);
    const { promise, resolve } = Promise.withResolvers<void>();
    process.once("SIGINT", () => resolve()).once("SIGTERM", () => resolve());
    await promise;
  }
} finally {
  for (const child of running) child.kill();
  await Promise.race([Promise.all([...running].map((child) => child.exited)), Bun.sleep(8000)]);
  for (const child of running) child.kill("SIGKILL");
  releases.stop(true);
  if (failed || process.argv.includes("--keep")) console.log(`logs and data: ${base}`);
  else rmSync(base, { recursive: true, force: true });
}
process.exit(failed ? 1 : 0);
