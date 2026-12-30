import { Database } from "bun:sqlite";
import { describe, expect, test } from "bun:test";
import { createHmac } from "node:crypto";
import { Hooks } from "../src/hooks";
import { HttpError, errorResponse } from "../src/http";
import type { Sql, SqlRow } from "../src/sql";
import type { Delivery, DeliveryView, Hook, OwnerFrame, Project, WebhookPolicy } from "../src/types";

const ORIGIN = "https://niuma.example";
const START = Date.parse("2026-12-30T08:00:00Z");
const HOUR = 3_600_000;
const DAY = 24 * HOUR;
const CUT_NOTE = "\n\n[cut: the text was longer than 64 KB]";

/** The JSON of an answer, unchecked: the assertions are what check it. */
type Body = any;

/** `SqlStorage` as far as the hub uses it. */
function database(): Sql {
  const db = new Database(":memory:");
  return {
    exec(query, ...bindings) {
      const rows = db.query(query).all(...(bindings as (string | number | null)[])) as SqlRow[];
      return { toArray: () => rows };
    },
    databaseSize: 0,
  };
}

function project(policy: Partial<WebhookPolicy> = {}, fields: Partial<Project> = {}): Project {
  return {
    slug: "app",
    name: "App",
    goal: "",
    color: 0,
    repos: ["acme/app"],
    folders: {},
    runtimes: [],
    checks: [],
    webhooks: {
      enabled: true,
      issues: true,
      reviews: false,
      follow_ups: true,
      ci: true,
      labels: [],
      public: "propose",
      ...policy,
    },
    order: 0,
    archived: false,
    created: "2026-01-01T00:00:00Z",
    ...fields,
  };
}

/** The hub turns a thrown `HttpError` into its answer; so do the tests. */
async function answer(call: Promise<Response | null>): Promise<{ status: number; body: Body; headers: Headers }> {
  const response = await call.catch((error) => {
    if (error instanceof HttpError) return errorResponse(error);
    throw error;
  });
  if (!response) throw new Error("not a route of hooks");
  // Unchecked: the assertions are what check it.
  const body = (await response.json()) as Body;
  return { status: response.status, body, headers: response.headers };
}

