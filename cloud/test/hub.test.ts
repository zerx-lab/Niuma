import { describe, expect, test } from "bun:test";
import type { HubEvent, InboxItem } from "../src/types";
import { document, MACHINE, OWNER, World } from "./harness";

const task = (id: string, meta: Record<string, unknown> = {}, body = "Do it.") =>
  document(
    {
      id,
      title: `Task ${id}`,
      member: "lead",
      source: "owner",
      created: "2026-12-30T00:00:00Z",
      updated: "2026-12-30T00:00:00Z",
      ...meta,
    },
    body,
  );

const ids = (tasks: { id: string }[]) => tasks.map((task) => task.id);

describe("files", () => {
  test("of two claims of one task exactly one wins", async () => {
    const world = new World();
    await world.commit([{ path: "tasks/inbox/T-0001.md", base_version: 0, content: task("T-0001") }]);
    const claim = (host: string) =>
      world.commit(
        [
          { path: "tasks/inbox/T-0001.md", base_version: 1, deleted: true },
          { path: "tasks/active/T-0001.md", base_version: 0, content: task("T-0001", { claimed_by: host }) },
        ],
        host,
      );

    const answers = await Promise.all([claim("b"), claim("c")]);

    expect(answers.map((answer) => answer.status).sort()).toEqual([200, 409]);
    const lost = answers.find((answer) => answer.status === 409)!;
    expect(lost.body.conflicts).toEqual(["tasks/inbox/T-0001.md", "tasks/active/T-0001.md"]);
    const winner = answers[0].status === 200 ? "b" : "c";
    const { body } = await world.call("GET", "/api/tasks", { token: await world.session() });
    expect(body.tasks).toHaveLength(1);
    expect(body.tasks[0]).toMatchObject({ id: "T-0001", state: "active", host: winner });
    const changes = await world.machine("GET", "/api/files/changes?since=0");
    expect(changes.body.files).toContainEqual(
      expect.objectContaining({ path: "tasks/inbox/T-0001.md", deleted: true, content: null }),
    );
  });

  test("a write nudges the other machines, at most once a second", async () => {
    const world = new World();
    const [a, b] = [await world.connect("host", MACHINE, "a"), await world.connect("host", MACHINE, "b")];
    world.advance(5000);

    await world.commit([{ path: "memory/owner.md", base_version: 0, content: "one" }], "a");
    expect(a.take()).toEqual([]);
    expect(b.take()).toEqual([{ type: "files" }]);

    await world.commit([{ path: "memory/owner.md", base_version: 1, content: "two" }], "a");
    await world.commit([{ path: "memory/focus.md", base_version: 0, content: "three" }], "b");
    expect(b.take()).toEqual([]);
    world.advance(1000);
    // Both wrote since the last nudge, so both have something to pull.
    expect(a.take()).toEqual([{ type: "files" }]);
    expect(b.take()).toEqual([{ type: "files" }]);
  });

  test("new settings reach the app and the machines", async () => {
    const world = new World();
    const session = await world.session();
    const owner = await world.connect("owner", session);
    const host = await world.connect("host", MACHINE);

    await world.call("PUT", "/api/settings", { token: session, body: { owner: { language: "en" } } });

    expect(owner.take()).toEqual([{ type: "settings_changed" }]);
    expect(host.take()).toEqual([{ type: "files" }]);
    const settings = await world.call("GET", "/api/settings", { token: session });
    expect(settings.body).toEqual({ owner: { language: "en" } });
  });
});

