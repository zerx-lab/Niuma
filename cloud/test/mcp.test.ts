import { describe, expect, test } from "bun:test";
import type { InboxItem } from "../src/types";
import { document, MACHINE, World, type Body } from "./harness";

const MODERN = "2026-07-28";
const META = { "io.modelcontextprotocol/protocolVersion": MODERN };

const task = (id: string, state: string, meta: Record<string, unknown> = {}) => ({
  path: `tasks/${state}/${id}.md`,
  base_version: 0,
  content: document(
    {
      id,
      title: `Task ${id}`,
      member: "lead",
      source: "owner",
      created: "2026-12-30T00:00:00Z",
      updated: "2026-12-30T00:00:00Z",
      ...meta,
    },
    "Do it.",
  ),
});

const project = (slug: string) => ({
  path: `projects/${slug}.json`,
  base_version: 0,
  content: JSON.stringify({ slug, name: slug, repos: [], created: "2026-12-30T00:00:00Z" }),
});

const card = (id: string, folder: string, meta: Record<string, unknown> = {}) => ({
  path: `decisions/${folder}/${id}.md`,
  base_version: 0,
  content: document(
    {
      id,
      kind: "decision",
      tasks: ["T-0001"],
      member: "lead",
      created: "2026-12-30T00:00:00Z",
      question: "Merge it?",
      options: ["A: yes", "B: no"],
      shadow: { ruling: "hold", reason: "private" },
      ...meta,
    },
    "Context.",
  ),
});

async function guest(world: World, body: Record<string, unknown> = {}): Promise<string> {
  const token = await world.session();
  const added = await world.call("POST", "/api/guests", { token, body: { name: "codex", ...body } });
  expect(added.status).toBe(200);
  return added.body.token;
}

const rpc = (world: World, token: string, method: string, params: object = {}, headers: Record<string, string> = {}) =>
  world.call("POST", "/mcp", { token, headers, body: { jsonrpc: "2.0", id: 1, method, params } });

/** Calls a tool; its result, or its error as text. */
async function use(world: World, token: string, name: string, args: object = {}): Promise<Body> {
  const { body } = await rpc(world, token, "tools/call", { name, arguments: args });
  if (body.error) return body.error.message;
  const { text } = body.result.content[0];
  return body.result.isError ? text : JSON.parse(text);
}

const inbox = async (world: World, query = "guests=1"): Promise<InboxItem[]> =>
  (await world.machine("GET", `/api/host/inbox?${query}`)).body.items;

const settle = (world: World, id: string, state: "done" | "failed", text: string, ref?: string) =>
  world.machine("POST", "/api/host/events", {
    events: [
      { id: `E-${id}`, client_id: `guest:${id}:${state}`, ts: "2026-12-30T00:00:01Z", from: "hub", kind: "system", text, ref },
    ],
  });

