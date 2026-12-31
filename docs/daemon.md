# Inside `niumad`

`docs/architecture.md` says what the daemon does. This page says which module does it and what they call on each other.
`niumad` is a library with a thin `main.rs`, so tests drive the modules.

## Principles

- **Rules on the store, effects around it.** What changes tasks, cards or files is a synchronous function on `&Store`
  that takes `now` and returns the events to post. The async code around it reads the clock, commits and posts.
- **One way to write.** Shared files change only inside `Ctx::edit` or `Ctx::claim`. Reading needs no lock: files are
  replaced whole.
- **An edit can run twice.** When the hub reports a conflict, the mirror takes the hub's files and runs the closure
  again. It must decide from the store it is given and have no other effect.

## Modules

| Module | What | Public surface |
|---|---|---|
| `home` | `~/.niuma`, `niuma.toml` | `Home`, `Local` |
| `sync` | the mirror of the data folder | `Mirror` |
| `ctx` | what every part shares | `Ctx`, `EditError` |
| `events` | building feed events | `say`, `Say` |
| `tasks` | every change of a task | functions on `&Store` |
| `decisions` | cards: open, answer, ignore, withdraw, proposals, menus | functions on `&Store` |
| `queue` | the tick, candidates, claims, reaping, waits, parents | `run_loop`, `tick` |
| `inbox` | owner messages, ops, deliveries (primary) | `drain` |
| `routines` | routines, idle work, digest after a rest (primary) | `run_due`, `idle`, `digest` |
| `flows` | routines whose script finds the work, and the `flow` tool (primary) | `scan`, `wake`, `tools` |
| `status` | heartbeat, `Status` for the app | `heartbeat`, `publish` |
| `ask` | one answer from a model, through ACP, without tools; reads the models and thinking levels of each installed runtime once per start, and of those installed later | `ask`, `Warm`, `read_models` |
| `brain` | the chat | `answer` |
| `judge` | the judge and the planner | `rule_open`, `plan_inbox` |
| `run` | one run of a task: `run/{mod,prompt,workspace,result,live}.rs` | `start`, `Runs` |
| `look` | what an owner sees of a task's workspace: its state, folders and files, never outside of it and never `.git` | `answer` |
| `tools` | the MCP server `niuma`: proxy, loopback server, tool bindings | `serve_stdio`, `Loopback` |
| `gate` | shims, `niumad gate`, answers to permission requests | `Shims`, `answer`, `main` |
| `github` | `gh` calls, routing of deliveries, audited tools, notes | `github/{gh,route,tools,notes}.rs` |
| `accounts` | accounts, cooldowns, login | `Accounts` |
| `resources` | load, how many runs and build jobs fit, disk cleanup | `Governor` |
| `memory` | the memory limit of the systemd service, which follows what the machine has left | `Guard` |
| `runtimes` | built-in and custom runtimes with their settings applied | `resolve`, `order_for` |
| `upkeep` | updates and restarts of the daemon itself, and the way back from a version that does not start | `command`, `install`, `restart`, `Keeper` |
| `cli::cloud` | the Worker: `niumad cloud deploy`, and the deploy after an update of the primary | `deploy`, `keep_current` |
| `cli` | `niumad` commands | `main` |

## Signatures

Everything not listed is the owner of the module's to decide. `Result` is `anyhow::Result`.

