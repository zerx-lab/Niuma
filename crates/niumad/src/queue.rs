//! The tick every host runs: claims given back, waits, and which queued task
//! starts here.

use std::{
    collections::BTreeMap, fs, io::ErrorKind, path::Path, process::Stdio, sync::Arc, time::Duration,
};

use anyhow::Result;
use futures_util::future::join_all;
use jiff::{SignedDuration, Timestamp};
use niuma_core::{
    gates::{self, Gate},
    model::{
        AccountState, Hold, HostFrame, HostView, Project, Settings, Task, TaskState, WaitReason,
    },
    rest, schedule,
    store::Listing,
};
use niuma_hub::StreamEvent;
use serde::{Serialize, de::DeserializeOwned};
use tokio::{process::Command, time::MissedTickBehavior};
use tracing::warn;

use crate::{
    accounts::Pick, ask, ctx::Ctx, decisions, inbox, judge, look, routines, run, runtimes, status,
    tasks, upkeep,
};

const TICK: Duration = Duration::from_secs(30);
/// What running turns get to end when the daemon stops.
const GRACE: Duration = Duration::from_secs(25);
/// How long a machine with a higher priority has a new task to itself.
const PRIORITY_WINDOW: SignedDuration = SignedDuration::from_mins(2);
/// How long a task waits for the machine that has its session.
const SESSION_WINDOW: SignedDuration = SignedDuration::from_mins(10);
/// A heartbeat younger than this is of a machine that is on; they go up every
/// five minutes.
const ONLINE: SignedDuration = SignedDuration::from_mins(8);
/// A machine silent this long loses its claims.
const SILENT: SignedDuration = SignedDuration::from_mins(20);
const CHECK_EVERY: SignedDuration = SignedDuration::from_mins(2);
const CHECK_LIMIT: Duration = Duration::from_secs(60);
/// When each wait's check last ran, in `~/.niuma`.
const CHECKED: &str = "waits.json";

/// Starts the run of a claimed task: [`run::start`], or a recorder in tests.
pub(crate) type Start<'a> = &'a (dyn Fn(&Arc<Ctx>, Task) + Sync);

/// What starting a task depends on, as it is now.
pub struct View {
    pub now: Timestamp,
    /// This machine.
    pub host: String,
    pub settings: Settings,
    pub projects: Vec<Project>,
    /// Every machine's heartbeat; this one's as it is now.
    pub hosts: Vec<HostView>,
    /// The team's active tasks.
    pub active: Vec<Task>,
    /// What each runtime installed here has to run with.
    pub accounts: BTreeMap<String, Pick>,
    /// Runs this machine may have at once now.
    pub slots: usize,
    pub heavy_fits: bool,
}

impl View {
    pub fn new(ctx: &Ctx) -> Result<Self> {
        let store = ctx.store();
        let settings = ctx.settings();
        let own = status::host_view(ctx, &settings);
        let host = own.name.clone();
        let accounts = own
            .runtimes
            .iter()
            .map(|runtime| (runtime.clone(), ctx.accounts.pick(ctx, runtime)))
            .collect();
        let mut hosts = status::hosts(store);
        hosts.retain(|other| other.name != host);
        hosts.push(own);
        let active = listed(store.tasks(TaskState::Active))?;
        let mut view = Self {
            now: ctx.now(),
            host,
            projects: ctx.projects(),
            hosts,
            active,
            accounts,
            slots: 0,
            heavy_fits: false,
            settings,
        };
        let busy = view.busy();
        view.slots = ctx.governor.slots(&view.settings, &view.host, busy);
        view.heavy_fits = ctx.governor.heavy_fits(&view.settings, busy);
        Ok(view)
    }

    /// The active tasks this machine claimed.
    fn claimed(&self) -> impl Iterator<Item = &Task> {
        self.active
            .iter()
            .filter(|task| task.meta.claimed_by.as_ref() == Some(&self.host))
    }

    /// Runs on this machine: its claims, and runs that lost theirs.
    fn busy(&self) -> usize {
        let strays = self.own().map_or(0, |own| {
            own.running
                .iter()
                .filter(|id| self.claimed().all(|task| task.meta.id != **id))
                .count()
        });
        self.claimed().count() + strays
    }

    fn own(&self) -> Option<&HostView> {
        self.hosts.iter().find(|host| host.name == self.host)
    }

    fn project(&self, task: &Task) -> Option<&Project> {
        let slug = task.meta.project.as_deref()?;
        self.projects.iter().find(|project| project.slug == slug)
    }

