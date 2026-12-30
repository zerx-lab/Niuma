// The Worker must stay on the free plan. One simulated day of a three-machine fleet (ticks every 30 s, heartbeats and
// journals every five minutes, 120 tasks, owner messages, webhook deliveries) has to stay under TARGET, a fifth of it.
// A change that adds a round trip or a row per tick shows here, and needs a design change, not a bigger number.
import { expect, test } from "bun:test";
import { TARGET } from "../src/budget";
import type { HostFrame, TaskState } from "../src/types";
import { document, MACHINE, START, World, type FakeSocket, type FileChange } from "./harness";

const HOSTS = ["a", "b", "c"];
const TASKS = 120;
const MESSAGES = 50;
const DELIVERIES = 30;
const MINUTES = 24 * 60;
const DATE = "2026-12-30";

/** Every nth minute, `count` times a day. */
const spread = (minute: number, count: number) => {
  const every = Math.floor(MINUTES / count);
  return minute % every === 3 && Math.floor(minute / every) < count ? Math.floor(minute / every) : null;
};

/** The machines' mirrors, kept up to date: what each file holds and at which version. */
class Fleet {
  private readonly versions = new Map<string, number>();
  private readonly revs = new Map<string, number>();
  private readonly tasks: { id: string; state: TaskState; updated: string }[] = [];
  private readonly sockets = new Map<string, FakeSocket>();
  private journal: string[] = [];

  constructor(
    readonly world: World,
    private readonly owner: FakeSocket,
  ) {}

  async join(host: string) {
    this.sockets.set(host, await this.world.connect("host", MACHINE, host));
  }

  async commit(host: string, changes: Omit<FileChange, "base_version">[]) {
    const answer = await this.world.commit(
      changes.map((change) => ({ ...change, base_version: this.versions.get(change.path) ?? 0 })),
      host,
    );
    expect(answer.status).toBe(200);
    for (const change of changes)
      this.versions.set(change.path, change.deleted ? 0 : (this.versions.get(change.path) ?? 0) + 1);
    await this.answerNudges();
  }

  async pull(host: string) {
    const { body } = await this.world.machine("GET", `/api/files/changes?since=${this.revs.get(host) ?? 0}`, undefined, host);
    this.revs.set(host, body.rev);
  }

  /** A nudged machine pulls; the primary also reads its inbox. */
  async answerNudges() {
    for (const [host, socket] of this.sockets) {
      const types = new Set((socket.take() as HostFrame[]).map((frame) => frame.type));
      if (types.has("files")) await this.pull(host);
    }
    this.owner.take();
  }

  async heartbeat(host: string, minute: number) {
    this.journal = [...this.journal.slice(-20), `- ${minute} [${host}] tick`];
    await this.commit(host, [
      { path: `fleet/hosts/${host}.json`, content: JSON.stringify(this.host(host)) },
      { path: `journal/${DATE}.md`, content: this.journal.join("\n") },
    ]);
  }

  async publish() {
    const answer = await this.world.machine("PUT", "/api/host/state", {
      tasks: this.tasks.slice(-30),
      decisions: [],
      hosts: HOSTS.map((host) => this.host(host)),
      members: [],
      runtimes: [],
      rest: { resting: false, until: null, manual: false },
      project_rest: {},
    });
    expect(answer.status).toBe(200);
    this.owner.take();
  }

  /** Created by the primary, claimed and finished by a machine, with its result in the feed. */
  async runTask(i: number) {
    const id = `T-${String(i + 1).padStart(4, "0")}`;
    const worker = HOSTS[i % HOSTS.length];
    const task = { id, state: "inbox" as TaskState, updated: this.now() };
    this.tasks.push(task);
    let path = "";
    for (const state of ["inbox", "active", "done"] as const) {
      task.state = state;
      task.updated = this.now();
      const next = `tasks/${state}/${id}.md`;
      const content = document(
        { id, title: `Task ${id}`, project: "app", member: "lead", source: "owner", created: task.updated, updated: task.updated },
        "Do it.",
      );
      await this.commit(state === "inbox" ? "a" : worker, [
        ...(path ? [{ path, deleted: true }] : []),
        { path: next, content },
      ]);
      path = next;
      await this.publish();
      this.world.advance(2000);
    }
    const result = { id: `result-${id}`, ts: this.now(), from: "lead", kind: "result", text: "done", ref: id, project: "app" };
    await this.world.machine("POST", "/api/host/events", { events: [result] }, worker);
    this.owner.take();
  }