function setup(projects: Project[] = [project()]) {
  const clock = { now: START };
  const inbox: Delivery[] = [];
  const frames: OwnerFrame[] = [];
  const kv = new Map<string, string>();
  const sql = database();
  const hooks = new Hooks({
    sql,
    origin: () => ORIGIN,
    hubToken: "hub-token",
    projects: () => projects,
    pushInbox: (kind) => {
      if (kind.type === "delivery") inbox.push(kind.data);
    },
    toOwners: (frame) => frames.push(frame),
    kv: {
      get: (key) => kv.get(key) ?? null,
      set: (key, value) => void kv.set(key, value),
      delete: (key) => void kv.delete(key),
    },
    now: () => clock.now,
  });
  const api = (method: string, path: string, body?: unknown, who: "client" | "machine" = "client") => {
    const request = new Request(ORIGIN + path, {
      method,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    return answer(hooks.api(request, new URL(request.url), who));
  };
  const post = (path: string, body: BodyInit, headers: Record<string, string> = {}) => {
    const request = new Request(ORIGIN + path, { method: "POST", body, headers });
    return answer(hooks.receive(request, new URL(request.url).pathname));
  };
  const secret = async (): Promise<string> => (await api("POST", "/api/hooks/github/secret")).body.secret;
  const createHook = async (fields: Partial<Hook> = {}) =>
    (await api("POST", "/api/hooks", { id: "ci", name: "CI", instructions: "look", ...fields })).body;
  /** Sends a GitHub event signed with a fresh secret. */
  const deliver = async (event: string, payload: unknown) => {
    const body = JSON.stringify(payload);
    return post("/hook/github", body, githubHeaders(await secret(), body, event));
  };
  return { hooks, clock, inbox, frames, kv, sql, api, post, secret, createHook, deliver };
}

const sign = (secret: string, body: string) => createHmac("sha256", secret).update(body).digest("hex");

function githubHeaders(secret: string, body: string, event: string, delivery = "d-1"): Record<string, string> {
  return {
    "content-type": "application/json",
    "x-github-event": event,
    "x-github-delivery": delivery,
    "x-hub-signature-256": `sha256=${sign(secret, body)}`,
  };
}

function forgejoHeaders(secret: string, body: string, event: string, delivery = "f-1"): Record<string, string> {
  return {
    "content-type": "application/json",
    "x-forgejo-event": event,
    "x-forgejo-delivery": delivery,
    "x-forgejo-signature": sign(secret, body),
  };
}

const repository = { full_name: "Acme/App", default_branch: "main", private: true };
const sender = { login: "ann", type: "User", avatar_url: "https://example.com/ann.png" };

function issue(fields: Record<string, unknown> = {}) {
  return {
    action: "opened",
    repository,
    sender,
    issue: { number: 7, title: "Broken", body: "It breaks.", labels: [{ name: "bug", color: "f00" }], state: "open" },
    ...fields,
  };
}

describe("signatures", () => {
  const forges = [
    ["GitHub", githubHeaders, "x-hub-signature-256", "github"],
    ["Forgejo", forgejoHeaders, "x-forgejo-signature", "forgejo"],
  ] as const;

  for (const [forge, headersOf, signatureHeader, source] of forges) {
    test(`${forge}: only the right signature over the sent bytes is accepted`, async () => {
      const env = setup();
      const secret = await env.secret();
      const body = JSON.stringify(issue());
      const headers = headersOf(secret, body, "issues");
      const { [signatureHeader]: _, ...unsigned } = headers;

      expect((await env.post("/hook/github", body, unsigned)).status).toBe(401);
      expect((await env.post("/hook/github", body, headersOf("wrong", body, "issues"))).status).toBe(401);
      expect((await env.post("/hook/github", body.replace("breaks", "braeks"), headers)).status).toBe(401);
      expect((await env.post("/hook/github", body, { ...headers, [signatureHeader]: "sha256=zz" })).status).toBe(401);
      expect(env.inbox).toEqual([]);

      expect(await env.post("/hook/github", body, headers)).toMatchObject({ status: 202, body: { state: "queued" } });
      expect(env.inbox).toHaveLength(1);
      expect(env.inbox[0]).toMatchObject({ source, event: "issues.opened", repo: "Acme/App" });
      expect(env.inbox[0]!.hook).toBeUndefined();
      expect((await env.api("GET", "/api/deliveries")).body.deliveries[0]!.source).toBe(source);
    });
  }

  test("Gitea is a Forgejo, also when it sends GitHub's headers along", async () => {
    const env = setup();
    const secret = await env.secret();
    const body = JSON.stringify(issue());
    const got = await env.post("/hook/github", body, {
      ...githubHeaders(secret, body, "issues"),
      "x-gitea-event": "issues",
      "x-gitea-delivery": "d-1",
      "x-gitea-signature": sign(secret, body),
    });
    expect(got.body).toEqual({ state: "queued" });
    expect(env.inbox[0]!.source).toBe("forgejo");
  });

  test("nothing is accepted before a secret is made", async () => {
    const env = setup();
    const body = JSON.stringify(issue());
    expect((await env.post("/hook/github", body, githubHeaders("", body, "issues"))).status).toBe(401);
  });

  test("the previous secret stays valid for 24 hours", async () => {
    const env = setup();
    const old = await env.secret();
    const fresh = await env.secret();
    expect(fresh).not.toBe(old);
    const body = JSON.stringify(issue());
    const send = (secret: string, id: string) => env.post("/hook/github", body, githubHeaders(secret, body, "issues", id));

    env.clock.now = START + DAY - 1;
    expect((await send(old, "a")).status).toBe(202);
    expect((await send(fresh, "b")).status).toBe(202);
    env.clock.now = START + DAY;
    expect((await send(old, "c")).status).toBe(401);
    expect((await send(fresh, "d")).status).toBe(202);
  });

  test("the secret is not stored in the clear", async () => {
    const env = setup();
    const secret = await env.secret();
    expect([...env.kv.values()].join()).not.toContain(secret);
  });
});

describe("what is stored", () => {
  test("a resent delivery answers duplicate and reaches the primary once", async () => {
    const env = setup();
    const secret = await env.secret();
    const body = JSON.stringify(issue());
    const headers = githubHeaders(secret, body, "issues");
    expect((await env.post("/hook/github", body, headers)).body).toEqual({ state: "queued" });
    expect(await env.post("/hook/github", body, headers)).toMatchObject({ status: 202, body: { state: "duplicate" } });
    expect(env.inbox).toHaveLength(1);
    expect(env.frames).toHaveLength(1);
  });

  test("only the fields a router reads are kept", async () => {
    const env = setup();
    await env.deliver("issues", issue());
    expect(env.inbox[0]!.payload).toEqual({
      action: "opened",
      repository: { full_name: "Acme/App", default_branch: "main" },
      sender: { login: "ann", type: "User" },
      issue: { number: 7, title: "Broken", body: "It breaks.", labels: [{ name: "bug" }], state: "open" },
    });
  });

  test("ping answers 200 and stores nothing", async () => {
    const env = setup();
    expect((await env.deliver("ping", { zen: "Keep it simple." })).status).toBe(200);
    expect((await env.api("GET", "/api/deliveries")).body.deliveries).toEqual([]);
  });

  const ignored: [string, Project[], string, unknown][] = [
    ["a repository no project names", [project()], "issues", issue({ repository: { full_name: "acme/other" } })],
    ["an archived project", [project({}, { archived: true })], "issues", issue()],
    ["a project with webhooks off", [project({ enabled: false })], "issues", issue()],
    ["an event outside the table", [project()], "push", { repository, sender }],
    ["an action outside the table", [project()], "issues", issue({ action: "edited" })],
    ["a label without a filter", [project()], "issues", issue({ action: "labeled", label: { name: "bug" } })],
    [
      "a label the filter does not name",
      [project({ labels: ["agent"] })],
      "issues",
      issue({ action: "labeled", label: { name: "bug" } }),
    ],
    [
      "the team's own comment",
      [project()],
      "issue_comment",
      { action: "created", repository, sender, issue: { number: 7 }, comment: { body: "Done.\n<!-- niuma:T-0001 -->" } },
    ],
    ["a bot", [project()], "issues", issue({ sender: { login: "renovate[bot]", type: "Bot" } })],
  ];
  for (const [what, projects, event, payload] of ignored) {
    test(`${what} is ignored`, async () => {
      const env = setup(projects);
      expect(await env.deliver(event, payload)).toMatchObject({ status: 202, body: { state: "ignored" } });
      expect(env.inbox).toEqual([]);
      expect((await env.api("GET", "/api/deliveries")).body.deliveries).toEqual([]);
    });
  }

  test("a label the filter names passes, whatever its case", async () => {
    const env = setup([project({ labels: ["Agent"] })]);
    await env.deliver("issues", issue({ action: "labeled", label: { name: "agent" } }));
    expect(env.inbox[0]!.event).toBe("issues.labeled");
  });

  test("CI results are kept although a bot sends them and they quote the team", async () => {
    const env = setup();
    await env.deliver("workflow_run", {
      action: "completed",
      repository,
      sender: { login: "github-actions[bot]", type: "Bot" },
      workflow_run: { id: 1, name: "test", conclusion: "failure", head_branch: "main", display_title: "<!-- niuma:" },
    });
    expect(env.inbox[0]!.event).toBe("workflow_run.completed");
  });

  test("merging the team's own pull request is kept, so its task closes", async () => {
    const env = setup();
    await env.deliver("pull_request", {
      action: "closed",
      repository,
      sender,
      pull_request: { number: 8, body: "Fixes it.\n<!-- niuma:T-0001 -->", merged: true, head: { ref: "niuma/T-0001" } },
    });
    expect(env.inbox[0]!.payload).toMatchObject({ pull_request: { merged: true, head: { ref: "niuma/T-0001" } } });
  });

  test("Forgejo's events and label action take GitHub's names", async () => {
    const env = setup([project({ labels: ["bug"] })]);
    const secret = await env.secret();
    const send = (event: string, payload: unknown, id: string) => {
      const body = JSON.stringify(payload);
      return env.post("/hook/github", body, forgejoHeaders(secret, body, event, id));
    };
    const review = { type: "pull_request_review_rejected", content: "Not yet." };
    await send("pull_request_rejected", { action: "reviewed", repository, sender, pull_request: { number: 8 }, review }, "1");
    await send("issues", issue({ action: "label_updated" }), "2");
    await send("action_run_failure", { action: "failure", run: { repository, workflow_id: "ci.yml", prettyref: "main" } }, "3");

    expect(env.inbox.map((d) => d.event)).toEqual([
      "pull_request_review.submitted",
      "issues.labeled",
      "workflow_run.completed",
    ]);
    expect(env.inbox[0]!.payload).toMatchObject({
      review: { body: "Not yet.", state: "changes_requested", user: { login: "ann" } },
    });
    expect(env.inbox[2]!.payload).toMatchObject({
      workflow_run: { name: "ci.yml", conclusion: "failure", head_branch: "main" },
    });
  });

  test("a form-encoded body is verified as sent and read from `payload`", async () => {
    const env = setup();
    const secret = await env.secret();
    const body = new URLSearchParams({ payload: JSON.stringify(issue()) }).toString();
    const got = await env.post("/hook/github", body, {
      ...githubHeaders(secret, body, "issues"),
      "content-type": "application/x-www-form-urlencoded",
    });
    expect(got.body).toEqual({ state: "queued" });
    expect(env.inbox[0]!.payload).toMatchObject({ issue: { number: 7, title: "Broken" } });
  });

  test("a long text is cut between characters, with a note", async () => {
    const env = setup();
    // One byte, then four per character: the limit falls inside one.
    const long = "a" + "😀".repeat(20_000);
    await env.deliver("issues", issue({ issue: { number: 7, title: "Long", body: long } }));
    expect(env.inbox[0]!.payload).toMatchObject({ issue: { body: "a" + "😀".repeat(16_383) + CUT_NOTE } });
  });

  test("a body over 5 MB is refused while it is read", async () => {
    const env = setup();
    let sent = 0;
    // A stream has no Content-Length to go by.
    const endless = new ReadableStream<Uint8Array>({
      pull(controller) {
        sent++;
        controller.enqueue(new Uint8Array(1024 * 1024));
      },
    });
    const got = await env.post("/hook/github", endless, { "x-hub-signature-256": `sha256=${"0".repeat(64)}` });
    expect(got.status).toBe(413);
    expect(sent).toBeLessThan(10);
  });

  test("past 600 an hour it answers 429 until the oldest is an hour old", async () => {
    const env = setup();
    const { token } = await env.createHook();
    const send = (id: string) => env.post("/hook/ci", "x", { authorization: `Bearer ${token}`, "x-delivery-id": id });
    for (let i = 0; i < 600; i++) expect((await send(String(i))).status).toBe(202);

    env.clock.now = START + HOUR - 30_000;
    const refused = await send("600");
    expect(refused.status).toBe(429);
    expect(refused.headers.get("retry-after")).toBe("30");
    // A known delivery is still answered as such.
    expect((await send("0")).body).toEqual({ state: "duplicate" });
    expect(env.inbox).toHaveLength(600);

    env.clock.now = START + HOUR;
    expect((await send("600")).body).toEqual({ state: "queued" });
  });
});

describe("generic hooks", () => {
  test("take the token as a bearer token or in the query", async () => {
    const env = setup();
    const { token, url } = await env.createHook();
    expect(url).toBe(`${ORIGIN}/hook/ci`);

    expect((await env.post("/hook/ci", '{"n":1}', { authorization: `Bearer ${token}` })).status).toBe(202);
    expect((await env.post(`/hook/ci?token=${token}`, "disk full", { "content-type": "text/plain" })).status).toBe(202);
    expect((await env.post("/hook/ci", "x")).status).toBe(401);
    expect((await env.post("/hook/ci?token=nope", "x")).status).toBe(401);

    expect(env.inbox.map((d) => d.payload)).toEqual([{ n: 1 }, { text: "disk full" }]);
    expect(env.inbox[0]).toMatchObject({ source: "ci", event: "", repo: null });
    expect(env.inbox[0]!.hook).toEqual({
      id: "ci",
      name: "CI",
      project: null,
      member: null,
      priority: "normal",
      instructions: "look",
      disabled: false,
    });
    const stored = env.sql.exec("SELECT token_hash FROM hooks").toArray()[0]!;
    expect(stored.token_hash).not.toBe(token);
  });

  test("keep a long body as cut text", async () => {
    const env = setup();
    const { token } = await env.createHook();
    const sent = JSON.stringify({ log: "x".repeat(70_000) });
    await env.post(`/hook/ci?token=${token}`, sent);
    expect(env.inbox[0]!.payload).toEqual({ text: sent.slice(0, 64 * 1024) + CUT_NOTE });
  });

  test("the same body is a duplicate within its minute only", async () => {
    const env = setup();
    const { token } = await env.createHook();
    const send = () => env.post(`/hook/ci?token=${token}`, "down");
    expect((await send()).body).toEqual({ state: "queued" });
    expect((await send()).body).toEqual({ state: "duplicate" });
    env.clock.now += 60_000;
    expect((await send()).body).toEqual({ state: "queued" });
  });

  test("two hooks may use the same delivery id", async () => {
    const env = setup();
    const one = await env.createHook();
    const two = await env.createHook({ id: "alerts" });
    const send = (id: string, token: string) =>
      env.post(`/hook/${id}?token=${token}`, "x", { "idempotency-key": "42" });
    expect((await send("ci", one.token)).body).toEqual({ state: "queued" });
    expect((await send("alerts", two.token)).body).toEqual({ state: "queued" });
  });

  test("a disabled hook and an unknown one answer alike", async () => {
    const env = setup();
    const { hook, token } = await env.createHook();
    await env.api("PUT", "/api/hooks/ci", { ...hook, disabled: true });
    const disabled = await env.post(`/hook/ci?token=${token}`, "x");
    const unknown = await env.post(`/hook/none?token=${token}`, "x");
    expect(disabled.status).toBe(404);
    expect(unknown.status).toBe(404);
    expect(disabled.body).toEqual(unknown.body);
  });

  test("an id is unique and never a forge's name", async () => {
    const env = setup();
    await env.createHook();
    expect((await env.api("POST", "/api/hooks", { id: "ci", name: "Again", instructions: "" })).status).toBe(409);
    for (const id of ["github", "forgejo"]) {
      expect((await env.api("POST", "/api/hooks", { id, name: "No", instructions: "" })).status).toBe(400);
    }
  });

  test("a replay carries the hook as it is now, and needs it to exist", async () => {
    const env = setup();
    const { hook, token } = await env.createHook();
    await env.post(`/hook/ci?token=${token}`, "x", { "x-delivery-id": "1" });
    const settle = () =>
      env.api("POST", "/api/host/deliveries", { outcomes: [{ id: "ci:1", state: "done" }] }, "machine");
    const replay = () => env.api("POST", "/api/deliveries/ci:1/replay");

    await settle();
    await env.api("PUT", "/api/hooks/ci", { ...hook, instructions: "fix it" });
    expect((await replay()).status).toBe(200);
    expect(env.inbox[1]!.hook).toEqual({ ...hook, instructions: "fix it" });

    await settle();
    await env.api("DELETE", "/api/hooks/ci");
    expect((await replay()).status).toBe(410);
    expect(env.inbox).toHaveLength(2);
    expect((await env.api("GET", "/api/deliveries")).body.deliveries[0]!.state).toBe("done");
  });
});

describe("the delivery log", () => {
  async function delivered() {
    const env = setup();
    await env.deliver("issues", issue());
    const outcome = (fields: Record<string, unknown>) =>
      env.api("POST", "/api/host/deliveries", { outcomes: [{ id: "d-1", ...fields }] }, "machine");
    return { ...env, outcome };
  }

  test("an outcome settles a delivery and tells the owners", async () => {
    const env = await delivered();
    expect((await env.outcome({ state: "done", task: "T-0001" })).status).toBe(200);
    const [view] = (await env.api("GET", "/api/deliveries")).body.deliveries;
    expect(view).toMatchObject({ id: "d-1", state: "done", task: "T-0001", reason: null });
    expect(env.frames.at(-1)).toEqual({ type: "delivery", data: view });
  });

  test("a queued outcome is refused and an unknown id ignored", async () => {
    const env = await delivered();
    expect((await env.outcome({ state: "queued" })).status).toBe(400);
    expect((await env.outcome({ id: "nope", state: "done" })).status).toBe(200);
    expect(env.frames).toHaveLength(1);
  });

  test("a replay queues the stored payload again, unless it is still queued", async () => {
    const env = await delivered();
    expect((await env.api("POST", "/api/deliveries/d-1/replay")).status).toBe(409);

    await env.outcome({ state: "failed", reason: "no runtime" });
    const again = await env.api("POST", "/api/deliveries/d-1/replay");
    expect(again).toMatchObject({ status: 200, body: { id: "d-1", state: "queued", reason: null, task: null } });
    expect(env.inbox).toHaveLength(2);
    expect(env.inbox[1]).toEqual(env.inbox[0]!);
    expect(env.frames.at(-1)).toEqual({ type: "delivery", data: again.body });
  });

  test("payloads go after 7 days and outcomes after 30", async () => {
    const env = await delivered();
    await env.outcome({ state: "done" });
    env.hooks.prune(START + 7 * DAY + 1);
    expect((await env.api("POST", "/api/deliveries/d-1/replay")).status).toBe(410);
    expect((await env.api("GET", "/api/deliveries")).body.deliveries).toHaveLength(1);
    env.hooks.prune(START + 30 * DAY + 1);
    expect((await env.api("GET", "/api/deliveries")).body.deliveries).toEqual([]);
    expect((await env.api("POST", "/api/deliveries/d-1/replay")).status).toBe(404);
  });

  test("pages newest first from the delivery named in `before`", async () => {
    const env = setup();
    const { token } = await env.createHook();
    for (const id of ["a", "b", "c"]) {
      env.clock.now += 1000;
      await env.post(`/hook/ci?token=${token}`, "x", { "x-delivery-id": id });
    }
    const page = async (query: string) =>
      (await env.api("GET", `/api/deliveries?${query}`)).body.deliveries.map((d: DeliveryView) => d.id);
    expect(await page("limit=2")).toEqual(["ci:c", "ci:b"]);
    expect(await page("limit=2&before=ci:b")).toEqual(["ci:a"]);
  });
});
