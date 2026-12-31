//! One run of a claimed task: workspace, prompt, an ACP session and turns until
//! a result, then settle. See the Run, Failure, Shutdown, Rest hours and Safety
//! sections of `docs/architecture.md`.

pub mod live;
pub mod prompt;
pub mod result;
pub mod workspace;

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

use anyhow::{Context as _, Result};
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use niuma_acp::{McpServer, StopReason, Update, catalog};
use niuma_core::{
    Activity, LiveBlock, LiveEntry, LiveFrame, McpTransport, Project, RunResult, RunSettings,
    RunStatus, SessionRef, Task, TaskState, Trust, rest,
    store::{self, Store},
};
use tokio::{
    sync::{Notify, mpsc, watch},
    time::{Instant, MissedTickBehavior, sleep_until, timeout},
};

use self::{
    live::Transcript,
    workspace::{Kind, Workspace},
};
use crate::{
    accounts::{AccountId, Fault, Pick},
    ask::{self, Acp, Agents, Conversation, MAX_HOPS, Opening},
    ctx::Ctx,
    flows,
    gate::{self, Policy, Shims},
    github::{self, forgejo},
    home::niumad_path,
    runtimes,
    tasks::{self, Outcome, tr},
    tools::{RunKey, ToolBox, ToolDef, Tools as _, finish_tool},
};

/// Watchers get what changed at most this often.
const FRAME_EVERY: Duration = Duration::from_millis(500);
/// How long cancelled runs may take to give their tasks back.
const DRAIN_AFTER_CANCEL: Duration = Duration::from_secs(40);
/// When no account names the time its limit ends.
const PARKED_RETRY: SignedDuration = SignedDuration::from_mins(10);
const STEP_LIMIT: usize = 120;
const DRAINED: &str = "The daemon stopped during the run";

/// The runs of this host.
#[derive(Default)]
pub struct Runs {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    /// A run ended.
    left: Notify,
}

#[derive(Default)]
struct State {
    runs: BTreeMap<String, Arc<Handle>>,
    watched: BTreeSet<String>,
    stream: Option<Stream>,
    draining: bool,
}

struct Stream {
    frames: mpsc::Sender<LiveFrame>,
    host: String,
    sessions: PathBuf,
}

/// What others reach of a run.
struct Handle {
    signal: watch::Sender<Signal>,
    /// Words for the next prompt.
    words: Mutex<Vec<String>>,
    activity: Mutex<Option<Activity>>,
    live: Transcript,
}

/// What a run is asked to do; it only goes up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Signal {
    Go,
    /// Send no further prompt.
    Drain,
    /// Cancel the turn and give the task back.
    Cancel,
    /// The task was cancelled: end quietly.
    Stop,
}

impl Handle {
    fn raise(&self, level: Signal) {
        self.signal.send_if_modified(|now| {
            let raise = level > *now;
            if raise {
                *now = level;
            }
            raise
        });
    }
}

impl Runs {
    pub fn running(&self) -> Vec<String> {
        self.state().runs.keys().cloned().collect()
    }

    pub fn activity(&self) -> BTreeMap<String, Activity> {
        self.state()
            .runs
            .iter()
            .filter_map(|(id, handle)| Some((id.clone(), lock(&handle.activity).clone()?)))
            .collect()
    }

    /// The whole transcript of a task that runs here.
    pub fn transcript(&self, task: &str) -> Option<Vec<LiveEntry>> {
        let handle = self.state().runs.get(task)?.clone();
        Some(handle.live.all())
    }

    /// The owner's words for the next prompt; false when the task does not run
    /// here.
    pub fn words(&self, task: &str, text: &str) -> bool {
        let state = self.state();
        let Some(handle) = state.runs.get(task) else {
            return false;
        };
        if *handle.signal.borrow() == Signal::Stop {
            return false;
        }
        lock(&handle.words).push(text.to_owned());
        true
    }

    pub fn stop(&self, task: &str) -> bool {
        match self.state().runs.get(task) {
            Some(handle) => {
                handle.raise(Signal::Stop);
                true
            }
            None => false,
        }
    }

    /// Streams these to the hub: what runs now, and once the transcript of
    /// what ran here.
    pub fn watch(&self, tasks: Vec<String>) {
        let mut state = self.state();
        let tasks: BTreeSet<String> = tasks.into_iter().collect();
        for id in tasks.difference(&state.watched) {
            if let Some(handle) = state.runs.get(id) {
                handle.live.watch();
            } else if let Some(stream) = &state.stream
                // It becomes a file name.
                && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            {
                let entries = live::tail(&stream.sessions.join(format!("{id}.jsonl")));
                if !entries.is_empty() {
                    let frame = LiveFrame {
                        task: id.clone(),
                        host: stream.host.clone(),
                        reset: true,
                        entries,
                    };
                    // A watcher who missed it asks again by watching again.
                    let _ = stream.frames.try_send(frame);
                }
            }
        }
        state.watched = tasks;
    }

    /// Where the frames of watched tasks go.
    pub fn stream_to(&self, ctx: &Ctx, frames: mpsc::Sender<LiveFrame>) {
        self.stream(Stream {
            frames,
            host: ctx.local.host.clone(),
            sessions: ctx.home.path("sessions"),
        });
    }

    fn stream(&self, stream: Stream) {
        if self.state().stream.replace(stream).is_none() {
            tokio::spawn(flush(Arc::downgrade(&self.shared)));
        }
    }

    /// Gives the runs `grace` to end their turns, then cancels what is left;
    /// their tasks go back to the queue with their sessions.
    pub async fn drain(&self, grace: Duration) {
        self.raise_all(Signal::Drain);
        if timeout(grace, self.idle()).await.is_ok() {
            return;
        }
        self.raise_all(Signal::Cancel);
        if timeout(DRAIN_AFTER_CANCEL, self.idle()).await.is_err() {
            tracing::warn!(runs = ?self.running(), "runs did not end");
        }
    }

    fn raise_all(&self, level: Signal) {
        let mut state = self.state();
        state.draining = true;
        for handle in state.runs.values() {
            handle.raise(level);
        }
    }

    async fn idle(&self) {
        loop {
            let left = self.shared.left.notified();
            tokio::pin!(left);
            left.as_mut().enable();
            if self.state().runs.is_empty() {
                return;
            }
            left.await;
        }
    }

    /// None when the task runs already.
    fn register(&self, id: &str, sessions: &Path) -> Option<Arc<Handle>> {
        let mut state = self.state();
        if state.runs.contains_key(id) {
            return None;
        }
        let first = if state.draining {
            Signal::Drain
        } else {
            Signal::Go
        };
        let handle = Arc::new(Handle {
            signal: watch::Sender::new(first),
            words: Mutex::default(),
            activity: Mutex::default(),
            live: Transcript::open(sessions.join(format!("{id}.jsonl"))),
        });
        if state.watched.contains(id) {
            handle.live.watch();
        }
        state.runs.insert(id.to_owned(), handle.clone());
        Some(handle)
    }