describe("a guest's token", () => {
  test("opens /mcp and nothing else, and no other token opens /mcp", async () => {
    const world = new World();
    const token = await guest(world, { scopes: ["steps", "talk", "answer", "start"] });
    expect((await rpc(world, token, "ping")).status).toBe(200);
    for (const [method, path] of [
      ["GET", "/api/status"],
      ["POST", "/api/act"],
      ["GET", "/api/guests"],
      ["GET", "/api/host/secrets"],
    ])
      expect((await world.call(method, path, { token, body: method === "POST" ? {} : undefined })).status).toBe(401);
    expect((await world.call("GET", `/media/x?token=${token}`)).status).toBe(401);
    for (const other of [MACHINE, await world.session(), "nmg_nope", ""])
      expect((await rpc(world, other, "ping")).status).toBe(401);
  });

  test("ends when it expires or is removed, and is never listed", async () => {
    const world = new World();
    const session = await world.session();
    const short = await guest(world, { days: 1 });
    const long = await guest(world, { name: "other" });
    const { body } = await world.call("GET", "/api/guests", { token: session });
    expect(body.guests.map((g: Body) => [g.name, g.scopes])).toEqual([["codex", ["read"]], ["other", ["read"]]]);
    expect(JSON.stringify(body)).not.toContain("nmg_");
    world.advance(86_400_000);
    expect((await rpc(world, short, "ping")).status).toBe(401);
    expect((await rpc(world, long, "ping")).status).toBe(200);
    expect((await world.call("DELETE", "/api/guests/other", { token: session })).status).toBe(200);
    expect((await rpc(world, long, "ping")).status).toBe(401);
  });

  test("is refused with a bad name, scope or project, and for a taken name", async () => {
    const world = new World();
    const token = await world.session();
    const add = async (body: object) => (await world.call("POST", "/api/guests", { token, body })).status;
    expect(await add({ name: "A b" })).toBe(400);
    expect(await add({ name: "a", scopes: ["all"] })).toBe(400);
    expect(await add({ name: "a", projects: ["nope"] })).toBe(400);
    expect(await add({ name: "a" })).toBe(200);
    expect(await add({ name: "a" })).toBe(409);
  });

  test("may call only so often", async () => {
    const world = new World();
    const token = await guest(world);
    for (let i = 0; i < 60; i++) expect((await rpc(world, token, "ping")).status).toBe(200);
    expect((await rpc(world, token, "ping")).status).toBe(429);
    world.advance(60_000);
    expect((await rpc(world, token, "ping")).status).toBe(200);
  });
});

describe("the protocol", () => {
  const modern = (method: string, name?: string) => ({
    "mcp-protocol-version": MODERN,
    "mcp-method": method,
    ...(name ? { "mcp-name": name } : {}),
  });

  test("older clients start with initialize", async () => {
    const world = new World();
    const token = await guest(world);
    const start = async (protocolVersion: string) =>
      (await rpc(world, token, "initialize", { protocolVersion })).body.result.protocolVersion;
    expect(await start("2025-06-18")).toBe("2025-06-18");
    expect(await start("2024-01-01")).toBe("2025-11-25");
    const note = { jsonrpc: "2.0", method: "notifications/initialized" };
    expect((await world.call("POST", "/mcp", { token, body: note })).status).toBe(202);
    expect((await world.call("GET", "/mcp", { token })).status).toBe(405);
    const { body } = await rpc(world, token, "tools/list");
    expect(body.result.resultType).toBeUndefined();
  });

  test("the stateless revision needs headers that match the body", async () => {
    const world = new World();
    const token = await guest(world);
    const found = await rpc(world, token, "server/discover", { _meta: META }, modern("server/discover"));
    expect(found.body.result).toMatchObject({ resultType: "complete", supportedVersions: [MODERN] });
    const call = { name: "get_status", arguments: {}, _meta: META };
    expect((await rpc(world, token, "tools/call", call, modern("tools/call", "get_status"))).status).toBe(200);
    for (const [params, headers, code] of [
      [call, modern("tools/call", "list_tasks"), -32020],
      [call, modern("tools/list", "get_status"), -32020],
      [call, {}, -32020],
      [{}, { "mcp-protocol-version": "1999-01-01" }, -32022],
    ] as const) {
      const { status, body } = await rpc(world, token, "tools/call", params, headers as Record<string, string>);
      expect([status, body.error.code]).toEqual([400, code]);
    }
    const none = await rpc(world, token, "nope", { _meta: META }, modern("nope"));
    expect([none.status, none.body.error.code]).toEqual([404, -32601]);
  });

  test("what is not a request is refused, and so is a web page", async () => {
    const world = new World();
    const token = await guest(world);
    const send = async (body: unknown) => (await world.call("POST", "/mcp", { token, body })).body.error.code;
    expect(await send(new TextEncoder().encode("{"))).toBe(-32700);
    expect(await send([{ jsonrpc: "2.0", id: 1, method: "ping" }])).toBe(-32600);
    expect((await rpc(world, token, "ping", {}, { origin: "https://evil.example" })).status).toBe(403);
  });
});