    fn online(&self, host: &HostView) -> bool {
        host.name == self.host || self.now.duration_since(host.seen) < ONLINE
    }

    fn priority(&self, host: &str) -> i32 {
        self.settings
            .hosts
            .get(host)
            .map_or(0, |host| host.priority)
    }

    /// Whether the runtime has an account on the machine; else when one is
    /// free again.
    fn account(&self, host: &HostView, runtime: &str) -> Result<(), Option<Timestamp>> {
        if host.name == self.host {
            return match self.accounts.get(runtime) {
                Some(Pick::Use(_)) => Ok(()),
                Some(Pick::Wait(until)) => Err(*until),
                None => Err(None),
            };
        }
        // Without a configured account the runtime's own login is used.
        let mut own = host
            .accounts
            .iter()
            .filter(|a| a.runtime == runtime)
            .peekable();
        if own.peek().is_none() {
            return Ok(());
        }
        let mut until = None;
        for account in own {
            match account.state {
                AccountState::Ok => return Ok(()),
                AccountState::Cooldown if account.until.is_some_and(|at| at <= self.now) => {
                    return Ok(());
                }
                AccountState::Cooldown => until = earliest(until, account.until),
                AccountState::NeedsLogin | AccountState::Off => {}
            }
        }
        Err(until)
    }

    /// Whether the machine has what the task needs and an account to run it.
    fn can_run(&self, host: &HostView, task: &Task, order: &[String]) -> bool {
        fits(host, task)
            && order.iter().any(|runtime| {
                host.runtimes.contains(runtime) && self.account(host, runtime).is_ok()
            })
    }
}

fn earliest(a: Option<Timestamp>, b: Option<Timestamp>) -> Option<Timestamp> {
    a.into_iter().chain(b).min()
}

fn pinned(task: &Task) -> Option<&str> {
    task.meta.host.as_deref().filter(|host| *host != "any")
}

/// Whether the machine has the capability; `a|b` is either.
pub(crate) fn has(host: &HostView, need: &str) -> bool {
    need.split('|').map(str::trim).any(|tag| {
        host.caps.iter().any(|cap| cap == tag)
            || match tag.split_once(':') {
                Some(("os", os)) => host.os.eq_ignore_ascii_case(os),
                Some(("host", name)) => host.name == name,
                Some(("runtime", id)) => host.runtimes.iter().any(|runtime| runtime == id),
                _ => false,
            }
    })
}

fn fits(host: &HostView, task: &Task) -> bool {
    pinned(task).is_none_or(|pin| pin == host.name)
        && task.meta.requires.iter().all(|need| has(host, need))
}

/// Why a queued task starts on no machine now. A project's `max_parallel` is
/// not one of the reasons: it is a queue, not a hold.
pub fn hold_of(view: &View, task: &Task) -> Option<Hold> {
    let meta = &task.meta;
    let project = view.project(task);
    if project.is_some_and(|project| project.archived) {
        return Some(Hold::Archived);
    }
    if let Err(resting) = rest::may_start(
        &view.settings,
        project,
        &meta.source,
        meta.priority,
        view.now,
    ) {
        return Some(resting.into());
    }
    if let Some(until) = meta.not_before.filter(|at| *at > view.now) {
        return Some(Hold::Retry { until });
    }
    let order = runtimes::order_for(&view.settings, &view.projects, task);
    let mut installed = false;
    let mut until = None;
    for host in view.hosts.iter().filter(|host| fits(host, task)) {
        for runtime in order.iter().filter(|r| host.runtimes.contains(r)) {
            installed = true;
            match view.account(host, runtime) {
                Ok(()) => return None,
                Err(at) => until = earliest(until, at),
            }
        }
    }
    if installed {
        return Some(Hold::NoAccount { until });
    }
    let mut needs = task.meta.requires.clone();
    needs.extend(pinned(task).map(|host| format!("host:{host}")));
    if view.hosts.iter().any(|host| fits(host, task)) {
        needs.push(format!("runtime:{}", order.join("|")));
    }
    Some(Hold::NoHost { needs })
}

/// The queued tasks this machine may claim now, first first. [`has_room`]
/// says how many of them.
pub fn candidates<'a>(tasks: &'a [Task], view: &View) -> Vec<&'a Task> {
    let Some(own) = view.own() else {
        return Vec::new();
    };
    let mut found: Vec<&Task> = tasks
        .iter()
        .filter(|task| {
            task.state == TaskState::Inbox
                && hold_of(view, task).is_none()
                && starts_here(view, own, task)
        })
        .collect();
    found.sort_by(|a, b| schedule::candidate_order(a, b));
    found
}