describe("projects and tasks", () => {
  test("a repository belongs to one project, and a project with open tasks stays", async () => {
    const world = new World();
    const token = await world.session();
    const put = (slug: string, repos: string[]) =>
      world.call("PUT", `/api/projects/${slug}`, { token, body: { slug, name: slug.toUpperCase(), repos } });

    const first = await put("app", ["Acme/App"]);
    expect(first.body.repos).toEqual(["acme/app"]);

    const second = await put("other", ["acme/APP"]);
    expect(second.status).toBe(409);
    expect(second.body).toMatchObject({ error: "repo_taken", project: "app" });
    expect(second.body.message).toContain("APP (app)");
    // Saving a project again keeps its own repositories.
    expect((await put("app", ["acme/app", "acme/lib"])).status).toBe(200);

    await world.commit([{ path: "tasks/inbox/T-0001.md", base_version: 0, content: task("T-0001", { project: "app" }) }]);
    expect((await world.call("DELETE", "/api/projects/app", { token })).status).toBe(409);
    await world.commit([
      { path: "tasks/inbox/T-0001.md", base_version: 1, deleted: true },
      { path: "tasks/done/T-0001.md", base_version: 0, content: task("T-0001", { project: "app" }) },
    ]);
    expect((await world.call("DELETE", "/api/projects/app", { token })).status).toBe(200);
    expect((await world.call("GET", "/api/projects", { token })).body.projects).toEqual([]);
  });

  test("tasks filter by project, state and text, and page by key", async () => {
    const world = new World();
    const token = await world.session();
    const file = (state: string, id: string, minute: number, meta: Record<string, unknown> = {}) => ({
      path: `tasks/${state}/${id}.md`,
      base_version: 0,
      content: task(id, { updated: `2026-12-30T00:0${minute}:00Z`, ...meta }),
    });
    await world.commit([
      file("inbox", "T-0001", 1, { project: "app", title: "Fix the Login page" }),
      file("done", "T-0002", 2, { project: "app" }),
      file("inbox", "T-0003", 3),
      file("done", "T-M0004", 4, { summary: "login works again" }),
    ]);
    const list = async (query: string) => (await world.call("GET", `/api/tasks?${query}`, { token })).body;

    expect(ids((await list("")).tasks)).toEqual(["T-M0004", "T-0003", "T-0002", "T-0001"]);
    expect(ids((await list("project=app")).tasks)).toEqual(["T-0002", "T-0001"]);
    expect(ids((await list("project=")).tasks)).toEqual(["T-M0004", "T-0003"]);
    expect(ids((await list("state=done")).tasks)).toEqual(["T-M0004", "T-0002"]);
    expect(ids((await list("project=app&state=inbox")).tasks)).toEqual(["T-0001"]);
    expect(ids((await list("q=LOGIN")).tasks)).toEqual(["T-M0004", "T-0001"]);

    const page = await list("limit=3");
    expect(ids(page.tasks)).toEqual(["T-M0004", "T-0003", "T-0002"]);
    const rest = await list(`limit=3&before=${encodeURIComponent(page.next)}`);
    expect(ids(rest.tasks)).toEqual(["T-0001"]);
    expect(rest.next).toBeNull();
  });

  test("a task comes with its body, its events, those of its cards, and its subtasks", async () => {
    const world = new World();
    const token = await world.session();
    await world.commit([
      { path: "tasks/blocked/T-0001.md", base_version: 0, content: task("T-0001", { decision: "D-0002" }, "The request.") },
      { path: "tasks/inbox/T-0002.md", base_version: 0, content: task("T-0002", { parent: "T-0001" }) },
      {
        path: "decisions/closed/D-0001.md",
        base_version: 0,
        content: document({ id: "D-0001", tasks: ["T-0001"], question: "Which?" }),
      },
    ]);
    const event = (id: string, ref: string) => ({
      id,
      ts: "2026-12-30T00:00:00Z",
      from: "lead",
      kind: "notice",
      text: id,
      ref,
    });
    await world.machine("POST", "/api/host/events", {
      events: [event("old card", "D-0001"), event("task", "T-0001"), event("other", "T-0002"), event("card", "D-0002")],
    });

    const { body } = await world.call("GET", "/api/tasks/T-0001", { token });

    expect(body.body).toBe("The request.");
    expect(body.events.map((e: HubEvent) => e.id)).toEqual(["old card", "task", "card"]);
    expect(ids(body.children)).toEqual(["T-0002"]);
  });
});