describe("what a guest sees", () => {
  test("only the tools its scopes allow", async () => {
    const world = new World();
    const names = async (token: string) =>
      (await rpc(world, token, "tools/list")).body.result.tools.map((tool: Body) => tool.name);
    const reader = await guest(world);
    expect(await names(reader)).not.toContain("create_task");
    expect(await use(world, reader, "create_task", { title: "x" })).toContain("no tool create_task");
    expect(await use(world, reader, "toString")).toContain("no tool toString");
    const talker = await guest(world, { name: "talker", scopes: ["talk"] });
    expect(await names(talker)).toContain("create_task");
    expect(await names(talker)).not.toContain("answer_decision");
  });

  test("only its projects, by every way in", async () => {
    const world = new World();
    await world.commit([
      project("a"),
      project("b"),
      task("T-0001", "done", { project: "a" }),
      task("T-0002", "done", { project: "b" }),
      task("T-0003", "done"),
      card("D-0002", "open", { project: "b" }),
      { path: "reports/a/r.md", base_version: 0, content: "of a" },
      { path: "reports/b/r.md", base_version: 0, content: "of b" },
    ]);
    const token = await guest(world, { projects: ["a"], scopes: ["talk", "answer"] });
    expect((await use(world, token, "list_tasks")).tasks.map((t: Body) => t.id)).toEqual(["T-0001"]);
    expect(await use(world, token, "list_tasks", { project: "b" })).toContain("one of your projects");
    for (const id of ["T-0002", "T-0003", "T-9999"])
      expect(await use(world, token, "get_task", { task: id })).toBe(`not_found: no task ${id}`);
    expect(await use(world, token, "message_task", { task: "T-0002", text: "x" })).toContain("not_found");
    expect(await use(world, token, "get_decision", { card: "D-0002" })).toContain("not_found");
    expect((await use(world, token, "list_reports")).reports.map((r: Body) => r.path)).toEqual(["reports/a/r.md"]);
    expect((await use(world, token, "read_report", { path: "reports/a/r.md" })).content).toBe("of a");
    for (const path of ["reports/b/r.md", "reports/a/../b/r.md", "memory/owner.md"])
      expect(await use(world, token, "read_report", { path })).toContain("not_found");
    expect(await use(world, token, "create_task", { title: "x", project: "b" })).toContain("one of your projects");
    expect(await use(world, token, "ask_team", { question: "what else?" })).toContain("forbidden");
  });

  test("what a blocked task waits for and who can continue it", async () => {
    const world = new World();
    await world.commit([task("T-0001", "blocked", { decision: "D-0001" }), card("D-0001", "open")]);
    const reader = await guest(world);
    const seen = await use(world, reader, "get_task", { task: "T-0001" });
    expect(seen).toMatchObject({ state: "blocked", card: { id: "D-0001", open: true, options: ["A: yes", "B: no"] } });
    expect(seen.next).toBe("It goes on once the owner answers D-0001.");
    // What the judge thinks is the team's own.
    expect(JSON.stringify(seen)).not.toContain("private");
    const answerer = await guest(world, { name: "b", scopes: ["answer"] });
    expect((await use(world, answerer, "get_task", { task: "T-0001" })).next).toContain("answer_decision");
  });

  test("the steps of a run, from the machine that has them", async () => {
    const world = new World();
    await world.commit([task("T-0001", "active", { claimed_by: "a" }), task("T-0002", "inbox")]);
    const token = await guest(world);
    expect(await use(world, token, "get_steps", { task: "T-0002" })).toContain("no machine");
    expect(await use(world, token, "get_steps", { task: "T-0001" })).toContain("host_offline");
    expect(await use(world, token, "get_steps", { task: "T-0001", detail: true })).toContain("forbidden");

    const host = await world.connect("host", MACHINE);
    const answer = async (seen: object, args: object = {}) => {
      const waiting = use(world, token, "get_steps", { task: "T-0001", ...args });
      const [frame] = (await host.next()) as Body[];
      await world.machine("POST", `/api/host/looks/${frame.id}`, seen);
      return [frame.look, await waiting];
    };
    const data = { entries: [], next: "x", more: false, running: true };
    expect(await answer({ type: "transcript", data }, { after: "w", limit: 5 })).toEqual([
      { type: "transcript", after: "w", limit: 5, detail: false },
      { state: "active", ...data },
    ]);
    expect((await answer({ type: "missing" }))[1]).toContain("not_found");
  });
});