    fn leave(&self, id: &str) {
        let mut state = self.state();
        if let Some(handle) = state.runs.remove(id)
            && let Some(stream) = &state.stream
            && state.watched.contains(id)
        {
            send(stream, id, &handle.live);
        }
        drop(state);
        self.shared.left.notify_waiters();
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.shared.state)
    }
}

async fn flush(shared: Weak<Shared>) {
    let mut every = tokio::time::interval(FRAME_EVERY);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let mut state = lock(&shared.state);
        let Some(stream) = &state.stream else {
            return;
        };
        if stream.frames.is_closed() {
            state.stream = None;
            return;
        }
        for id in &state.watched {
            if let Some(handle) = state.runs.get(id) {
                send(stream, id, &handle.live);
            }
        }
    }
}

fn send(stream: &Stream, task: &str, live: &Transcript) {
    let Some((reset, entries)) = live.changes() else {
        return;
    };
    let frame = LiveFrame {
        task: task.to_owned(),
        host: stream.host.clone(),
        reset,
        entries,
    };
    // What did not fit comes again with a whole snapshot.
    if stream.frames.try_send(frame).is_err() {
        live.watch();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How long a run may take.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// Without an update for this long the run ends.
    pub stall: Option<Duration>,
    /// Then the handover is asked for.
    pub work: Duration,
    /// Then the run is stopped.
    pub hard: Duration,
}

impl Limits {
    pub(crate) fn of(run: &RunSettings) -> Self {
        let minutes = |n: u32| Duration::from_secs(u64::from(n) * 60);
        let hard = minutes(run.timeout_minutes.max(1));
        let checkpoint = minutes(run.checkpoint_minutes);
        Self {
            stall: (run.stall_minutes > 0).then(|| minutes(run.stall_minutes)),
            work: if checkpoint < hard {
                hard - checkpoint
            } else {
                hard
            },
            hard,
        }
    }
}

/// Runs a task whose claim is committed, in the background.
pub fn start(ctx: &Arc<Ctx>, task: Task) {
    start_with(ctx, task, Arc::new(Acp));
}

pub(crate) fn start_with(ctx: &Arc<Ctx>, task: Task, agents: Arc<dyn Agents>) {
    let id = task.meta.id.clone();
    let Some(handle) = ctx.runs.register(&id, &ctx.home.path("sessions")) else {
        tracing::warn!(task = %id, "runs already");
        return;
    };
    let ctx = ctx.clone();
    tokio::spawn(async move {
        // Also leaves the list of runs when the run panics.
        let _leaving = Leaving {
            ctx: ctx.clone(),
            id,
        };
        Run::new(ctx, task, handle, agents).run().await;
    });
}

struct Leaving {
    ctx: Arc<Ctx>,
    id: String,
}

impl Drop for Leaving {
    fn drop(&mut self) {
        self.ctx.runs.leave(&self.id);
    }
}

/// How a run ends.
#[expect(clippy::large_enum_variant, reason = "one per run, moved once")]
enum End {
    Finished(RunResult),
    Failed(String),
    /// The task goes back to the queue; no attempt is counted.
    Release {
        note: String,
        not_before: Option<Timestamp>,
    },
    /// The task is not this run's any more.
    Stopped,
}

impl End {
    fn release(why: &str) -> Self {
        Self::Release {
            note: format!("{why}; it goes on in its session."),
            not_before: None,
        }
    }

    fn signalled(level: Signal) -> Self {
        match level {
            Signal::Stop => Self::Stopped,
            _ => Self::release(DRAINED),
        }
    }
}

enum Turned {
    Ended(Result<StopReason, niuma_acp::Error>),
    Stalled,
    Deadline,
    Interrupted(Signal),
}

/// The folder in Niuma's own that holds the temporary files of the runs, on
/// disk: `/tmp` is memory on many Linux systems, and nobody empties it.
pub(crate) const TEMPORARY: &str = "tmp";

/// Removes temporary files. What cannot be removed waits for the next start.
pub(crate) async fn remove_temporary(folder: PathBuf) {
    let removed = tokio::task::spawn_blocking(move || match fs::remove_dir_all(&folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            tracing::warn!("cannot remove {}: {error}", folder.display());
        }
        _ => {}
    });
    let _ = removed.await;
}

/// The state of one run.
struct Run {
    ctx: Arc<Ctx>,
    agents: Arc<dyn Agents>,
    handle: Arc<Handle>,
    signal: watch::Receiver<Signal>,
    task: Task,
    /// The task is this run's while it is claimed here since then.
    started: Timestamp,
    /// The slot of the `finish` tool.
    result: Arc<Mutex<Option<RunResult>>>,
    limits: Limits,
    work: Instant,
    hard: Instant,
    build: Vec<(String, String)>,
    /// Keeps the live entries of this run apart from earlier ones.
    nonce: u32,
    turns: u32,
    reminders: u32,
    /// The last message of the agent: its id and text.
    message: (String, String),
    tool_calls: HashSet<String>,
}

impl Run {
    fn new(ctx: Arc<Ctx>, task: Task, handle: Arc<Handle>, agents: Arc<dyn Agents>) -> Self {
        let limits = agents.limits(&ctx.settings().runs);
        let began = Instant::now();
        let build = ctx
            .governor
            .build_env(ctx.runs.running().len(), task.meta.heavy);
        Self {
            signal: handle.signal.subscribe(),
            started: task.meta.started.unwrap_or(task.meta.updated),
            result: Arc::default(),
            limits,
            work: began + limits.work,
            hard: began + limits.hard,
            build,
            nonce: rand::random(),
            turns: 0,
            reminders: 0,
            message: (String::new(), String::new()),
            tool_calls: HashSet::new(),
            ctx,
            agents,
            handle,
            task,
        }
    }

    async fn run(mut self) {
        let (end, workspace) = self.execute().await;
        remove_temporary(self.temporary()).await;
        self.conclude(end, workspace.as_ref()).await;
    }

    async fn execute(&mut self) -> (End, Option<Workspace>) {
        if let Some(end) = self.interrupted() {
            return (end, None);
        }
        let project = self.project();
        let mut signal = self.signal.clone();
        let prepared = tokio::select! {
            prepared = workspace::prepare(&self.ctx, &self.task, project.as_ref()) => prepared,
            level = reached(&mut signal, Signal::Cancel) => return (End::signalled(level), None),
        };
        let workspace = match prepared {
            Ok(workspace) => workspace,
            Err(error) => {
                let message = tr!(
                    self.ctx.settings(),
                    "准备工作目录失败：{}",
                    "cannot prepare the working directory: {}",
                    format!("{error:#}")
                );
                return (End::Failed(message), None);
            }
        };
        // The forge tools and later events find the task by its branch.
        if self.task.meta.branch.is_none()
            && matches!(workspace.kind, Kind::Clone | Kind::Worktree)
            && workspace.branch != workspace.default_branch
            && let Some(branch) = workspace.branch.clone()
        {
            self.update(|task| task.meta.branch = Some(branch.clone()))
                .await;
        }
        let end = self.converse(&workspace).await;
        (end, Some(workspace))
    }