```rust
// home
pub struct Home { /* root */ }
impl Home {
    pub fn open() -> Result<Self>;                 // $NIUMA_HOME or ~/.niuma, folders created 0700
    pub fn at(root: PathBuf) -> Result<Self>;
    pub fn path(&self, relative: &str) -> PathBuf; // "data", "work/T-0001", "logs", …
}
#[derive(Serialize, Deserialize)]
pub struct Local { pub hub: String, pub token: String, pub host: String, pub primary: bool, pub tag: Option<char>, pub caps: Vec<String> }
impl Local { pub fn load(home: &Home) -> Result<Option<Self>>; pub fn save(&self, home: &Home) -> Result<()>; } // 0600

// ctx
pub struct Ctx { pub home: Home, pub local: Local, pub hub: Hub, pub runs: Runs, pub accounts: Accounts, pub governor: Governor, pub loopback: Loopback, /* private: mirror, outbox, nudge */ }
impl Ctx {
    pub async fn open(home: Home, local: Local, hub: Hub) -> Result<Arc<Self>>;
    pub fn store(&self) -> &Store;
    pub fn settings(&self) -> Settings;            // the file as it is now; the last good one if it is damaged
    pub fn projects(&self) -> Vec<Project>;
    /// Runs `change`, commits what it wrote and posts what it returned with it. Offline the files stay and go up later.
    pub async fn edit<T>(&self, message: &str, change: impl FnMut(&Store) -> Result<(T, Vec<HubEvent>)>) -> Result<T>;
    /// Like `edit`, but only counts when the hub took it: offline or lost to another host, the files go back.
    pub async fn claim<T>(&self, message: &str, change: impl FnMut(&Store) -> Result<Option<T>>) -> Result<Option<T>>;
    pub async fn post(&self, events: Vec<HubEvent>); // kept in `outbox.jsonl` until the hub has them
    pub async fn pull(&self) -> Result<()>;
    pub fn nudge(&self);                           // tick soon
    pub fn now(&self) -> Timestamp;                // the only clock; tests set it
    pub fn secrets(&self) -> Arc<BTreeMap<String, String>>;
    pub fn expand(&self, value: &str) -> Result<String>; // `${NAME}` from the secrets
    pub fn stopping(&self) -> bool;
}

// events
pub fn say(kind: EventKind, from: &str, text: impl Into<String>) -> Say;
impl Say { pub fn task(self, task: &TaskMeta) -> Self; pub fn card(self, card: &DecisionMeta) -> Self; pub fn project(self, slug: Option<&str>) -> Self; pub fn thread(self) -> Self; pub fn build(self, now: Timestamp) -> HubEvent; }

// tasks — all on the store, with `now`; events are what the owner should hear
pub struct Draft { pub new: NewTask, pub source: Source, pub trust: Trust, pub parent: Option<String>, pub depth: u32, pub thread_key: Option<String>, pub branch: Option<String>, pub requires: Vec<String>, pub heavy: bool, pub readonly: bool }
pub fn create(store: &Store, draft: Draft, tag: Option<char>, now: Timestamp) -> Result<Task>; // proposed or inbox, by autonomy::needs_approval
pub fn amend(store: &Store, id: &str, words: &str, by: &str, now: Timestamp) -> Result<Amended>; // reopens; a task that is running keeps its state
pub enum Amended { Queued(Task), Running(Task) }
pub fn cancel(store: &Store, id: &str, done: bool, now: Timestamp) -> Result<Vec<String>>; // it and its subtasks, their cards withdrawn; the ids to stop
pub fn retry(..); pub fn set_priority(..); pub fn move_to(..); pub fn reassign(..);
pub fn claim(store: &Store, id: &str, host: &str, now: Timestamp) -> Result<Option<Task>>; // None when no longer in inbox
pub fn release(store: &Store, id: &str, host: &str, note: &str, not_before: Option<Timestamp>, now: Timestamp) -> Result<()>; // active → inbox, no attempt counted
pub fn settle(store: &Store, id: &str, host: &str, outcome: Outcome, tag: Option<char>, now: Timestamp) -> Result<Vec<HubEvent>>;
pub enum Outcome { Result(RunResult), Error { message: String, jitter: f64 } } // done, card, wait, subtasks, retry or failed; a no-op when `host` no longer has the claim

// decisions
pub fn open(store: &Store, task: &Task, result: &RunResult, tag: Option<char>, now: Timestamp) -> Result<(DecisionMeta, Vec<HubEvent>)>; // refreshes the task's open card
pub fn answer(store: &Store, id: &str, answer: &str, by: AnsweredBy, tag: Option<char>, now: Timestamp) -> Result<Vec<HubEvent>>;
pub fn ignore(..); pub fn withdraw(store, id, why, now);
pub fn hold(store: &Store, id: &str, shadow: Option<Verdict>, now: Timestamp) -> Result<Vec<HubEvent>>; // shows it to the owner
pub fn propose_batch(store: &Store, tag: Option<char>, now: Timestamp) -> Result<Vec<HubEvent>>; // one P card per project, at most nine items

// queue
pub async fn run_loop(ctx: Arc<Ctx>) -> Result<()>;  // until SIGTERM or SIGINT, with the drain
pub async fn tick(ctx: &Arc<Ctx>) -> Result<()>;
pub fn hold_of(ctx: &Ctx, task: &Task, …) -> Option<Hold>; // the one reason a queued task does not start, for status and for claiming

// inbox, routines, status, brain, judge (primary)
pub async fn inbox::drain(ctx: &Arc<Ctx>) -> Result<()>;
pub async fn inbox::apply(ctx: &Arc<Ctx>, op: Op) -> Result<String>; // what happened, for the brain
pub async fn routines::run_due(ctx: &Arc<Ctx>) -> Result<()>; routines::idle(..); routines::digest(..);
pub async fn status::heartbeat(ctx: &Arc<Ctx>) -> Result<()>; status::publish(..);
pub async fn brain::answer(ctx: &Arc<Ctx>, message: &HubEvent) -> Result<()>;
pub async fn judge::rule_open(ctx: &Arc<Ctx>) -> Result<()>; judge::plan_inbox(..);

// ask
pub async fn ask(ctx: &Ctx, choice: &ModelChoice, system: &str, prompt: &str, limit: Duration) -> Result<String>;

// run
pub struct Runs { .. } // the runs of this host
impl Runs {
    pub fn running(&self) -> Vec<String>;
    pub fn activity(&self) -> BTreeMap<String, Activity>;
    pub fn words(&self, task: &str, text: &str) -> bool; // the owner's words for the next prompt; false when it does not run here
    pub fn stop(&self, task: &str) -> bool;
    pub fn watch(&self, tasks: Vec<String>);             // stream these to the hub
    pub async fn drain(&self, grace: Duration);
}
pub fn start(ctx: &Arc<Ctx>, task: Task); // spawns it; the claim is already committed

// tools
pub struct Loopback { .. } // HTTP on 127.0.0.1 with a token per run
impl Loopback { pub async fn start() -> Result<Self>; pub fn open(&self, bindings: Arc<dyn Tools>) -> RunKey; }
pub struct RunKey { pub url: String, pub token: String } // closes when dropped; reaches the stdio proxy as NIUMA_RUN
pub trait Tools: Send + Sync { fn list(&self) -> Vec<ToolDef>; fn call(&self, name: &str, arguments: Value) -> BoxFuture<'_, Result<String, String>>; }
pub fn serve_stdio() -> Result<()>;        // `niumad mcp`

// github
pub async fn github::route::delivery(ctx: &Arc<Ctx>, delivery: &Delivery) -> Result<DeliveryOutcome>;
pub fn github::route::plan(delivery: &Delivery, project: Option<&Project>, settings: &Settings, find: &dyn Fn(&str) -> Option<Task>) -> Plan; // pure
pub fn github::tools::tools(ctx: Arc<Ctx>, task: &Task, workspace: &Path) -> Vec<Box<dyn Tool>>;
pub struct github::gh::Gh; // typed calls through the `gh` program; `NIUMA_GH` names another program for tests

// gate
pub struct Shims; impl Shims { pub fn install(home: &Home) -> Result<PathBuf>; } // the folder for PATH
pub fn gate::answer(request: &niuma_acp::PermissionRequest, policy: &Policy) -> Answer;
pub struct Policy { pub default_branch: Option<String>, pub unlocked: bool, pub public: bool, pub extra: Vec<String> } // also as JSON in NIUMA_GATE for the shims

// accounts, resources, runtimes
impl Accounts { pub fn pick(&self, ctx: &Ctx, runtime: &str) -> Pick; pub fn report(&self, ctx: &Ctx, account: &AccountId, error: &str) -> Option<Fault>; pub fn views(&self, ctx: &Ctx) -> Vec<AccountView>; pub fn env(&self, ctx: &Ctx, account: &AccountId) -> Result<Vec<(String, String)>>; }
pub enum Pick { Use(AccountId), Wait(Option<Timestamp>) }
pub enum Fault { Quota { until: Timestamp }, Login, Network }
impl Governor { pub fn sample(&self) -> HostLoad; pub fn slots(&self, settings: &Settings, host: &str, running: usize) -> usize; pub fn heavy_fits(..) -> bool; pub fn build_env(..) -> Vec<(String, String)>; pub async fn clean(..) }
pub fn runtimes::order_for(settings: &Settings, projects: &[Project], task: &Task) -> Vec<String>;
pub async fn runtimes::launch(ctx: &Ctx, id: &str) -> Result<Launch>;
```