  /** The primary reads its inbox and acknowledges what it read. */
  async drainInbox() {
    const { body } = await this.world.machine("GET", "/api/host/inbox?after=0");
    const last = body.items.at(-1);
    if (last) await this.world.machine("GET", `/api/host/inbox?after=${last.seq}`);
    return body.items;
  }

  private host(name: string) {
    return { name, primary: name === "a", seen: this.now(), running: [], max_parallel: 2 };
  }

  private now() {
    return new Date(this.world.clock).toISOString();
  }
}

test("a day of three machines stays under the free-plan target", async () => {
  const world = new World();
  const token = await world.session();
  const fleet = new Fleet(world, await world.connect("owner", token));
  for (const host of HOSTS) await fleet.join(host);
  const hook = await world.call("POST", "/api/hooks", {
    token,
    body: { id: "alerts", name: "Alerts", instructions: "Look into it." },
  });

  // Tasks take a few seconds of their minute, so the clock runs to set times, never past the day.
  const until = (time: number) => world.advance(time - world.clock);
  for (let minute = 0; minute < MINUTES; minute++) {
    const start = START + minute * 60_000;
    for (const tick of [start, start + 30_000]) {
      if (tick > world.clock) until(tick);
      await fleet.answerNudges();
      for (const host of HOSTS) await fleet.pull(host);
    }
    for (const [i, host] of HOSTS.entries()) if (minute % 5 === i) await fleet.heartbeat(host, minute);
    if (minute % 5 === 4) await fleet.publish();

    const task = spread(minute, TASKS);
    if (task !== null) await fleet.runTask(task);

    const message = spread(minute, MESSAGES);
    if (message !== null) {
      await world.call("POST", "/api/messages", { token, body: { text: `message ${message}`, client_id: `m${message}` } });
      expect(await fleet.drainInbox()).toHaveLength(1);
      const reply = { id: `reply-${message}`, ts: new Date(world.clock).toISOString(), from: "lead", kind: "notice", text: "ok" };
      await world.machine("POST", "/api/host/events", { events: [reply] });
    }

    const delivery = spread(minute, DELIVERIES);
    if (delivery !== null) {
      const posted = await world.call("POST", "/hook/alerts", {
        token: hook.body.token,
        body: { alert: delivery },
        headers: { "x-delivery-id": `d${delivery}` },
      });
      expect(posted.status).toBe(202);
      const [item] = await fleet.drainInbox();
      expect(item.type).toBe("delivery");
      if (item.type === "delivery")
        await world.machine("POST", "/api/host/deliveries", { outcomes: [{ id: item.data.id, state: "done" }] });
    }
  }
  world.core.alarm();

  const usage = world.core.meter.today();
  console.log(`fleet day: ${usage.requests} requests, ${usage.rowsWritten} rows written`);
  expect(usage.day).toBe(DATE);
  expect(usage.requests).toBeLessThanOrEqual(TARGET.requests);
  expect(usage.rowsWritten).toBeLessThanOrEqual(TARGET.rowsWritten);
  expect(world.core.meter.level()).toBe("ok");
}, 60_000);

test("past the budget heartbeats wait, and owner messages and deliveries still arrive", async () => {
  const world = new World();
  const token = await world.session();
  const hook = await world.call("POST", "/api/hooks", { token, body: { id: "alerts", name: "Alerts", instructions: "Look." } });
  world.core.meter.today().rowsWritten = 80_000;

  const heartbeat = await world.commit([{ path: "fleet/hosts/a.json", base_version: 0, content: "{}" }]);
  expect(heartbeat.status).toBe(429);
  expect(heartbeat.response.headers.get("retry-after")).toBe("600");
  const claim = await world.commit([{ path: "tasks/inbox/T-0001.md", base_version: 0, content: document({ id: "T-0001" }) }]);
  expect(claim.status).toBe(200);
  expect((await world.call("POST", "/api/messages", { token, body: { text: "hello" } })).status).toBe(200);
  const delivery = await world.call("POST", "/hook/alerts", { token: hook.body.token, body: { alert: 1 } });
  expect(delivery.status).toBe(202);
});