fn starts_here(view: &View, own: &HostView, task: &Task) -> bool {
    let order = runtimes::order_for(&view.settings, &view.projects, task);
    if !view.can_run(own, task, &order)
        || (task.meta.heavy && !view.heavy_fits)
        // The planner gets a moment with a new task before it starts.
        || judge::awaits_plan(task, view.now)
    {
        return false;
    }
    let meta = &task.meta;
    let since = meta
        .not_before
        .map_or(meta.updated, |at| at.max(meta.updated));
    let waited = view.now.duration_since(since);
    if let Some(session) = &meta.session {
        if session.host == own.name {
            return true;
        }
        if waited < SESSION_WINDOW
            && view.hosts.iter().any(|host| {
                host.name == session.host && view.online(host) && view.can_run(host, task, &order)
            })
        {
            return false;
        }
    }
    if waited >= PRIORITY_WINDOW {
        return true;
    }
    let mine = view.priority(&own.name);
    !view.hosts.iter().any(|host| {
        view.priority(&host.name) > mine
            && view.online(host)
            && host.running.len() < host.max_parallel as usize
            && view.can_run(host, task, &order)
    })
}

/// Whether one more task fits, after those `started` in this tick: a free
/// slot, one heavy run here at a time, and the project's `max_parallel`.
pub fn has_room(view: &View, task: &Task, started: &[&Task]) -> bool {
    if view.busy() + started.len() >= view.slots {
        return false;
    }
    let heavy_here = view
        .claimed()
        .chain(started.iter().copied())
        .any(|other| other.meta.heavy);
    if task.meta.heavy && heavy_here {
        return false;
    }
    let Some(project) = view.project(task) else {
        return true;
    };
    project.max_parallel.is_none_or(|limit| {
        let running = view
            .active
            .iter()
            .chain(started.iter().copied())
            .filter(|other| other.meta.project.as_ref() == Some(&project.slug))
            .count();
        running < limit as usize
    })
}

/// Ticks every 30 s and on each nudge until SIGINT, SIGTERM or
/// [`Ctx::stop`], then drains the runs. SIGUSR1 asks for a restart.
pub async fn run_loop(ctx: Arc<Ctx>) -> Result<()> {
    let signal = stop_signal()?;
    let restart = restart_signal()?;
    tokio::pin!(signal);
    let mut stream = niuma_hub::host_stream(ctx.hub.clone());
    let ticking = async {
        let mut every = tokio::time::interval(TICK);
        every.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // One loop, so there are never two ticks at once; nudges during a tick
        // leave one permit behind.
        while !ctx.stopping() {
            tokio::select! {
                _ = every.tick() => {}
                () = ctx.nudged() => {}
            }
            if ctx.stopping() {
                break;
            }
            logged("tick", tick(&ctx).await);
        }
    };
    if ctx.local.primary {
        let ctx = ctx.clone();
        tokio::spawn(async move { ask::read_models(&ctx).await });
    }
    // What runs stream to whoever watches them goes out on the same socket.
    let (frames, mut outgoing) = tokio::sync::mpsc::channel(64);
    ctx.runs.stream_to(&ctx, frames);
    let listening = async {
        loop {
            tokio::select! {
                event = stream.recv() => match event {
                    Some(StreamEvent::Connected) => {
                        upkeep::settled(&ctx.home);
                        ctx.upkeep.connected();
                        ctx.nudge();
                    }
                    Some(StreamEvent::Frame(HostFrame::Inbox | HostFrame::Files)) => ctx.nudge(),
                    Some(StreamEvent::Frame(HostFrame::Watch { tasks })) => ctx.runs.watch(tasks),
                    Some(StreamEvent::Frame(HostFrame::Look { id, task, look })) => {
                        tokio::spawn(look::answer(ctx.clone(), id, task, look));
                    }
                    Some(StreamEvent::Frame(HostFrame::Command { id, command })) => {
                        tokio::spawn(upkeep::command(ctx.clone(), id, command));
                    }
                    Some(StreamEvent::Disconnected(reason)) => {
                        warn!(reason, "hub stream lost");
                        // The next watch starts from a whole transcript.
                        ctx.runs.watch(Vec::new());
                    }
                    Some(StreamEvent::Unauthorized) => warn!("the hub refuses the machine token"),
                    None => break,
                },
                Some(frame) = outgoing.recv() => {
                    stream.send(frame);
                }
            }
        }
        // The stream ended for good; the ticks go on.
        std::future::pending::<()>().await;
    };
    tokio::pin!(ticking);
    tokio::select! {
        () = &mut ticking => {}
        () = listening => {}
        () = &mut signal => {
            ctx.upkeep.stay_down();
            ctx.stop();
            ticking.await;
        }
        () = restart => {
            upkeep::restart(&ctx);
            ticking.await;
        }
    }
    let ending = async {
        ctx.runs.drain(GRACE).await;
        logged("push", ctx.push().await);
    };
    tokio::pin!(ending);
    tokio::select! {
        () = &mut ending => {}
        // Without a restart ahead the signal has come already, or nobody waits
        // for more than the end.
        () = &mut signal, if ctx.upkeep.restarting() => {
            ctx.upkeep.stay_down();
            ending.await;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn restart_signal() -> Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut asked = signal(SignalKind::user_defined1())?;
    Ok(async move {
        asked.recv().await;
    })
}

#[cfg(not(unix))]
fn restart_signal() -> Result<impl Future<Output = ()>> {
    Ok(std::future::pending())
}

#[cfg(unix)]
fn stop_signal() -> Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}

#[cfg(not(unix))]
fn stop_signal() -> Result<impl Future<Output = ()>> {
    Ok(async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            warn!(%error, "cannot listen for ctrl-c");
            std::future::pending::<()>().await;
        }
    })
}

