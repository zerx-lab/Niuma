# Niuma architecture

Niuma runs a small team of AI agents on the owner's machines. It keeps the execution model of
[Noop](https://github.com/huacnlee/noop) (MIT) and borrows the GitHub automation of
[roboomp](https://github.com/stencil-hq/roboomp) (MIT). It differs in four ways:

- **Any agent.** Runs go through the Agent Client Protocol, v1 or v2, never through one vendor's CLI flags.
- **Projects.** Every task, card, message, routine and report belongs to a project, or to none. The app groups by it.
- **Webhooks.** GitHub, Forgejo and any other service can start work. The Worker receives them, so no machine opens a port.
- **Rest hours.** While the team rests nothing new starts and nothing notifies; a digest follows.

```
  app (Brayer) ────────── HTTPS, WebSocket ──────────┐
  GitHub, Forgejo, any service ── webhook ─────────┐ │
                                                   ▼ ▼
              the owner's Cloudflare Worker + Durable Object (SQLite)
              files + history · feed · inbox · deliveries · status · media · login
                     ▲ outbound HTTPS, WebSocket   ▲
                     │                             │
             primary: niumad                 workers: niumad
             inbox, routines, judge,         claim and run tasks
             chat, webhooks, runs
                     │ stdio, ACP v1 or v2
             claude · codex · omp · gemini · opencode · any ACP agent
```

## Packages

| Path | What |
|---|---|
| `crates/niuma-core` | Wire types (`model/`), the data folder's files (`doc`, `store`), rules without I/O (`rest`, `autonomy`, `gates`, `schedule`) |
| `crates/niuma-hub` | Async client of the Worker's API, for the daemon and the app |
| `crates/niuma-acp` | ACP client over stdio, v1 and v2 behind one interface; the runtime catalog |
| `crates/niuma-github` | GitHub's pull requests, issues and Actions as a view of the app, ported from Tern. It asks through the `gh` of the machine the app runs on |
| `crates/niumad` | The daemon and its command line |
| `src/` | The app |
| `cloud/` | The Worker (TypeScript, run and tested with Bun and wrangler) |
| `templates/` | Members, policies and memory a new install starts with, embedded into `niumad` |

Words: a **member** is a role with a profile and a memory (`lead`, `reviewer`); a **runtime** is a CLI that speaks ACP
(`claude`, `omp`); a **host** is a machine. Never call a runtime an agent in code or interface text.

## Data folder

Shared state is a set of files. Each machine mirrors them in `~/.niuma/data`; the Worker has the authority.

```
settings.json                     Settings
projects/<slug>.json              Project
tasks/<state>/<id>.md             TaskMeta + body
decisions/open|closed/<id>.md     DecisionMeta + body
agents/<member>/profile.md        `name:` and `about:` front matter, then the role's instructions
agents/<member>/memory.md
memory/*.md                       owner, principles, lessons, focus, judge-feedback
memory/projects/<slug>.md         what the team knows about a project
policies/*.md
flows/<flow>/flow.ts, <stage>.md  the owner's own flows, see Flows
journal/<YYYY-MM-DD>.md           one line per fact, append-only
reports/<project or general>/<name>.md
fleet/hosts/<host>.json           HostView
```

- **Documents.** `---`, one `key: value` line per field, `---`, body. The value is JSON when it parses as a JSON
  array, object, number or boolean, else a plain string; a string that would parse as one of those, or that has a line
  break or outer spaces, is written as a JSON string. Empty fields are left out. Fields the reader does not know stay.
- **Ids.** `T-0001`, `D-0001`, `P-0001` on the primary, `T-M0001` elsewhere, `M` being a letter tag of the host.
- **Machine-local** files are in `~/.niuma` (`$NIUMA_HOME`): `niuma.toml` (Worker URL, machine token, host name,
  primary), `sync.json`, `sync-base/` (each file as last synced), `outbox.jsonl`, `accounts/<id>/`, `accounts.json`, `work/<task>/`, `sessions/<task>.jsonl`, `logs/`, and after an update `update.json` and `niumad.old`.

## Sync

A commit is compare-and-swap per path: `{path, base_version, content}`. A 409 means another host won, and exactly one
host claims a task because of it. Append-only files (`journal/`, `memory/lessons.md`, `memory/judge-feedback.md`)
merge by lines. Heartbeats and journals go up at most every five minutes and keep no history.

The Worker runs on the free plan. Its steady state stays under a fifth of it (`cloud/src/budget.ts`): push over the
sockets instead of polling, no `OFFSET`, an index for every `WHERE`.

## Worker API

Machines send the machine token, clients a session token, both as `Authorization: Bearer`. `?token=` is accepted only
for WebSockets, media and hooks. Errors are `{"error": "<code>", "message": "<plain words>"}`. Bodies are the types in
`niuma-core/src/model`, mirrored in `cloud/src/types.ts`.

| Route | Who | Body → answer |
|---|---|---|
| `POST /api/auth/start` | anyone | `{email}` → `{delivery: "email" \| "cli"}` |
| `POST /api/auth/verify` | anyone | `{email, code}` → `{session}` |
| `POST /api/auth/logout` | client | → `{}` |
| `POST /api/host/session` | machine | `{label}` → `{session}`: signs in the app on a machine that has joined |
| `POST /api/host/login-code` | machine | → `{code}`: for `niumad login` without an email sender |
| `POST /api/host/join` | client | `{host}` → `{token}` |
| `GET /api/feed?before=<id>&limit=&project=` | client | → `{events}`, oldest first; `project=` empty is the general channel, absent is all |
| `POST /api/messages` | client | `NewMessage` → `HubEvent` |
| `POST /api/act` | client | `Op` → `{queued: true, host_online}` |
| `GET /api/status` | client | → `Status` |
| `GET /api/tasks?project=&state=&q=&before=&limit=` | client | → `{tasks: TaskView[], next}` |
| `GET /api/tasks/<id>` | client | → `TaskDetail` |
| `GET, PUT /api/settings` | client | `Settings`, whole |
| `GET /api/projects` | client | → `{projects: Project[]}` |
| `PUT, DELETE /api/projects/<slug>` | client | `Project` → `Project`. A repository of another project is a 409. Deleting needs no open task in it |
| `GET /api/files?prefix=` · `GET /api/files/read?path=` | client | `{files: [{path, size, updated}]}` · `{content}`; `reports/`, `memory/`, `agents/`, `policies/`, `journal/` |
| `POST /api/media` · `GET /media/<id>` | both | the bytes, up to 25 MB → `{url}` |
| `GET /api/secrets` · `PUT /api/secrets` | client | `{names}` · `{name, value}`; a null value deletes. Sealed with `HUB_TOKEN` |
| `GET /api/host/secrets` | machine | → `{secrets: {name: value}}` |
| `GET /api/hooks` · `POST /api/hooks` · `PUT, DELETE /api/hooks/<id>` | client | `{hooks, github: {url, configured}}` · `Hook` → `HookCreated` |
| `POST /api/hooks/github/secret` | both | → `{url, secret}`: a new GitHub secret, shown once |
| `GET /api/deliveries?before=&limit=` | client | → `{deliveries: DeliveryView[]}` |
| `POST /api/deliveries/<id>/replay` | client | → `DeliveryView`; 409 while it is queued |
| `WS /api/stream` | client | receives `OwnerFrame`, sends `ClientFrame`; text `ping` → `pong` |
| `POST /api/look` | client | `LookRequest` → `Seen`: what is in a task's workspace, asked of its machine over the socket and not stored; 503 `host_offline`, 504 `host_silent` after 20 s |
| `POST /api/hosts/command` | client | `CommandRequest` → `Commanded`: a machine updates or restarts its `niumad`; not kept for one that is away, 503 and 504 as for a look |
| `POST /api/host/looks/<id>` | machine | `Seen` or `Commanded`, the answer to a `HostFrame::Look` or `Command` |
| `WS /api/host/stream` | machine | receives `HostFrame`, sends `LiveFrame`; `ping` → `pong` |
| `GET /api/host/inbox?after=<seq>&guests=1` | primary | → `{items: InboxItem[]}`; everything up to `after` is dropped. Without `guests=1`, from an older `niumad`, the requests of guests are left out |
| `GET, POST /api/guests` · `DELETE /api/guests/<name>` | client | `{guests}` · `{name, scopes, projects, days}` → the guest and its `token`, shown once |
| `POST /mcp` | guest | see Guests |
| `POST /api/host/events` | machine | `{events: HubEvent[]}`, idempotent by id |
| `PUT /api/host/state` | primary | `Status` |
| `POST /api/host/deliveries` | primary | `{outcomes: DeliveryOutcome[]}` |
| `GET /api/files/changes?since=<rev>` · `POST /api/files/commit` | machine | as in Noop's `files.ts` |
| `POST /hook/github` · `POST /hook/<id>` | anyone with the secret | → 202 `{state}` |

### Guests

A guest is a tool of others, such as another agent, that the owner lets see and talk to the team over MCP. `niumad guest
add <name>` makes its token (`cloud/src/guests.ts`), which opens `/mcp` and nothing under `/api/`. `/mcp` is Streamable
HTTP with JSON answers and no sessions; it speaks 2026-07-28 and, for clients that start with `initialize`, 2025-03-26 to
2025-11-25.

| Scope | Tools |
|---|---|
| `read`, always | `get_status`, `list_tasks`, `get_task`, `get_steps`, `list_decisions`, `get_decision`, `list_reports`, `read_report` |
| `steps` | `get_steps` with `detail`: prompts, thoughts and tool output |
| `talk` | `message_task`, `create_task`, `cancel_task` (its own), `ask_team`, `get_request` |
| `answer` | `answer_decision` |
| `start` | its new tasks need no approval, and its words reopen finished ones |

A token for some projects sees nothing of the others, nor of work without a project, and has no `ask_team`.

- **Steps** stay on the machine that ran the task. The Worker asks it with a `Look::Transcript` and stores nothing; the
  machine takes out the team's secrets and what looks like a token. A page's `next` stays before a tool that still runs,
  so following a run misses no result.
- **Requests** go to the primary through the inbox as `InboxKind::Guest`. It settles one with an event whose `client_id`
  is `guest:<id>:done` or `:failed`. A call waits 15 s for that; after it, `get_request` has the outcome for 30 days.
- **How a task goes on** with a guest:

| State | A guest's `message_task` | Else |
|---|---|---|
| `proposed` | kept | the owner approves it |
| `inbox`, `active` | reaches the next prompt | |
| `waiting` | it goes on now | what `wait` names happens |
| `blocked` | kept | `answer_decision`, or the owner answers |
| `done`, `failed` | reopens it, with `start` | `create_task` with `follows` |
| `rejected` | refused | only the owner reopens it |

- **Never the owner.** A guest's words and answers carry its name. Its answer (`AnsweredBy::Guest`) sets no
  `gate_override` and is no precedent, menus and proposals are not its to pick, and a task that acts on the owner's
  approval takes none of its words. Its tasks have trust `member`. The brain answers its questions without write tools
  and without the owner's memory.
- 60 calls a minute, and none while the Worker is over its daily budget.

### Webhooks

1. Read at most 5 MB. GitHub and Forgejo: check `X-Hub-Signature-256` (or `X-Forgejo-Signature`, bare hex) over the raw
   body in constant time before parsing; 401 when it fails. Other hooks: compare the token's hash.
2. `ping` answers 200. Events outside the routing table below, and repositories no project names, answer 202
   `{"state":"ignored"}` and store nothing.
3. `INSERT OR IGNORE` into `deliveries` by `X-GitHub-Delivery` (a hook's own `X-Delivery-Id` or `Idempotency-Key`,
   else a hash of its body and minute). A known id answers 202 `{"state":"duplicate"}`.
4. Keep only the fields the primary reads, texts cut to 64 KB, push an `InboxItem`, nudge the primary.
5. The primary routes it, commits the task and then posts the outcome and acknowledges the inbox. A crash in between
   routes it again, which finds the task by the delivery id in its body and changes nothing.

Payloads are kept 7 days, outcomes 30. A replay queues the stored payload again under the same id.

`POST /hook/github` takes both forges; `Delivery.source` is `github` or `forgejo` by the headers. A generic delivery
carries its `hook`, read when the delivery is queued. `*.closed` events skip the marker check, or merging the team's own
pull request would never close its task. Forgejo names no author association: only the owner's login is trusted there.
GitHub is reached through `gh`, Forgejo through its API with the secrets `FORGEJO_URL` and `FORGEJO_TOKEN`; the
workspace's `origin` decides which.

| Event | Becomes |
|---|---|
| `issues.opened`, `issues.reopened`, `issues.labeled` | an issue task (`policy.issues`), the label filter applied |
| `issue_comment.created`, `pull_request_review.submitted`, `pull_request_review_comment.created` | more words on the open or closed task of that thread, or on the task whose branch the pull request has (`policy.follow_ups`); else skipped |
| `pull_request.opened`, `reopened`, `ready_for_review` | a review task (`policy.reviews`) unless the team opened it or it is a draft |
| `pull_request.closed`, `issues.closed` | closes the thread's task: merged is done, otherwise cancelled. Its workspace goes |
| `workflow_run.completed` | failed on the default branch: a fix task, one per workflow (`policy.ci`), priority urgent. Failed on a task's branch: more words on that task, priority high. Succeeded: wakes a task that waits for it |

Never routed: anything whose text has the marker `<!-- niuma:` (the team's own words come back through the owner's
account), senders of type `Bot`, archived projects. An author association of `OWNER`, `MEMBER` or `COLLABORATOR` is
trust `member`, and the owner's GitHub login is `owner`; everyone else is `public` and falls under `policy.public`, at
most three new tasks an hour per login.

## Projects

- A task's project is the one named, else that of its parent or of the task it follows, else the project with its
  `repo`, else none. A project's repositories are its only tie to webhooks.
- Every event, card, routine and report carries the project of its task. An event without one is in the general channel.
- Moving a task moves its subtasks and its open card; what was said stays where it was said.
- An archived project is hidden, its tasks do not start (`Hold::Archived`) and its deliveries are skipped.

## Rest hours

`niuma_core::rest` is the only place that decides it. All times are in `settings.owner.timezone`.

- A project with its own `rest` follows that, else the owner's. `manual` beats the windows until its `until`: the
  project's own first, then the owner's, which covers every project.
- While resting: no claim except `Source::Owner` + `Urgent` with `owner_urgent`, or `Source::Webhook` + `Urgent` with
  `webhook_urgent`. No routine, idle menu, proposal batch, planner, reminder about open cards, woken wait or retry.
- A run under way finishes its turn. If it would need another prompt (a reminder, an owner's words, a checkpoint), the
  task goes back to `inbox` with its session and goes on after the rest.
- The inbox is still read: deliveries become tasks, messages are answered with `chat`, else after the rest.
- Events are posted at once with their kind, but the app does not notify. When the rest ends the primary posts one
  `Digest` per project that has something: results, failures, open cards, new webhook tasks.
- A routine due during the rest runs once after it, however many times it was due.

## Tasks

`inbox → active → done | failed | blocked | waiting`, `proposed → inbox | rejected`; closed ones reopen as `inbox` when
someone adds words. Only the claiming host writes an active task.

**Tick** (every 30 s and on each nudge), on every host: pull · heartbeat · requeue its own active tasks that have no run ·
check waits · start tasks · push. On the primary also, before starting tasks: inbox · routines · requeue the tasks of
hosts silent for 20 minutes · wake parents · planner · judge · proposals · idle · status.

**Start.** Candidates are `inbox` tasks past `not_before`, not held by rest, archive or their project's `max_parallel`,
whose host, capabilities and runtimes this machine has with a usable account, sorted by priority, then creation. A task
with a session waits up to 10 minutes for the host that has it. Claiming is a commit.

**Memory.** On Linux the systemd service keeps 15% of the memory and of the swap free: every 5 s `niumad` sets its own
`MemoryMax` and `MemorySwapMax` to what it uses plus what the machine has beyond that, and gives some back once others
leave less than 12%. `systemd-oomd` acts at 10%, and would kill the service with all runs. At the limit the kernel kills
a build first (`niumad gate` raises the `oom_score_adj` of cargo, npm, pnpm and bun), and `OOMPolicy=continue` keeps the
rest running. Build jobs are limited to one per 1.5 GB that is free. Each run has its own `TMPDIR` in `tmp/<task>/`,
removed after it.

**Run.** Workspace → prompt → ACP session (resumed when the task has one on this host) → turns until a result. The run
ends with the `finish` tool. A turn that ends without it gets up to `reminders` reminders naming what is missing (an
uncommitted or unpushed change included), then its last message is parsed for a fenced JSON result, then it is failed.
`stall_minutes` without an update, or `timeout_minutes`, cancels the turn; the last `checkpoint_minutes` ask for a
handover, kept in the task for the next run.

**Failure.** Quota or login: park the account, try the next, then the next runtime, else requeue until the earliest
reset. Anything else: retry after 30 s, 2 min, 10 min with 20% jitter up to `max_attempts`, then `failed`. The owner
hears of a failure only when they asked for the work or it cannot go on.

**Shutdown.** Stop claiming, give turns 25 s, cancel the rest, requeue with their sessions and no attempt counted. An
agent that dies while the daemon stops is no failed attempt either.

**Restart.** A shutdown, after which the process executes the installed `niumad` in its place, so it needs no service
manager and stays the process one started. Queued and waiting tasks are files and are not touched; the requeued ones go on
in their sessions on the same host, which has them to itself for 10 minutes. During a rest they go on after it.

**Update.** `niumad` takes `niumad-<target>.tar.gz` of the latest GitHub release, checks it against `SHA256SUMS`, runs its
`--version` and renames it into place while the tasks go on, then restarts. `HostView::upkeep` says how far it is; those
heartbeats go up at once. The program from before stays in `~/.niuma/niumad.old` until the new one has reached the hub. One
that was started three times without that is replaced by it, and the host says so. Only the owner starts an update: in the
app, or with `niumad update` on the machine.

**Worker.** `niumad` carries the Worker's sources. `~/.niuma/worker.json` holds the address, the digest of the sources and
the version of the last deploy from this machine. A primary of a later version with other sources deploys them with
wrangler once it has reached the hub; tasks go on meanwhile. Only the code is replaced, never a secret. Without that file,
for another address, or when the Cloudflare account signed in to has no such Worker, it deploys nothing. A failure is in
`HostView::upkeep` and is tried again at the next start; `niumad cloud deploy` by hand ends it too.

## Flows

A flow is a routine with `flow` set to a folder under `flows/`. Its script finds the work, so nothing runs a model to learn
that there is nothing to do, and its rules, not an agent, decide what may be merged or closed.

- **Scan.** On its schedule, and at the next tick after a delivery from one of its project's repositories when the schedule
  is an interval, the primary runs `bun flow.ts scan` in the folder, outside of any run. It prints one JSON object per
  line: `stage`, `key`, `title` and optionally `details`, `repo`, `branch`. Three failures in a row are told to the owner.
- **Items.** The key names the work and the state it is in, such as `12@<head sha>`. An item becomes one task
  (`flow:<flow>/<stage>:<key>`), whose request is the body of `<stage>.md` followed by the item. A task that has not started
  goes when its item does. An item still listed 6 hours after its task ended gets another one, unless the owner refused it
  or its stage is `once`.
- **Stages.** The front matter of `<stage>.md`: `member` (else the routine's), `priority`, `heavy`, `once`, `readonly` and
  `commands`. A `readonly` stage starts without approval and its run cannot push or write with `gh`. In onboarding the
  others wait for approval, unless the owner sets the routine's `auto`.
- **Commands.** A stage that names `commands` gets the tool `flow`: `args` and a text on stdin for `flow.ts`, which the
  daemon runs outside of the gates. The script must check for itself what it does. It gets `NIUMA_DATA`, `NIUMA_TASK`,
  `NIUMA_ITEM` (the key) and, only after the owner's yes on the task's card, `NIUMA_ANSWER`.
- Scripts keep what they have to remember in `NIUMA_FLOW_STATE`, a folder of this machine. Scripts of one flow never run
  at the same time.

## Safety

- **Gates** (`niuma_core::gates`) judge a command line. Approvable: `gh pr merge`, `gh pr review --approve`,
  `gh release create`, `gh repo edit`, `cargo|npm|bun|pnpm publish`, any force push, any push to `main`, `master` or the
  default branch. Never: `gh repo delete`, `gh secret`, `rm -rf` of `/` or `~`, `pkill`, `killall`, and
  `settings.gates.extra`. An owner's answer to the task's card sets `gate_override`, which unlocks the approvable ones
  for its next run.
- They hold twice: in the answer to every ACP permission request, and in shims (`git`, `gh`, `cargo`, `npm`, `bun`,
  `pnpm`) first on the run's `PATH`, which call `niumad gate` and then the real program. Everything else is allowed.
- **Tools.** Every run gets the MCP server `niuma` (`niumad mcp`, stdio, talking to the daemon over loopback with a token
  per run): `finish`, `search_notes`, `add_note`, `search_history`, and with a repository `github_thread`,
  `github_comment`, `github_open_pr`, `github_review`, `github_ci`. Each call is written to the run's log. They add the
  marker `<!-- niuma:<task> -->`, refuse text with a secret in it, and `github_open_pr` runs the project's `checks` first.
- **Public text is data.** What trust `public` wrote is quoted in the prompt as untrusted. Such a run has no `gh` writes
  beyond the tools, no shared secrets and no owner memory in its prompt.

## ACP

`niuma_acp::Agent::start` launches a runtime, negotiates and returns one interface for both versions. `Auto` offers v2;
an agent that answers 1, or fails to initialize, is started again with v1, and the choice is remembered per runtime and
version. The differences stay inside the crate: v2 ends a turn with `state_update: idle`, not with the prompt's answer;
updates patch by id; modes are config options; `session/load` is `session/resume` with `replayFrom`. The daemon serves
no `fs/*` or `terminal/*`: runtimes use their own tools in the workspace.

## Rules for code

- Rust 2024, `cargo fmt` defaults, clippy clean with `-D warnings`. No `unwrap` outside tests; `expect` names the
  invariant. Errors are `thiserror` types in the libraries and `anyhow` in `niumad`.
- Pure rules take `now: jiff::Timestamp` as an argument. Only `niumad`'s loop and the app's frame read the clock.
- Comments say why. No placeholder, no `TODO`, no dead option.
- Interface text is Chinese and English, in `src/text.rs`, and follows `settings.owner.language`; prompts are English
  and tell the agent to write to the owner in that language.
- Code ported from Noop, Tern or roboomp is listed in `THIRD-PARTY-NOTICES.md`.