describe("feed and messages", () => {
  test("the feed is filtered by project", async () => {
    const world = new World();
    const token = await world.session();
    const event = (id: string, project?: string) => ({
      id,
      ts: "2026-12-30T00:00:00Z",
      from: "lead",
      kind: "result",
      text: id,
      project,
    });
    const events = [event("e1", "app"), event("e2"), event("e3", "app"), event("e4", "web")];
    await world.machine("POST", "/api/host/events", { events });
    // A retried post adds nothing.
    await world.machine("POST", "/api/host/events", { events });
    const feed = async (query: string) =>
      (await world.call("GET", `/api/feed?${query}`, { token })).body.events.map((e: HubEvent) => e.id);

    expect(await feed("")).toEqual(["e1", "e2", "e3", "e4"]);
    expect(await feed("project=app")).toEqual(["e1", "e3"]);
    expect(await feed("project=")).toEqual(["e2"]);
    expect(await feed("project=app&before=e3")).toEqual(["e1"]);
    expect(await feed("limit=2")).toEqual(["e3", "e4"]);
  });

  test("a resent message is posted once, and an offline primary is said once in ten minutes", async () => {
    const world = new World();
    const token = await world.session();
    await world.commit([{ path: "tasks/inbox/T-0001.md", base_version: 0, content: task("T-0001", { project: "app" }) }]);
    const send = (client_id: string) =>
      world.call("POST", "/api/messages", { token, body: { text: "hello", client_id, reply_to: "T-0001" } });

    const first = await send("c1");
    const again = await send("c1");
    expect(again.body.id).toBe(first.body.id);
    // A reply belongs to the project of its task.
    expect(first.body.project).toBe("app");

    world.advance(9 * 60_000);
    await send("c2");
    world.advance(60_000);
    await send("c3");
    const feed = await world.call("GET", "/api/feed", { token });
    expect(feed.body.events.map((e: HubEvent) => e.kind)).toEqual(["owner", "system", "owner", "owner", "system"]);
    const inbox = await world.machine("GET", "/api/host/inbox?after=0");
    const sent = inbox.body.items.map((item: InboxItem) => (item.type === "message" ? item.data.client_id : item.type));
    expect(sent).toEqual(["c1", "c2", "c3"]);
    const acked = await world.machine("GET", `/api/host/inbox?after=${inbox.body.items[1].seq}`);
    expect(acked.body.items).toHaveLength(1);
  });

  test("an op the daemon could not read is refused", async () => {
    const world = new World();
    const token = await world.session();
    const act = (body: unknown) => world.call("POST", "/api/act", { token, body });

    expect((await act({ op: "set_priority", id: "T-0001", priority: "soon" })).status).toBe(400);
    expect((await act({ op: "create_task", title: "x" })).body).toEqual({ queued: true, host_online: false });
    const inbox = await world.machine("GET", "/api/host/inbox?after=0");
    expect(inbox.body.items).toEqual([
      {
        seq: expect.any(Number),
        type: "op",
        data: {
          op: "create_task",
          title: "x",
          details: "",
          project: null,
          repo: null,
          member: null,
          runtime: null,
          priority: "normal",
          follows: null,
          attachments: [],
        },
      },
    ]);
  });
});