fn logged(step: &str, result: Result<()>) {
    if let Err(error) = result {
        warn!(step, "{error:#}");
    }
}

/// One round. A failing step is logged and the others still run.
pub async fn tick(ctx: &Arc<Ctx>) -> Result<()> {
    tick_with(ctx, &|ctx, task| run::start(ctx, task)).await
}

pub(crate) async fn tick_with(ctx: &Arc<Ctx>, start: Start<'_>) -> Result<()> {
    logged("pull", ctx.pull().await);
    logged("heartbeat", status::heartbeat(ctx).await);
    logged("requeue", requeue_orphans(ctx).await);
    let primary = ctx.local.primary;
    if primary {
        logged("inbox", inbox::drain(ctx).await);
        logged("routines", routines::run_due(ctx).await);
        logged("reap", reap_silent(ctx).await);
        logged("parents", wake_parents(ctx).await);
        if !rest::state(&ctx.settings(), None, ctx.now()).resting {
            logged("planner", judge::plan_inbox(ctx).await);
        }
        logged("judge", judge::rule_open(ctx).await);
        logged("proposals", propose(ctx).await);
        logged("idle", routines::idle(ctx).await);
        logged("digest", routines::digest(ctx).await);
    }
    logged("waits", check_waits(ctx).await);
    logged("start", start_queued(ctx, start).await);
    if primary {
        logged("status", status::publish(ctx).await);
    }
    logged("push", ctx.push().await);
    Ok(())
}

async fn start_queued(ctx: &Arc<Ctx>, start: Start<'_>) -> Result<()> {
    if ctx.stopping() {
        return Ok(());
    }
    let view = View::new(ctx)?;
    let inbox = listed(ctx.store().tasks(TaskState::Inbox))?;
    let mut started = Vec::new();
    for task in candidates(&inbox, &view) {
        if ctx.stopping() {
            break;
        }
        if !has_room(&view, task, &started) {
            continue;
        }
        let id = &task.meta.id;
        let message = format!("claim {id}");
        let claim = ctx.claim(&message, |store| {
            tasks::claim(store, id, &view.host, view.now)
        });
        match claim.await {
            Ok(Some(claimed)) => {
                started.push(task);
                start(ctx, claimed);
            }
            // Another machine was first, or the hub is away.
            Ok(None) => {}
            Err(error) => warn!(task = %id, "cannot claim: {error:#}"),
        }
    }
    Ok(())
}

/// Puts an active task back without counting an attempt.
async fn release(ctx: &Ctx, task: &Task, claimed_by: &str, note: &str) -> Result<()> {
    let id = &task.meta.id;
    let started = task.meta.started.unwrap_or(task.meta.updated);
    let now = ctx.now();
    ctx.edit(&format!("requeue {id}"), |store| {
        tasks::release(store, id, claimed_by, started, note, None, now)?;
        Ok(((), Vec::new()))
    })
    .await?;
    Ok(())
}

/// Active tasks claimed here that nothing runs: the daemon restarted or a run
/// died. Claims are made after this in a tick, never before.
async fn requeue_orphans(ctx: &Ctx) -> Result<()> {
    let host = &ctx.local.host;
    let running = ctx.runs.running();
    for task in listed(ctx.store().tasks(TaskState::Active))? {
        if task.meta.claimed_by.as_ref() != Some(host) || running.contains(&task.meta.id) {
            continue;
        }
        let note = format!(
            "Requeued: nothing runs it on {host} any more (a restart or a crash). Look for partial work first."
        );
        release(ctx, &task, host, &note).await?;
    }
    Ok(())
}