describe("what a guest asks for", () => {
  const ready = async (scopes: string[]) => {
    const world = new World();
    await world.commit([task("T-0001", "blocked", { decision: "D-0001" }), card("D-0001", "open")]);
    await inbox(world);
    const token = await guest(world, { scopes });
    return { world, token };
  };

  test("reaches the primary with its name, and the outcome comes back in the call", async () => {
    const { world, token } = await ready(["talk"]);
    const host = await world.connect("host", MACHINE);
    const waiting = use(world, token, "create_task", { title: "Fix it" });
    expect(await host.next()).toEqual([{ type: "inbox" }]);
    const [item] = await inbox(world);
    if (item.type !== "guest") throw new Error(`a ${item.type} came`);
    const request = item.data;
    expect(item).toMatchObject({ data: { guest: "codex", start: false, act: "create_task", title: "Fix it" } });
    await settle(world, request.id, "done", "codex proposed T-0002", "T-0002");
    expect(await waiting).toEqual({
      request: request.id,
      state: "done",
      text: "codex proposed T-0002",
      ref: "T-0002",
      primary_online: true,
    });
  });

  test("is queued when the primary is slow or away, and is found later by its guest only", async () => {
    const { world, token } = await ready(["talk", "start"]);
    const host = await world.connect("host", MACHINE);
    const waiting = use(world, token, "message_task", { task: "T-0001", text: "hi" });
    await host.next();
    world.advance(15_000);
    const { request, state } = await waiting;
    expect(state).toBe("queued");
    const other = await guest(world, { name: "other", scopes: ["talk"] });
    expect(await use(world, other, "get_request", { request })).toContain("not_found");
    await settle(world, request, "failed", "no");
    expect(await use(world, token, "get_request", { request })).toMatchObject({ state: "failed", text: "no", ref: "T-0001" });

    const away = new World();
    await inbox(away);
    away.advance(600_000);
    const late = await guest(away, { scopes: ["talk"] });
    expect(await use(away, late, "ask_team", { question: "?" })).toMatchObject({ state: "queued", primary_online: false });
  });

  test("a card is answered only once and only by who may, and new work is the owner's to pick", async () => {
    const { world, token } = await ready(["answer"]);
    await world.commit([card("D-0002", "closed"), card("P-0001", "open", { kind: "proposals" })]);
    expect(await use(world, token, "answer_decision", { card: "D-0002", answer: "A" })).toContain("closed");
    expect(await use(world, token, "answer_decision", { card: "P-0001", answer: "all" })).toContain("forbidden");
    expect(await use(world, token, "answer_decision", { card: "../x", answer: "A" })).toContain("not_found");
    expect(await use(world, token, "answer_decision", { card: "D-0001", answer: "A", by: "owner" })).toContain("no argument by");
    expect(await inbox(world)).toEqual([]);
  });

  test("never reaches a niumad that cannot read it", async () => {
    const { world, token } = await ready(["talk"]);
    const host = await world.connect("host", MACHINE);
    const waiting = use(world, token, "create_task", { title: "x" });
    await host.next();
    expect(await inbox(world)).toHaveLength(1);
    world.advance(15_000);
    await waiting;
    // It went back to an older version.
    expect(await inbox(world, "after=0")).toEqual([]);
    expect(await use(world, token, "create_task", { title: "y" })).toContain("primary_too_old");
  });
});