    /// Tries the runtimes and their accounts until one can run the task.
    async fn converse(&mut self, workspace: &Workspace) -> End {
        let order = self.order();
        if order.is_empty() {
            return End::Failed(tr!(
                self.ctx.settings(),
                "这台机器上没有这个任务能用的 runtime",
                "no runtime of this task is installed on this machine"
            ));
        }
        let mut excluded: Vec<AccountId> = Vec::new();
        let mut reset = None;
        'runtimes: for runtime in &order {
            loop {
                if let Some(end) = self.interrupted() {
                    return end;
                }
                if !excluded.is_empty()
                    && let Some(why) = self.resting()
                {
                    return End::release(why);
                }
                let account = match self.ctx.accounts.pick(&self.ctx, runtime) {
                    Pick::Use(account) if !excluded.contains(&account) => account,
                    Pick::Use(_) => break,
                    Pick::Wait(until) => {
                        reset = [reset, until].into_iter().flatten().min();
                        break;
                    }
                };
                let failure = match self.attempt(&account, workspace).await {
                    Ok(end) => return end,
                    Err(failure) => failure,
                };
                // Who stops the daemon may stop its agents with it (systemd
                // signals the whole service): not a failure of the task.
                if self.ctx.stopping() {
                    return self.finished_or(End::release(DRAINED));
                }
                match ask::report(&self.ctx, &account, &failure).await {
                    Some(Fault::Quota { until }) => {
                        reset = [reset, Some(until)].into_iter().flatten().min();
                    }
                    Some(Fault::Login) => {}
                    Some(Fault::Network) | None => return End::Failed(failure),
                }
                excluded.push(account);
                if excluded.len() > MAX_HOPS {
                    break 'runtimes;
                }
            }
        }
        let now = self.ctx.now();
        let not_before = reset
            .filter(|at| *at > now)
            .unwrap_or_else(|| now + PARKED_RETRY);
        End::Release {
            note: "No account can run it now.".to_owned(),
            not_before: Some(not_before),
        }
    }

    /// One session on `account`. `Err` is a failure the account may be at
    /// fault for.
    async fn attempt(&mut self, account: &AccountId, workspace: &Workspace) -> Result<End, String> {
        let settings = self.ctx.settings();
        let meta = &self.task.meta;
        let public = meta.trust == Trust::Public;
        let policy = Policy {
            default_branch: workspace.default_branch.clone(),
            unlocked: meta.gate_override.is_some(),
            public: public || tasks::reads_only(meta),
            extra: settings.gates.extra.clone(),
        };
        let prepared = self
            .env(account, &policy)
            .and_then(|env| Ok((env, Shims::install(&self.ctx.home)?)));
        let (env, shims) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return Ok(End::Failed(format!("{error:#}"))),
        };
        *lock(&self.result) = None;
        let mut tools = vec![finish_tool(self.result.clone())];
        tools.extend(github::tools::tools(
            self.ctx.clone(),
            &self.task,
            &workspace.dir,
        ));
        tools.extend(github::notes::tools(self.ctx.clone(), &self.task));
        tools.extend(flows::tools(&self.ctx, &self.task));
        let toolbox = Arc::new(ToolBox(tools));
        let definitions = toolbox.list();
        let key = self.ctx.loopback.open(toolbox);
        let mcp_servers = match self.servers(&key, public) {
            Ok(servers) => servers,
            Err(error) => return Ok(End::Failed(format!("{error:#}"))),
        };
        let meta = &self.task.meta;
        let host = self.ctx.local.host.clone();
        let resume = meta
            .session
            .as_ref()
            .filter(|session| {
                session.host == host
                    && session.runtime == account.runtime
                    && Path::new(&session.cwd) == workspace.dir
            })
            .map(|session| session.id.clone());
        let installed = self.agents.runtimes(&self.ctx);
        let (model, effort) =
            runtimes::choice_for(&settings, &self.task, &account.runtime, &installed);
        let opening = Opening {
            account: account.clone(),
            cwd: workspace.dir.clone(),
            env,
            path_prefix: Some(shims),
            mcp_servers,
            permissions: ask::answering(move |request| gate::answer(request, &policy)),
            resume,
            model,
            effort,
            unattended: true,
        };
        let mut signal = self.signal.clone();
        let opened = tokio::select! {
            opened = self.agents.open(&self.ctx, opening) => opened,
            level = reached(&mut signal, Signal::Cancel) => return Ok(End::signalled(level)),
        };
        let conversation = opened.map_err(|error| ask::error_text(&error))?;

        let session = SessionRef {
            runtime: account.runtime.clone(),
            id: conversation.id().to_owned(),
            host,
            cwd: workspace.dir.to_string_lossy().into_owned(),
        };
        let model = conversation.model().map(str::to_owned);
        let effort = conversation.effort().map(str::to_owned);
        self.update(|task| {
            task.meta.session = Some(session.clone());
            task.meta.account = Some(account.id.clone());
            task.meta.model.clone_from(&model);
            task.meta.effort.clone_from(&effort);
        })
        .await;

        let said = self.refresh();
        let first = self.first_prompt(conversation.resumed(), workspace, &definitions);
        if said || !self.task.meta.extra.is_empty() {
            self.heard().await;
        }
        self.reminders = 0;
        let end = self.turns(&*conversation, workspace, first).await;
        ask::close(conversation).await;
        drop(key);
        end
    }

    fn first_prompt(&self, resumed: bool, workspace: &Workspace, tools: &[ToolDef]) -> String {
        let settings = self.ctx.settings();
        let project = self.project();
        let facts = prompt::Facts {
            task: &self.task,
            project: project.as_ref(),
            workspace,
            settings: &settings,
            host: &self.ctx.local.host,
            tools,
            build: &self.build,
            work_minutes: self.limits.work.as_secs() / 60,
            hard_minutes: self.limits.hard.as_secs() / 60,
            now: self.ctx.now(),
        };
        if resumed {
            prompt::resumed(&facts, &self.news())
        } else {
            prompt::full(self.ctx.store(), &facts)
        }
    }

    /// Prompts the session until it has a result, or the run has to end.
    async fn turns(
        &mut self,
        conversation: &dyn Conversation,
        workspace: &Workspace,
        mut next: String,
    ) -> Result<End, String> {
        let public = self.task.meta.trust == Trust::Public;
        let mut checkpoint = false;
        let mut worked = false;
        loop {
            self.mark_seen();
            let deadline = if checkpoint { self.hard } else { self.work };
            let ended = match self.turn(conversation, next, deadline).await {
                Turned::Ended(ended) => ended,
                Turned::Interrupted(Signal::Stop) => return Ok(End::Stopped),
                Turned::Interrupted(_) => return Ok(self.finished_or(End::release(DRAINED))),
                Turned::Stalled => {
                    let minutes = self.limits.stall.unwrap_or_default().as_secs() / 60;
                    let message = tr!(
                        self.ctx.settings(),
                        "agent {} 分钟没有任何动静",
                        "no update from the agent for {} minutes",
                        minutes
                    );
                    return Ok(self.finished_or(End::Failed(message)));
                }
                Turned::Deadline if !checkpoint && self.work < self.hard => {
                    if let Some(result) = self.result() {
                        return Ok(End::Finished(result));
                    }
                    if let Some(why) = self.halted() {
                        return Ok(End::release(why));
                    }
                    checkpoint = true;
                    self.message.1.clear();
                    let minutes = (self.limits.hard - self.limits.work).as_secs() / 60;
                    next = prompt::checkpoint(minutes);
                    continue;
                }
                Turned::Deadline => return Ok(self.out_of_time(checkpoint).await),
            };
            match ended {
                Ok(StopReason::Failed(message)) => return Err(message),
                Ok(StopReason::Refusal) => {
                    let message = tr!(
                        self.ctx.settings(),
                        "模型拒绝了这个请求",
                        "the model refused the request"
                    );
                    return Ok(self.finished_or(End::Failed(message)));
                }
                Ok(_) => {}
                Err(niuma_acp::Error::AuthRequired { .. }) => {
                    return Err("authentication required".to_owned());
                }
                Err(error) => return Err(error.to_string()),
            }
            if !worked {
                worked = true;
                if let Some(session) = &self.task.meta.session
                    && let Some(account) = &self.task.meta.account
                {
                    let account = AccountId {
                        runtime: session.runtime.clone(),
                        id: account.clone(),
                    };
                    self.ctx.accounts.clear(&self.ctx, &account);
                }
            }
            if *self.signal.borrow() == Signal::Stop {
                return Ok(End::Stopped);
            }
            if checkpoint {
                return Ok(self.out_of_time(true).await);
            }
            let words = std::mem::take(&mut *lock(&self.handle.words));
            let result = self.result();
            if let Some(why) = self.halted() {
                let now = self.ctx.now();
                let result = result.or_else(|| result::fenced(&self.message.1, now)?.ok());
                return Ok(result.map_or_else(|| End::release(why), End::Finished));
            }
            if !words.is_empty() {
                self.follow_picks(conversation).await;
                self.heard().await;
                next = prompt::words(&words);
                continue;
            }
            let remind = self.reminders < self.ctx.settings().runs.reminders;
            match result {
                Some(result) => {
                    if result.status == RunStatus::Done
                        && remind
                        && let Some(unsaved) = workspace.unsaved(public).await
                    {
                        self.reminders += 1;
                        next = prompt::unsaved(&unsaved);
                        continue;
                    }
                    return Ok(End::Finished(result));
                }
                None if remind => {
                    self.reminders += 1;
                    next = prompt::reminder(workspace.unsaved(public).await.as_deref());
                }
                None => return Ok(self.without_finish()),
            }
        }
    }

    /// The result of an agent that never called `finish`, from its last
    /// message.
    fn without_finish(&self) -> End {
        let settings = self.ctx.settings();
        match result::fenced(&self.message.1, self.ctx.now()) {
            Some(Ok(result)) => End::Finished(result),
            Some(Err(why)) => End::Failed(tr!(
                settings,
                "最后给出的结果用不了：{}",
                "the result in the last message is not usable: {}",
                why
            )),
            None => End::Failed(tr!(
                settings,
                "agent 结束了，但没有报告结果",
                "the agent ended without reporting a result"
            )),
        }
    }

    async fn out_of_time(&mut self, asked: bool) -> End {
        if let Some(result) = self.result() {
            return End::Finished(result);
        }
        let handover = self.message.1.trim().to_owned();
        if asked && !handover.is_empty() {
            let settings = self.ctx.settings();
            let zone = TimeZone::get(&settings.owner.timezone).unwrap_or(TimeZone::UTC);
            let time = self.ctx.now().to_zoned_datetime(zone);
            let heading = format!("Handover {}", time.strftime("%Y-%m-%d %H:%M"));
            self.update(|task| store::append_section(&mut task.body, &heading, &handover))
                .await;
        }
        End::Failed(tr!(
            self.ctx.settings(),
            "超过了 {} 分钟的运行时限",
            "the run passed its limit of {} minutes",
            self.limits.hard.as_secs() / 60
        ))
    }

    /// One turn, cancelled when it stalls, passes `deadline` or the run is told
    /// to end.
    async fn turn(
        &mut self,
        conversation: &dyn Conversation,
        text: String,
        deadline: Instant,
    ) -> Turned {
        self.turns += 1;
        let prefix = format!("{:08x}-{}-", self.nonce, self.turns);
        let block = LiveBlock::Prompt { text: text.clone() };
        self.handle
            .live
            .put(format!("{prefix}prompt"), block, self.ctx.now());
        // The next message starts over, whatever its id.
        self.message.0.clear();
        let (sender, mut updates) = mpsc::channel(64);
        let mut turn = conversation.prompt(text, sender);
        let mut signal = self.signal.clone();
        let mut last = Instant::now();
        let turned = loop {
            let stall = self.limits.stall.map(|after| last + after);
            tokio::select! {
                biased;
                level = reached(&mut signal, Signal::Cancel) => break Turned::Interrupted(level),
                ended = &mut turn => break Turned::Ended(ended),
                () = sleep_until(deadline) => break Turned::Deadline,
                Some(update) = updates.recv() => {
                    last = Instant::now();
                    self.take(&prefix, &update);
                }
                () = sleep_until(stall.unwrap_or(deadline)), if stall.is_some() => {
                    break Turned::Stalled;
                }
            }
        };
        if matches!(turned, Turned::Ended(_)) {
            while let Ok(update) = updates.try_recv() {
                self.take(&prefix, &update);
            }
        } else {
            ask::cancel(conversation, &mut turn, &mut updates, |update| {
                self.take(&prefix, &update);
            })
            .await;
        }
        self.handle.live.save();
        turned
    }

    fn take(&mut self, prefix: &str, update: &Update) {
        let now = self.ctx.now();
        self.handle.live.update(prefix, update, now);
        let mut slot = lock(&self.handle.activity);
        let activity = || Activity {
            at: now,
            step: String::new(),
            steps: 0,
            plan: Vec::new(),
        };
        match update {
            Update::Message { id, text } => {
                if self.message.0 != *id {
                    self.message.0.clone_from(id);
                    self.message.1.clear();
                }
                live::apply(&mut self.message.1, text);
                let said = self.message.1.lines().rev().find(|l| !l.trim().is_empty());
                if let Some(said) = said {
                    let activity = slot.get_or_insert_with(activity);
                    activity.step = said.trim().chars().take(STEP_LIMIT).collect();
                    activity.at = now;
                }
            }
            Update::Tool { id, title, .. } => {
                let activity = slot.get_or_insert_with(activity);
                if !self.tool_calls.contains(id) {
                    self.tool_calls.insert(id.clone());
                    activity.steps += 1;
                }
                let title = title.lines().next().unwrap_or_default();
                activity.step = title.chars().take(STEP_LIMIT).collect();
                activity.at = now;
            }
            Update::Plan(items) => {
                let activity = slot.get_or_insert_with(activity);
                activity.plan = live::plan(items);
                activity.at = now;
            }
            _ => {}
        }
    }

    async fn conclude(&self, end: End, workspace: Option<&Workspace>) {
        let ctx = &self.ctx;
        self.handle.live.save();
        // What the agent wrote into the data folder.
        if let Err(error) = ctx.push().await {
            tracing::warn!("{error:#}");
        }
        let id = &self.task.meta.id;
        let written = match end {
            End::Stopped => Ok(()),
            End::Release { note, not_before } => {
                let now = ctx.now();
                ctx.edit(&format!("release {id}"), |store| {
                    let host = &ctx.local.host;
                    tasks::release(store, id, host, self.started, &note, not_before, now)?;
                    Ok(((), Vec::new()))
                })
                .await
            }
            End::Finished(mut result) => {
                let own = ctx.home.path("work").join(id);
                let roots: Vec<&Path> = workspace
                    .iter()
                    .map(|workspace| workspace.dir.as_path())
                    .chain([own.as_path()])
                    .collect();
                result.attachments = result::upload(ctx, &roots, &result.attachments).await;
                self.settle(Outcome::Result(result)).await
            }
            End::Failed(message) => {
                let jitter = rand::random();
                self.settle(Outcome::Error { message, jitter }).await
            }
        };
        // The task stays active here without a run, so the next tick requeues it.
        if let Err(error) = written {
            tracing::warn!(task = %id, "cannot record the run: {error:#}");
        }
        ctx.nudge();
    }

    async fn settle(&self, outcome: Outcome) -> Result<()> {
        let ctx = &self.ctx;
        let id = &self.task.meta.id;
        let now = ctx.now();
        ctx.edit(&format!("settle {id}"), |store| {
            let (host, tag) = (&ctx.local.host, ctx.local.tag);
            let events = tasks::settle(store, id, host, self.started, outcome.clone(), tag, now)?;
            Ok(((), events))
        })
        .await
    }

    /// Changes the task in its file, while it is still this run's.
    async fn update(&mut self, mut change: impl FnMut(&mut Task)) {
        change(&mut self.task);
        let ctx = &self.ctx;
        let id = &self.task.meta.id;
        let now = ctx.now();
        let written = ctx
            .edit(&format!("run {id}"), |store| {
                if let Some(mut task) = claimed(store, id, &ctx.local.host, self.started)? {
                    change(&mut task);
                    task.meta.updated = now;
                    store.put_task(&task)?;
                }
                Ok(((), Vec::new()))
            })
            .await;
        if let Err(error) = written {
            tracing::warn!(task = %id, "cannot write: {error:#}");
        }
    }

    /// Reads the task as it is now, for a first prompt. Its words are in the
    /// body then; returns whether there were any waiting.
    fn refresh(&mut self) -> bool {
        let said = !std::mem::take(&mut *lock(&self.handle.words)).is_empty();
        match claimed(
            self.ctx.store(),
            &self.task.meta.id,
            &self.ctx.local.host,
            self.started,
        ) {
            Ok(Some(task)) => self.task = task,
            Ok(None) => {}
            Err(error) => tracing::warn!("{error:#}"),
        }
        said
    }

    /// Goes on with the model and thinking level picked since the session
    /// opened. Another runtime has to wait for the next run.
    async fn follow_picks(&mut self, conversation: &dyn Conversation) {
        let id = &self.task.meta.id;
        let host = &self.ctx.local.host;
        let Ok(Some(task)) = claimed(self.ctx.store(), id, host, self.started) else {
            return;
        };
        let (now, held) = (task.meta, &mut self.task.meta);
        let running = held.session.as_ref().map(|session| &session.runtime);
        if now.runtime.is_some() && now.runtime.as_ref() != running {
            return;
        }
        let model = now
            .model_pin
            .filter(|pin| held.model_pin.as_ref() != Some(pin));
        let effort = now
            .effort_pin
            .filter(|pin| held.effort_pin.as_ref() != Some(pin));
        conversation
            .switch(model.as_deref(), effort.as_deref())
            .await;
        held.model_pin = model.or(held.model_pin.take());
        held.effort_pin = effort.or(held.effort_pin.take());
    }

    /// The prompt carries the owner's words, so the result covers them.
    async fn heard(&self) {
        let id = &self.task.meta.id;
        let heard = self
            .ctx
            .edit(&format!("heard {id}"), |store| {
                tasks::heard(store, id)?;
                Ok(((), Vec::new()))
            })
            .await;
        if let Err(error) = heard {
            tracing::warn!(task = %id, "cannot write: {error:#}");
        }
    }

    /// Where is kept how much of the body the session has seen.
    fn seen(&self) -> PathBuf {
        let id = &self.task.meta.id;
        self.ctx.home.path(&format!("sessions/{id}.seen"))
    }

    fn mark_seen(&self) {
        let Ok(Some(task)) = self.ctx.store().task(&self.task.meta.id) else {
            return;
        };
        let length = task.body.trim_end().len().to_string();
        if let Err(error) = fs::write(self.seen(), length) {
            tracing::warn!(%error, "cannot keep what the session has seen");
        }
    }

    /// What the body says that the session has not seen.
    fn news(&self) -> String {
        let body = &self.task.body;
        let seen = fs::read_to_string(self.seen())
            .ok()
            .and_then(|length| length.parse::<usize>().ok())
            .unwrap_or(0);
        body.get(seen..).unwrap_or(body).trim().to_owned()
    }

    fn result(&self) -> Option<RunResult> {
        lock(&self.result).clone()
    }

    /// A result already given counts, however the run ends.
    fn finished_or(&self, end: End) -> End {
        self.result().map_or(end, End::Finished)
    }

    /// The end the signals call for before a session starts.
    fn interrupted(&self) -> Option<End> {
        let level = *self.signal.borrow();
        (level >= Signal::Drain).then(|| End::signalled(level))
    }

    /// Why no further prompt is sent now.
    fn halted(&self) -> Option<&'static str> {
        if self.ctx.stopping() || *self.signal.borrow() >= Signal::Drain {
            return Some(DRAINED);
        }
        self.resting()
    }

    fn resting(&self) -> Option<&'static str> {
        let meta = &self.task.meta;
        let project = self.project();
        rest::may_start(
            &self.ctx.settings(),
            project.as_ref(),
            &meta.source,
            meta.priority,
            self.ctx.now(),
        )
        .err()
        .map(|_| "The rest hours began during the run")
    }

    fn project(&self) -> Option<Project> {
        let slug = self.task.meta.project.as_ref()?;
        self.ctx
            .projects()
            .into_iter()
            .find(|project| project.slug == *slug)
    }

    /// The installed runtimes of the task, that of its session first.
    fn order(&self) -> Vec<String> {
        let settings = self.ctx.settings();
        let mut order = runtimes::order_for(&settings, &self.ctx.projects(), &self.task);
        let installed = self.agents.runtimes(&self.ctx);
        order.retain(|runtime| installed.contains(runtime));
        if let Some(session) = &self.task.meta.session
            && session.host == self.ctx.local.host
            && let Some(at) = order.iter().position(|id| *id == session.runtime)
        {
            order[..=at].rotate_right(1);
        }
        order
    }

    fn temporary(&self) -> PathBuf {
        self.ctx.home.path(TEMPORARY).join(&self.task.meta.id)
    }

    /// The environment of the agent's process.
    fn env(&self, account: &AccountId, policy: &Policy) -> Result<Vec<(String, String)>> {
        let path = catalog::service_path().to_string_lossy().into_owned();
        let temporary = self.temporary();
        fs::create_dir_all(&temporary)
            .with_context(|| format!("cannot create {}", temporary.display()))?;
        let mut env = vec![
            ("PATH".to_owned(), path),
            (
                "NIUMA_GATE".to_owned(),
                serde_json::to_string(policy).context("cannot write the policy")?,
            ),
            ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
            (
                "TMPDIR".to_owned(),
                temporary.to_string_lossy().into_owned(),
            ),
        ];
        env.extend(self.ctx.accounts.env(&self.ctx, account)?);
        env.extend(self.build.iter().cloned());
        let secrets = self.ctx.secrets();
        if !policy.public
            && let Some(repo) = &self.task.meta.repo
            && let Some(base) = secrets.get(forgejo::URL_SECRET)
        {
            let url = format!("{}/{repo}.git", base.trim_end_matches('/'));
            env.extend(workspace::auth(&secrets, &url));
        }
        Ok(env)
    }

    /// `niuma` and the owner's MCP servers.
    fn servers(&self, key: &RunKey, public: bool) -> Result<Vec<McpServer>> {
        let mut servers = vec![McpServer::Stdio {
            name: "niuma".to_owned(),
            command: niumad_path()?,
            args: vec!["mcp".to_owned()],
            env: vec![("NIUMA_RUN".to_owned(), serde_json::to_string(key)?)],
        }];
        for server in &self.ctx.settings().mcp_servers {
            if server.disabled || server.name == "niuma" {
                continue;
            }
            let (McpTransport::Stdio { env: values, .. }
            | McpTransport::Http {
                headers: values, ..
            }) = &server.transport;
            // A run started by outsiders gets no shared secret.
            if public && values.values().any(|value| value.contains("${")) {
                continue;
            }
            let values = values
                .iter()
                .map(|(name, value)| Ok((name.clone(), self.ctx.expand(value)?)))
                .collect::<Result<Vec<_>>>();
            let values = match values {
                Ok(values) => values,
                // One missing secret does not stop the work.
                Err(error) => {
                    tracing::warn!(server = server.name, "{error:#}");
                    continue;
                }
            };
            let name = server.name.clone();
            servers.push(match &server.transport {
                McpTransport::Stdio { command, args, .. } => McpServer::Stdio {
                    name,
                    command: catalog::locate(command).unwrap_or_else(|| command.into()),
                    args: args.clone(),
                    env: values,
                },
                McpTransport::Http { url, .. } => McpServer::Http {
                    name,
                    url: url.clone(),
                    headers: values,
                },
            });
        }
        Ok(servers)
    }
}