/// Takes the claims of machines that stopped writing heartbeats.
async fn reap_silent(ctx: &Ctx) -> Result<()> {
    let now = ctx.now();
    let hosts = status::hosts(ctx.store());
    for task in listed(ctx.store().tasks(TaskState::Active))? {
        let Some(owner) = task.meta.claimed_by.as_deref() else {
            continue;
        };
        if owner == ctx.local.host {
            continue;
        }
        let seen = hosts.iter().find(|h| h.name == owner).map(|h| h.seen);
        // A claim is a sign of life too: its heartbeat may still be on the way.
        let last = seen
            .into_iter()
            .chain(task.meta.started)
            .max()
            .unwrap_or(task.meta.updated);
        if now.duration_since(last) < SILENT {
            continue;
        }
        let note = format!(
            "Requeued: {owner} went silent during the run. Look for partial work on the task's branch first."
        );
        release(ctx, &task, owner, &note).await?;
    }
    Ok(())
}

async fn wake_parents(ctx: &Ctx) -> Result<()> {
    let now = ctx.now();
    ctx.edit("wake parents", |store| {
        tasks::wake_parents(store, now)?;
        Ok(((), Vec::new()))
    })
    .await?;
    Ok(())
}

async fn propose(ctx: &Ctx) -> Result<()> {
    let (tag, now) = (ctx.local.tag, ctx.now());
    ctx.edit("propose tasks", |store| {
        Ok(((), decisions::propose_batch(store, tag, now)?))
    })
    .await?;
    Ok(())
}

/// Wakes a task whose time has come or whose check succeeds. A check runs on
/// the machine that has the session, else on the primary.
async fn check_waits(ctx: &Ctx) -> Result<()> {
    let now = ctx.now();
    let settings = ctx.settings();
    let projects = ctx.projects();
    let waiting = listed(ctx.store().tasks(TaskState::Waiting))?;
    let before: BTreeMap<String, Timestamp> = load_local(ctx, CHECKED);
    let mut checked = before.clone();
    checked.retain(|id, _| waiting.iter().any(|task| task.meta.id == *id));
    let mut checks = Vec::new();
    for task in &waiting {
        let meta = &task.meta;
        // Parents are woken by their subtasks, not here.
        let Some(wait) = meta.wait.as_ref().filter(|w| w.reason != WaitReason::Tasks) else {
            continue;
        };
        let project = projects
            .iter()
            .find(|p| meta.project.as_ref() == Some(&p.slug));
        if rest::may_start(&settings, project, &meta.source, meta.priority, now).is_err() {
            continue;
        }
        if wait.until.is_some_and(|until| until <= now) {
            let note = format!("The time you waited for has come ({}).", wait.on);
            wake(ctx, &meta.id, &note, false).await?;
            continue;
        }
        let Some(check) = &wait.check else {
            continue;
        };
        let here = meta
            .session
            .as_ref()
            .map_or(ctx.local.primary, |s| s.host == ctx.local.host);
        let recent = checked
            .get(&meta.id)
            .is_some_and(|at| now.duration_since(*at) < CHECK_EVERY);
        if !here || recent {
            continue;
        }
        checked.insert(meta.id.clone(), now);
        // The command is the agent's: it gets no more than a run would.
        if gates::judge(check, None, &settings.gates.extra) != Gate::Allowed {
            warn!(task = %meta.id, check, "the wait's check is not allowed");
            continue;
        }
        let workspace = ctx.home.path(&format!("work/{}", meta.id));
        let dir = if workspace.is_dir() {
            workspace
        } else {
            ctx.home.path("")
        };
        checks.push(async move { passes(check, &dir).await.then_some((&meta.id, check)) });
    }
    if checked != before {
        save_local(ctx, CHECKED, &checked)?;
    }
    for (id, check) in join_all(checks).await.into_iter().flatten() {
        let note = format!("The check `{check}` succeeded.");
        wake(ctx, id, &note, true).await?;
    }
    Ok(())
}

/// `progressed` starts the count of fruitless wakes over.
async fn wake(ctx: &Ctx, id: &str, note: &str, progressed: bool) -> Result<()> {
    let now = ctx.now();
    ctx.edit(&format!("wake {id}"), |store| {
        if tasks::wake(store, id, note, now)?
            && progressed
            && let Some(mut task) = store.task(id)?
        {
            task.meta.wakes = 0;
            store.put_task(&task)?;
        }
        Ok(((), Vec::new()))
    })
    .await?;
    Ok(())
}