describe("sign-in", () => {
  const verify = (world: World, code: string) =>
    world.call("POST", "/api/auth/verify", { body: { email: OWNER, code } });

  test("a mailed code signs the owner in, once a minute", async () => {
    const world = new World({ mail: true });
    const start = (email: string) => world.call("POST", "/api/auth/start", { body: { email } });

    expect((await start("someone@example.com")).status).toBe(403);
    expect((await start(OWNER)).body).toEqual({ delivery: "email" });
    expect((await start(OWNER)).status).toBe(429);
    const code = /[A-Z2-9]{8}/.exec(world.mails[0].text)![0];
    const signedIn = await verify(world, code.toLowerCase());
    expect((await world.call("GET", "/api/status", { token: signedIn.body.session })).status).toBe(200);
    expect((await verify(world, code)).status).toBe(401);

    await world.call("POST", "/api/auth/logout", { token: signedIn.body.session });
    expect((await world.call("GET", "/api/status", { token: signedIn.body.session })).status).toBe(401);
  });

  test("twenty wrong codes lock the day", async () => {
    const world = new World();
    expect((await world.call("POST", "/api/auth/start", { body: { email: OWNER } })).body).toEqual({ delivery: "cli" });
    const code = async () => (await world.machine("POST", "/api/host/login-code")).body.code as string;

    const statuses: number[] = [];
    for (let i = 0; i < 4; i++) {
      await code();
      for (let attempt = 0; attempt < 5; attempt++) statuses.push((await verify(world, "22222222")).status);
    }
    expect(statuses).toEqual([...Array(19).fill(401), 429]);
    expect((await verify(world, await code())).status).toBe(429);
    world.advance(86_400_000);
    expect((await verify(world, await code())).status).toBe(200);
  });

  test("a code dies after five wrong attempts", async () => {
    const world = new World();
    const { body } = await world.machine("POST", "/api/host/login-code");
    for (let attempt = 0; attempt < 5; attempt++) await verify(world, "22222222");
    expect((await verify(world, body.code)).body.error).toBe("code_expired");
  });
});

describe("looking into a workspace", () => {
  const ask = { host: "a", task: "T-0001", look: { type: "file", path: "src/main.rs" } };

  test("the machine named answers, once", async () => {
    const world = new World();
    const session = await world.session();
    const [host, other] = [await world.connect("host", MACHINE), await world.connect("host", MACHINE, "b")];

    const waiting = world.call("POST", "/api/look", { token: session, body: ask });
    const [frame] = (await host.next()) as { id: string }[];
    expect(other.take()).toEqual([]);
    expect(frame).toEqual({ type: "look", id: frame.id, task: "T-0001", look: ask.look } as never);
    const seen = { type: "file", data: { size: 2, text: "你", cut: false } };
    expect((await world.call("POST", `/api/host/looks/${frame.id}`, { token: session, body: seen })).status).toBe(403);
    expect((await world.machine("POST", `/api/host/looks/${frame.id}`, seen)).status).toBe(200);
    expect(await waiting).toMatchObject({ status: 200, body: seen });
    // A second answer has nobody to go to.
    expect((await world.machine("POST", `/api/host/looks/${frame.id}`, seen)).status).toBe(200);
  });

  test("a machine that is away or silent is an error, not a wait without end", async () => {
    const world = new World();
    const session = await world.session();
    expect(await world.call("POST", "/api/look", { token: session, body: ask })).toMatchObject({
      status: 503,
      body: { error: "host_offline" },
    });
    const host = await world.connect("host", MACHINE);
    const waiting = world.call("POST", "/api/look", { token: session, body: ask });
    await host.next();
    world.advance(20_000);
    expect(await waiting).toMatchObject({ status: 504, body: { error: "host_silent" } });
  });

  test("only the owner looks, and only at what a look can be", async () => {
    const world = new World();
    expect((await world.machine("POST", "/api/look", ask)).status).toBe(403);
    const body = { ...ask, look: { type: "run", path: "x" } };
    expect((await world.call("POST", "/api/look", { token: await world.session(), body })).status).toBe(400);
  });
});

describe("updating and restarting a machine", () => {
  const ask = { host: "a", command: "update" };

  test("only the machine named is told, and its answer comes back", async () => {
    const world = new World();
    const session = await world.session();
    const [host, other] = [await world.connect("host", MACHINE), await world.connect("host", MACHINE, "b")];

    const waiting = world.call("POST", "/api/hosts/command", { token: session, body: ask });
    const [frame] = (await host.next()) as { id: string }[];
    expect(other.take()).toEqual([]);
    expect(frame).toEqual({ type: "command", id: frame.id, command: "update" } as never);
    await world.machine("POST", `/api/host/looks/${frame.id}`, { type: "accepted" });
    expect(await waiting).toMatchObject({ status: 200, body: { type: "accepted" } });
  });

  test("a machine that is away is not told later", async () => {
    const world = new World();
    const session = await world.session();
    expect(await world.call("POST", "/api/hosts/command", { token: session, body: ask })).toMatchObject({
      status: 503,
      body: { error: "host_offline" },
    });
    expect((await world.connect("host", MACHINE)).take()).toEqual([]);
  });

  test("only the owner commands, and nothing but an update or a restart", async () => {
    const world = new World();
    expect((await world.machine("POST", "/api/hosts/command", ask)).status).toBe(403);
    const body = { ...ask, command: "rm" };
    expect((await world.call("POST", "/api/hosts/command", { token: await world.session(), body })).status).toBe(400);
  });
});