/// The task while this claim of it holds.
fn claimed(store: &Store, id: &str, host: &str, started: Timestamp) -> Result<Option<Task>> {
    Ok(store.task(id)?.filter(|task| {
        task.state == TaskState::Active
            && task.meta.claimed_by.as_deref() == Some(host)
            && task.meta.started == Some(started)
    }))
}

/// The signal once it is at least `level`.
async fn reached(signal: &mut watch::Receiver<Signal>, level: Signal) -> Signal {
    let reached = signal.wait_for(|now| *now >= level).await.map(|now| *now);
    match reached {
        Ok(now) => now,
        // Its sender lives as long as the run.
        Err(_) => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use futures_util::{FutureExt as _, future::BoxFuture};
    use niuma_acp::Text;
    use niuma_core::{Account, EventKind, NewTask, Settings, Source};
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        ask::Turn,
        testing::{self, Hub},
    };

    /// Noon and half past eleven at night in the owner's zone.
    const DAY: &str = "2030-01-02T04:00:00Z";
    const NIGHT: &str = "2030-01-02T15:30:00Z";

    #[derive(Clone)]
    enum Step {
        Say(String),
        Finish(Value),
        /// The owner adds to the task while the turn runs.
        Words(&'static str),
        /// The owner picks a model and a thinking level while the turn runs.
        Pick(&'static str, &'static str),
        Night,
        Stop,
        /// The daemon is told to stop.
        Shutdown,
        Fail(&'static str),
        /// Until cancelled.
        Hang,
    }

    fn done(summary: &str) -> Step {
        Step::Finish(json!({ "status": "done", "summary": summary }))
    }

    /// Plays one list of steps per turn, the last one again and again.
    struct Script {
        ctx: Arc<Ctx>,
        task: String,
        turns: Mutex<VecDeque<Vec<Step>>>,
        prompts: Mutex<Vec<String>>,
        /// The account of each session opened.
        opened: Mutex<Vec<String>>,
        /// The models and thinking levels a session was switched to.
        switched: Mutex<Vec<(Option<String>, Option<String>)>>,
        /// A file the last session left in its `TMPDIR`.
        left: Mutex<PathBuf>,
        hung: Notify,
        stall: Option<Duration>,
    }

    struct Player(Arc<Script>);

    impl Agents for Player {
        fn runtimes(&self, _: &Ctx) -> Vec<String> {
            vec!["claude".to_owned()]
        }

        fn open<'a>(
            &'a self,
            _: &'a Ctx,
            opening: Opening,
        ) -> BoxFuture<'a, Result<Box<dyn Conversation>>> {
            let mut opened = lock(&self.0.opened);
            opened.push(opening.account.id);
            let temporary = opening.env.iter().find(|(key, _)| key == "TMPDIR");
            let left = Path::new(&temporary.expect("a TMPDIR").1).join("left");
            fs::write(&left, "x").expect("the folder is there");
            *lock(&self.0.left) = left;
            let run = opening
                .mcp_servers
                .into_iter()
                .find_map(|server| match server {
                    McpServer::Stdio { env, .. } => env.into_iter().next(),
                    McpServer::Http { .. } => None,
                });
            let played = Played {
                script: self.0.clone(),
                id: format!("s{}", opened.len()),
                run: run.map(|(_, run)| run).unwrap_or_default(),
                cancelled: Arc::default(),
            };
            async { Ok(Box::new(played) as Box<dyn Conversation>) }.boxed()
        }

        fn limits(&self, run: &RunSettings) -> Limits {
            Limits {
                stall: self.0.stall,
                ..Limits::of(run)
            }
        }
    }

    struct Played {
        script: Arc<Script>,
        id: String,
        run: String,
        cancelled: Arc<Notify>,
    }

    impl Conversation for Played {
        fn id(&self) -> &str {
            &self.id
        }

        fn resumed(&self) -> bool {
            false
        }

        fn model(&self) -> Option<&str> {
            None
        }

        fn effort(&self) -> Option<&str> {
            None
        }

        fn switch<'a>(
            &'a self,
            model: Option<&'a str>,
            effort: Option<&'a str>,
        ) -> BoxFuture<'a, ()> {
            let to = (model.map(str::to_owned), effort.map(str::to_owned));
            lock(&self.script.switched).push(to);
            async {}.boxed()
        }

        fn prompt(&self, text: String, updates: mpsc::Sender<Update>) -> Turn {
            let script = self.script.clone();
            let turn = {
                let mut prompts = lock(&script.prompts);
                prompts.push(text);
                prompts.len()
            };
            let steps = {
                let mut turns = lock(&script.turns);
                if turns.len() > 1 {
                    turns.pop_front().unwrap()
                } else {
                    turns[0].clone()
                }
            };
            let (run, cancelled) = (self.run.clone(), self.cancelled.clone());
            async move {
                for step in steps {
                    match step {
                        Step::Say(said) => {
                            let update = Update::Message {
                                id: format!("m{turn}"),
                                text: Text::Delta(said),
                            };
                            updates.send(update).await.unwrap();
                        }
                        Step::Finish(arguments) => finish(&run, arguments).await,
                        Step::Words(words) => {
                            let ctx = &script.ctx;
                            ctx.edit("amend", |store| {
                                let now = ctx.now();
                                let (_, events) =
                                    tasks::amend(store, &script.task, words, "owner", None, now)?;
                                Ok(((), events))
                            })
                            .await
                            .unwrap();
                            assert!(ctx.runs.words(&script.task, words));
                        }
                        Step::Pick(model, effort) => {
                            let ctx = &script.ctx;
                            let to = tasks::Assign {
                                runtime: Some("claude"),
                                model: Some(model),
                                effort: Some(effort),
                                ..tasks::Assign::default()
                            };
                            ctx.edit("pick", |store| {
                                tasks::reassign(store, &script.task, to, ctx.now())?;
                                Ok(((), Vec::new()))
                            })
                            .await
                            .unwrap();
                        }
                        Step::Night => script.ctx.set_now(NIGHT.parse().unwrap()),
                        Step::Stop => assert!(script.ctx.runs.stop(&script.task)),
                        Step::Shutdown => script.ctx.stop(),
                        Step::Fail(message) => {
                            return Err(niuma_acp::Error::Protocol(message.to_owned()));
                        }
                        Step::Hang => {
                            script.hung.notify_one();
                            cancelled.notified().await;
                            return Ok(StopReason::Cancelled);
                        }
                    }
                }
                Ok(StopReason::EndTurn)
            }
            .boxed()
        }

        fn cancel(&self) -> BoxFuture<'_, ()> {
            self.cancelled.notify_one();
            async {}.boxed()
        }

        fn close(self: Box<Self>) -> BoxFuture<'static, ()> {
            async {}.boxed()
        }
    }

    /// Calls `finish` the way `niumad mcp` does.
    async fn finish(run: &str, arguments: Value) {
        let run: Value = serde_json::from_str(run).unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let answer: Value = client
            .post(format!("{}/call", run["url"].as_str().unwrap()))
            .bearer_auth(run["token"].as_str().unwrap())
            .json(&json!({ "name": "finish", "arguments": arguments }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(answer.get("Ok").is_some(), "{answer}");
    }

    struct Fixture {
        hub: Hub,
        ctx: Arc<Ctx>,
        script: Arc<Script>,
    }

    /// A claimed task of the owner, and an agent that plays `turns`.
    async fn fixture(accounts: &[&str], turns: Vec<Vec<Step>>) -> (Fixture, Task) {
        let hub = Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        ctx.set_now(DAY.parse().unwrap());
        let settings = Settings {
            runtime_order: vec!["claude".to_owned()],
            accounts: accounts
                .iter()
                .zip((0..).map(|at: i32| -at))
                .map(|(id, priority)| Account {
                    id: (*id).to_owned(),
                    runtime: "claude".to_owned(),
                    label: String::new(),
                    priority,
                    disabled: false,
                    env: BTreeMap::new(),
                })
                .collect(),
            ..Settings::default()
        };
        let now = ctx.now();
        let id = ctx
            .edit("set up", |store| {
                store.save_settings(&settings)?;
                let new = NewTask {
                    title: "do the thing".to_owned(),
                    ..NewTask::default()
                };
                let draft = tasks::Draft {
                    new,
                    source: Source::Owner,
                    trust: Trust::Owner,
                    parent: None,
                    depth: 0,
                    thread_key: None,
                    branch: None,
                    requires: Vec::new(),
                    heavy: false,
                    readonly: false,
                };
                let task = tasks::create(store, draft, None, now)?;
                Ok((task.meta.id, Vec::new()))
            })
            .await
            .unwrap();
        let task = ctx
            .claim("claim", |store| tasks::claim(store, &id, "mac", now))
            .await
            .unwrap()
            .unwrap();
        let script = Arc::new(Script {
            ctx: ctx.clone(),
            task: id,
            turns: Mutex::new(turns.into()),
            prompts: Mutex::default(),
            opened: Mutex::default(),
            switched: Mutex::default(),
            left: Mutex::default(),
            hung: Notify::new(),
            stall: None,
        });
        (Fixture { hub, ctx, script }, task)
    }

    impl Fixture {
        fn start(&self, task: Task) {
            start_with(&self.ctx, task, Arc::new(Player(self.script.clone())));
        }

        /// The task once no run is left.
        async fn ended(&self) -> Task {
            timeout(Duration::from_secs(20), self.ctx.runs.idle())
                .await
                .expect("the run ends");
            self.ctx.store().task(&self.script.task).unwrap().unwrap()
        }

        fn prompts(&self) -> Vec<String> {
            lock(&self.script.prompts).clone()
        }

        fn opened(&self) -> Vec<String> {
            lock(&self.script.opened).clone()
        }
    }

    async fn run(turns: Vec<Vec<Step>>) -> (Fixture, Task) {
        let (fixture, task) = fixture(&[], turns).await;
        fixture.start(task);
        let task = fixture.ended().await;
        (fixture, task)
    }

    #[tokio::test]
    async fn finish_in_the_first_turn_settles_the_task() {
        let (fixture, task) = run(vec![vec![done("did it")]]).await;

        assert_eq!(task.state, TaskState::Done);
        assert_eq!(task.meta.session.unwrap().id, "s1");
        assert_eq!(fixture.prompts().len(), 1);
        let events = fixture.hub.events();
        assert!(
            events
                .iter()
                .any(|event| event.kind == EventKind::Result && event.text == "did it")
        );
    }

    #[tokio::test]
    async fn temporary_files_go_with_the_run() {
        let (fixture, _) = run(vec![vec![done("did it")]]).await;

        let left = lock(&fixture.script.left).clone();
        assert!(left.starts_with(fixture.ctx.home.path(TEMPORARY)));
        assert!(!left.parent().unwrap().exists());
    }

    #[tokio::test]
    async fn a_turn_without_a_result_is_reminded() {
        let said = Step::Say("working".to_owned());
        let (fixture, task) = run(vec![vec![said], vec![done("did it")]]).await;

        assert_eq!(task.state, TaskState::Done);
        assert_eq!(fixture.prompts().len(), 2);
    }

    #[tokio::test]
    async fn without_finish_the_last_fenced_json_counts() {
        let json = "Here:\n```json\n{\"status\":\"done\",\"summary\":\"parsed it\"}\n```";
        let (fixture, task) = run(vec![vec![Step::Say(json.to_owned())]]).await;

        assert_eq!(task.state, TaskState::Done);
        assert_eq!(task.meta.summary.as_deref(), Some("parsed it"));
        assert_eq!(fixture.prompts().len(), 3);
    }

    #[tokio::test]
    async fn words_that_come_during_a_turn_are_prompted_next() {
        let first = vec![Step::Words("also the docs"), done("did it")];
        let (fixture, task) = run(vec![first, vec![done("did both")]]).await;

        let prompts = fixture.prompts();
        assert_eq!(prompts.len(), 2);
        assert!(prompts[1].contains("also the docs"));
        assert_eq!(task.state, TaskState::Done);
        assert_eq!(task.meta.summary.as_deref(), Some("did both"));
    }

    #[tokio::test]
    async fn a_model_picked_during_a_turn_answers_the_next_words() {
        let first = vec![Step::Pick("big", "high"), Step::Words("now this")];
        let (fixture, task) = run(vec![first, vec![done("did it")]]).await;

        let picked = (Some("big".to_owned()), Some("high".to_owned()));
        assert_eq!(*lock(&fixture.script.switched), [picked]);
        assert_eq!(fixture.opened().len(), 1);
        assert_eq!(task.meta.model_pin.as_deref(), Some("big"));
    }

    #[tokio::test]
    async fn a_rest_that_starts_mid_run_releases_the_task_with_its_session() {
        let half = Step::Say("half of it".to_owned());
        let (fixture, task) = run(vec![vec![Step::Night, half]]).await;

        assert_eq!(fixture.prompts().len(), 1);
        assert_eq!(task.state, TaskState::Inbox);
        assert_eq!(task.meta.attempt, 0);
        assert!(task.meta.session.is_some());
    }

    #[tokio::test]
    async fn a_quota_error_switches_the_account() {
        let turns = vec![
            vec![Step::Fail("usage limit reached")],
            vec![done("did it")],
        ];
        let (fixture, task) = fixture(&["first", "second"], turns).await;
        fixture.start(task);
        let task = fixture.ended().await;

        assert_eq!(fixture.opened(), ["first", "second"]);
        assert_eq!(task.state, TaskState::Done);
    }

    #[tokio::test]
    async fn with_every_account_parked_the_task_waits_for_the_reset() {
        let turns = vec![vec![Step::Fail("usage limit reached")]];
        let (fixture, task) = fixture(&["first", "second"], turns).await;
        fixture.start(task);
        let task = fixture.ended().await;

        assert_eq!(fixture.opened(), ["first", "second"]);
        assert_eq!(task.state, TaskState::Inbox);
        assert_eq!(task.meta.attempt, 0);
        assert!(task.meta.not_before > Some(DAY.parse().unwrap()));
    }

    #[tokio::test]
    async fn a_stopped_run_settles_nothing() {
        let (fixture, task) = run(vec![vec![Step::Stop, Step::Hang]]).await;

        assert_eq!(task.state, TaskState::Active);
        assert_eq!(fixture.prompts().len(), 1);
        assert!(fixture.hub.events().is_empty());
    }

    #[tokio::test]
    async fn an_agent_that_dies_with_the_daemon_is_no_failed_attempt() {
        let turns = vec![vec![Step::Shutdown, Step::Fail("the agent exited")]];
        let (_, task) = run(turns).await;

        assert_eq!(task.state, TaskState::Inbox);
        assert_eq!(task.meta.attempt, 0);
        assert!(task.meta.not_before.is_none());
        assert!(task.meta.session.is_some());
    }

    #[tokio::test]
    async fn a_silent_agent_is_a_failed_attempt() {
        let turns = vec![vec![Step::Say("thinking".to_owned()), Step::Hang]];
        let (mut fixture, task) = fixture(&[], turns).await;
        Arc::get_mut(&mut fixture.script).unwrap().stall = Some(Duration::from_millis(300));
        fixture.start(task);
        let task = fixture.ended().await;

        assert_eq!(task.state, TaskState::Inbox);
        assert_eq!(task.meta.attempt, 1);
    }

    #[tokio::test]
    async fn drain_cancels_the_turn_and_keeps_the_session() {
        let (fixture, task) = fixture(&[], vec![vec![Step::Hang]]).await;
        fixture.start(task);
        fixture.script.hung.notified().await;
        fixture.ctx.runs.drain(Duration::from_millis(50)).await;
        let task = fixture.ended().await;

        assert_eq!(task.state, TaskState::Inbox);
        assert_eq!(task.meta.attempt, 0);
        assert!(task.meta.session.is_some());
    }

    #[tokio::test]
    async fn a_watched_task_is_streamed_at_most_twice_a_second() {
        let runs = Runs::default();
        let name = format!("niumad-runs-{:016x}", rand::random::<u64>());
        let sessions = std::env::temp_dir().join(name);
        fs::create_dir_all(&sessions).unwrap();
        let (frames, mut received) = mpsc::channel(64);
        runs.stream(Stream {
            frames,
            host: "mac".to_owned(),
            sessions: sessions.clone(),
        });
        let handle = runs.register("T-0001", &sessions).unwrap();
        runs.watch(vec!["T-0001".to_owned()]);
        for _ in 0..60 {
            let update = Update::Message {
                id: "1".to_owned(),
                text: Text::Delta("x".to_owned()),
            };
            handle.live.update("a-", &update, Timestamp::UNIX_EPOCH);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        runs.leave("T-0001");

        let mut all = Vec::new();
        while let Ok(frame) = received.try_recv() {
            all.push(frame);
        }
        assert!((2..=6).contains(&all.len()), "{} frames", all.len());
        assert!(all[0].reset);
        let last = all.last().unwrap().entries.last().unwrap();
        assert_eq!(
            last.block,
            LiveBlock::Message {
                text: "x".repeat(60)
            }
        );
        fs::remove_dir_all(sessions).unwrap();
    }
}