/// Whether the command succeeds within [`CHECK_LIMIT`].
async fn passes(command: &str, dir: &Path) -> bool {
    let (shell, flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };
    let mut process = Command::new(shell);
    process
        .arg(flag)
        .arg(command)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    // Its own group, so a timeout ends what the shell started too.
    #[cfg(unix)]
    process.process_group(0);
    let Ok(mut child) = process.spawn() else {
        return false;
    };
    let Ok(status) = tokio::time::timeout(CHECK_LIMIT, child.wait()).await else {
        #[cfg(unix)]
        {
            if let Some(group) = child.id().and_then(|id| i32::try_from(id).ok()) {
                // SAFETY: `killpg` only sends a signal; the child is not reaped
                // yet, so its group id cannot belong to another process.
                unsafe { libc::killpg(group, libc::SIGKILL) };
            }
        }
        return false;
    };
    status.is_ok_and(|status| status.success())
}

/// The readable entries of a folder of the store.
pub(crate) fn listed<T>(listing: Listing<T>) -> Result<Vec<T>> {
    let (items, problems) = listing?;
    for problem in problems {
        warn!("{problem}");
    }
    Ok(items)
}

/// A file of this machine under `~/.niuma`; the default when there is none.
pub(crate) fn load_local<T: DeserializeOwned + Default>(ctx: &Ctx, name: &str) -> T {
    let path = ctx.home.path(name);
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            warn!(path = %path.display(), %error, "starting it over");
            T::default()
        }),
        Err(error) => {
            if error.kind() != ErrorKind::NotFound {
                warn!(path = %path.display(), %error, "cannot read");
            }
            T::default()
        }
    }
}

pub(crate) fn save_local<T: Serialize>(ctx: &Ctx, name: &str, value: &T) -> Result<()> {
    write_local(&ctx.home.path(name), &serde_json::to_vec(value)?)
}