describe("watching", () => {
  test("machines hear of the watched set when it changes, and live frames go to watchers only", async () => {
    const world = new World();
    const session = await world.session();
    const host = await world.connect("host", MACHINE);
    const [one, two] = [await world.connect("owner", session), await world.connect("owner", session)];

    world.say(one, { type: "watch", tasks: ["T-0001"] });
    expect(host.take()).toEqual([{ type: "watch", tasks: ["T-0001"] }]);
    world.say(two, { type: "watch", tasks: ["T-0001"] });
    expect(host.take()).toEqual([]);
    world.say(two, { type: "watch", tasks: ["T-0002", "T-0001"] });
    expect(host.take()).toEqual([{ type: "watch", tasks: ["T-0001", "T-0002"] }]);

    const frame = { task: "T-0002", host: "a", reset: false, entries: [] };
    world.say(host, frame);
    expect(one.take()).toEqual([]);
    expect(two.take()).toEqual([{ type: "live", data: frame }]);

    const late = await world.connect("host", MACHINE, "b");
    expect(late.take()).toEqual([{ type: "watch", tasks: ["T-0001", "T-0002"] }]);

    world.disconnect(two);
    expect(host.take()).toEqual([{ type: "watch", tasks: ["T-0001"] }]);
    world.say(one, { type: "watch", tasks: [] });
    expect(host.take()).toEqual([{ type: "watch", tasks: [] }]);
  });
});

describe("secrets and media", () => {
  test("a secret is written by the app and read only by machines", async () => {
    const world = new World();
    const token = await world.session();
    await world.call("PUT", "/api/secrets", { token, body: { name: "API_KEY", value: "sk-very-secret" } });

    expect((await world.call("GET", "/api/secrets", { token })).body).toEqual({ names: ["API_KEY"] });
    expect((await world.call("GET", "/api/host/secrets", { token })).status).toBe(403);
    expect((await world.machine("GET", "/api/host/secrets")).body).toEqual({ secrets: { API_KEY: "sk-very-secret" } });
    const [{ sealed }] = world.sql.exec("SELECT sealed FROM secrets").toArray();
    expect(sealed).not.toContain("sk-very-secret");

    await world.call("PUT", "/api/secrets", { token, body: { name: "API_KEY", value: null } });
    expect((await world.machine("GET", "/api/host/secrets")).body).toEqual({ secrets: {} });
  });

  test("a range across two chunks of a file", async () => {
    const world = new World();
    const token = await world.session();
    const bytes = Uint8Array.from({ length: 2_500_000 }, (_, i) => i % 251);
    const { body } = await world.call("POST", "/api/media?name=clip.mp4", {
      token,
      body: bytes,
      headers: { "content-type": "video/mp4" },
    });

    const range = await world.call("GET", `${body.url}?token=${token}`, {
      headers: { range: "bytes=999998-1000001" },
    });
    expect(range.status).toBe(206);
    expect(range.response.headers.get("content-range")).toBe("bytes 999998-1000001/2500000");
    expect(new Uint8Array(await range.response.arrayBuffer())).toEqual(bytes.slice(999_998, 1_000_002));
    const whole = await world.call("GET", body.url, { token: MACHINE });
    expect(new Uint8Array(await whole.response.arrayBuffer())).toEqual(bytes);
  });
});