/// Replaces the file whole, so a crash leaves the old or the new one.
pub(crate) fn write_local(path: &Path, bytes: &[u8]) -> Result<()> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use niuma_core::model::{AccountView, HostLoad, HostSettings, RuntimeSettings};
    use serde_json::{Value, json};

    use super::*;
    use crate::{accounts::AccountId, testing};

    fn at(text: &str) -> Timestamp {
        text.parse().expect("test time")
    }

    /// Noon in Shanghai, outside the default rest hours.
    fn noon() -> Timestamp {
        at("2026-12-30T04:00:00Z")
    }

    fn ago(minutes: i64) -> Timestamp {
        noon() - SignedDuration::from_mins(minutes)
    }

    fn task(state: &str, extra: Value) -> Task {
        let mut value = json!({
            "state": state,
            "id": "T-0001",
            "title": "work",
            "member": "lead",
            "source": "owner",
            "created": ago(60),
            "updated": ago(60),
        });
        for (key, field) in extra.as_object().expect("fields") {
            value[key] = field.clone();
        }
        serde_json::from_value(value).expect("a task")
    }

    fn host(name: &str, caps: &[&str], seen: Timestamp) -> HostView {
        HostView {
            name: name.to_owned(),
            primary: name == "mac",
            seen,
            os: if name == "mac" { "macos" } else { "linux" }.to_owned(),
            arch: "aarch64".to_owned(),
            version: "0".to_owned(),
            upkeep: None,
            caps: caps.iter().map(|cap| (*cap).to_owned()).collect(),
            load: HostLoad::default(),
            running: Vec::new(),
            max_parallel: 4,
            accounts: Vec::<AccountView>::new(),
            runtimes: vec!["fake".to_owned()],
            activity: BTreeMap::new(),
        }
    }

    /// Settings with one runtime that every machine has.
    fn with_fake_runtime(mut settings: Settings) -> Settings {
        settings.runtimes.insert(
            "fake".to_owned(),
            RuntimeSettings {
                command: Some(vec!["/bin/sh".to_owned()]),
                ..RuntimeSettings::default()
            },
        );
        settings.runtime_order = vec!["fake".to_owned()];
        settings
    }

    fn view() -> View {
        let mut settings = with_fake_runtime(Settings::default());
        settings.hosts.insert(
            "big".to_owned(),
            HostSettings {
                priority: 5,
                ..HostSettings::default()
            },
        );
        let project = |slug: &str, extra: Value| -> Project {
            let mut value = json!({"slug": slug, "name": slug, "created": ago(600)});
            for (key, field) in extra.as_object().expect("fields") {
                value[key] = field.clone();
            }
            serde_json::from_value(value).expect("a project")
        };
        View {
            now: noon(),
            host: "mac".to_owned(),
            settings,
            projects: vec![
                project("app", json!({"max_parallel": 1})),
                project("old", json!({"archived": true})),
            ],
            hosts: vec![
                host("mac", &["xcode"], noon()),
                host("big", &["gpu"], ago(1)),
                host("off", &["usb"], ago(60)),
            ],
            active: vec![task(
                "active",
                json!({"id": "T-0009", "project": "app", "claimed_by": "big"}),
            )],
            accounts: BTreeMap::from([(
                "fake".to_owned(),
                Pick::Use(AccountId {
                    runtime: "fake".to_owned(),
                    id: "default".to_owned(),
                }),
            )]),
            slots: 2,
            heavy_fits: false,
        }
    }

    #[test]
    fn candidates_table() {
        let view = view();
        let session = |host: &str, minutes: i64| {
            json!({
                "session": {"runtime": "fake", "id": "s", "host": host, "cwd": "/w"},
                "updated": ago(minutes),
            })
        };
        let later = noon() + SignedDuration::from_mins(5);
        let no_host = |needs: &str| {
            Some(Hold::NoHost {
                needs: vec![needs.to_owned()],
            })
        };
        // (what differs, why it starts nowhere, whether it starts here)
        let cases = [
            (json!({}), None, true),
            (
                json!({"not_before": later}),
                Some(Hold::Retry { until: later }),
                false,
            ),
            (json!({"project": "old"}), Some(Hold::Archived), false),
            (json!({"host": "big"}), None, false),
            (json!({"host": "any"}), None, true),
            (json!({"requires": ["gpu"]}), None, false),
            (json!({"requires": ["fpga"]}), no_host("fpga"), false),
            (json!({"requires": ["fpga|os:macos"]}), None, true),
            (
                json!({"requires": ["host:mac", "runtime:fake", "xcode"]}),
                None,
                true,
            ),
            (json!({"updated": ago(1)}), None, false),
            (session("big", 5), None, false),
            (session("big", 11), None, true),
            (session("mac", 0), None, true),
            (session("off", 5), None, true),
            (json!({"heavy": true}), None, false),
        ];
        for (extra, hold, here) in cases {
            let task = task("inbox", extra.clone());
            assert_eq!(hold_of(&view, &task), hold, "{extra}");
            assert_eq!(
                !candidates(std::slice::from_ref(&task), &view).is_empty(),
                here,
                "{extra}"
            );
        }
        let claimed = task("active", json!({}));
        assert!(candidates(std::slice::from_ref(&claimed), &view).is_empty());
    }

    #[test]
    fn candidates_come_by_priority_and_fill_what_is_free() {
        let mut view = view();
        view.heavy_fits = true;
        let tasks = [
            task("inbox", json!({"id": "T-0001", "heavy": true})),
            task(
                "inbox",
                json!({"id": "T-0002", "project": "app", "priority": "urgent"}),
            ),
            task(
                "inbox",
                json!({"id": "T-0003", "heavy": true, "priority": "high"}),
            ),
            task("inbox", json!({"id": "T-0004"})),
        ];
        let found = candidates(&tasks, &view);
        let ids: Vec<&str> = found.iter().map(|task| task.meta.id.as_str()).collect();
        assert_eq!(ids, ["T-0002", "T-0003", "T-0001", "T-0004"]);
        let mut started: Vec<&Task> = Vec::new();
        for task in found {
            if has_room(&view, task, &started) {
                started.push(task);
            }
        }
        // T-0002's project is full, the second heavy one waits for the first.
        let ids: Vec<&str> = started.iter().map(|task| task.meta.id.as_str()).collect();
        assert_eq!(ids, ["T-0003", "T-0004"]);
    }

    #[test]
    fn a_runtime_without_a_usable_account_holds_the_task() {
        let mut view = view();
        let until = noon() + SignedDuration::from_mins(30);
        view.accounts
            .insert("fake".to_owned(), Pick::Wait(Some(until)));
        let task = task("inbox", json!({"requires": ["xcode"]}));
        assert_eq!(
            hold_of(&view, &task),
            Some(Hold::NoAccount { until: Some(until) })
        );
        assert!(candidates(std::slice::from_ref(&task), &view).is_empty());
    }

    async fn configure(ctx: &Arc<Ctx>) {
        let mut settings = with_fake_runtime(ctx.settings());
        settings.hosts.insert(
            ctx.local.host.clone(),
            HostSettings {
                max_parallel: Some(4),
                ..HostSettings::default()
            },
        );
        ctx.governor.set_load(HostLoad {
            cores: 16,
            cpu: 0.0,
            mem_free_pct: 80.0,
            disk_free_gb: 500.0,
            owner_active: false,
        });
        ctx.edit("settings", |store| {
            store.save_settings(&settings)?;
            Ok(((), Vec::new()))
        })
        .await
        .expect("saves");
    }

    async fn put(ctx: &Arc<Ctx>, tasks: &[Task]) {
        ctx.edit("tasks", |store| {
            for task in tasks {
                store.put_task(task)?;
            }
            Ok(((), Vec::new()))
        })
        .await
        .expect("saves");
    }

    fn state_of(ctx: &Ctx, id: &str) -> Task {
        ctx.store().task(id).expect("reads").expect("exists")
    }

    #[tokio::test]
    async fn during_the_rest_only_the_owners_urgent_task_starts() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        // 02:00 in Shanghai.
        ctx.set_now(at("2026-12-29T18:00:00Z"));
        configure(&ctx).await;
        put(
            &ctx,
            &[
                task("inbox", json!({"id": "T-0001"})),
                task("inbox", json!({"id": "T-0002", "priority": "urgent"})),
            ],
        )
        .await;
        let started = Mutex::new(Vec::new());
        let start = |_: &Arc<Ctx>, task: Task| started.lock().unwrap().push(task.meta.id);
        start_queued(&ctx, &start).await.expect("starts");
        assert_eq!(*started.lock().unwrap(), ["T-0002"]);
        assert_eq!(state_of(&ctx, "T-0001").state, TaskState::Inbox);
        let claimed = state_of(&ctx, "T-0002");
        assert_eq!(claimed.state, TaskState::Active);
        assert_eq!(claimed.meta.claimed_by.as_deref(), Some("mac"));

        ctx.set_now(noon());
        start_queued(&ctx, &start).await.expect("starts");
        assert_eq!(*started.lock().unwrap(), ["T-0002", "T-0001"]);
    }

    #[tokio::test]
    async fn a_silent_machine_loses_its_claim() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        ctx.set_now(noon());
        let claimed = task(
            "active",
            json!({"claimed_by": "big", "started": ago(60), "updated": ago(60)}),
        );
        put(&ctx, std::slice::from_ref(&claimed)).await;
        let heartbeat = serde_json::to_string(&host("big", &[], noon())).expect("json");
        ctx.edit("heartbeat", |store| {
            store.write("fleet/hosts/big.json", &heartbeat)?;
            Ok(((), Vec::new()))
        })
        .await
        .expect("saves");

        ctx.set_now(noon() + SignedDuration::from_mins(19));
        reap_silent(&ctx).await.expect("reaps");
        assert_eq!(state_of(&ctx, "T-0001").state, TaskState::Active);

        ctx.set_now(noon() + SignedDuration::from_mins(21));
        reap_silent(&ctx).await.expect("reaps");
        let back = state_of(&ctx, "T-0001");
        assert_eq!(back.state, TaskState::Inbox);
        assert_eq!(back.meta.claimed_by, None);
        assert_eq!(back.meta.attempt, 0);
    }

    #[tokio::test]
    async fn a_parent_wakes_when_its_last_subtask_closes() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        ctx.set_now(noon());
        let parent = task(
            "waiting",
            json!({"children": ["T-0002", "T-0003"], "wait": {"reason": "tasks", "on": "subtasks"}}),
        );
        let first = task(
            "done",
            json!({"id": "T-0002", "parent": "T-0001", "summary": "the parser works"}),
        );
        let second = task("inbox", json!({"id": "T-0003", "parent": "T-0001"}));
        put(&ctx, &[parent, first, second]).await;
        wake_parents(&ctx).await.expect("wakes");
        assert_eq!(state_of(&ctx, "T-0001").state, TaskState::Waiting);

        let second = task(
            "failed",
            json!({"id": "T-0003", "parent": "T-0001", "summary": "no device"}),
        );
        put(&ctx, &[second]).await;
        wake_parents(&ctx).await.expect("wakes");
        let parent = state_of(&ctx, "T-0001");
        assert_eq!(parent.state, TaskState::Inbox);
        assert!(parent.body.contains("the parser works"), "{}", parent.body);
        assert!(parent.body.contains("no device"), "{}", parent.body);
    }
}
