//! What the primary starts by itself: routines, work for an idle team, and the
//! digest after a rest.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context as _, Result};
use jiff::{SignedDuration, Timestamp};
use niuma_core::{
    model::{
        AnsweredBy, DecisionKind, EventKind, HubEvent, IdleMode, Language, NewTask, Priority,
        Project, Routine, Settings, Source, Task, TaskState, Trust,
    },
    rest,
    schedule::{self, Every},
    store::Store,
};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::{
    ctx::Ctx,
    decisions, events, flows,
    queue::{self, listed},
    tasks::{self, Draft},
};

/// The routines' last runs, shared so another primary goes on from them.
const RUNS: &str = "fleet/routines.json";
/// The idle timer and back-off, in `~/.niuma`.
const IDLE: &str = "idle.json";
/// The rests under way, in `~/.niuma`.
const RESTS: &str = "rest.json";
/// Menus are never offered more often than this.
const MENU_GAP: SignedDuration = SignedDuration::from_mins(15);
const DAY: SignedDuration = SignedDuration::from_hours(24);
/// Entries of one list in a digest.
const DIGEST_LINES: usize = 8;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct RoutineRun {
    /// When it was added or enabled; it first runs a full period after.
    since: Timestamp,
    last: Option<Timestamp>,
    /// The last task it made.
    task: Option<String>,
}

type Runs = BTreeMap<String, RoutineRun>;

fn load_runs(store: &Store) -> Result<Runs> {
    let Some(text) = store.read(RUNS)? else {
        return Ok(Runs::new());
    };
    Ok(serde_json::from_str(&text).unwrap_or_else(|error| {
        warn!(%error, "{RUNS} is damaged; starting it over");
        Runs::new()
    }))
}

fn save_runs(store: &Store, runs: &Runs) -> Result<()> {
    let mut text = serde_json::to_string_pretty(runs)?;
    text.push('\n');
    store.write(RUNS, &text)?;
    Ok(())
}

fn is_open(state: TaskState) -> bool {
    matches!(
        state,
        TaskState::Proposed
            | TaskState::Inbox
            | TaskState::Active
            | TaskState::Waiting
            | TaskState::Blocked
    )
}

/// The routine's task, when it is not closed yet.
fn open_run<'a>(store: &Store, run: &'a RoutineRun) -> Result<Option<&'a str>> {
    let Some(id) = &run.task else {
        return Ok(None);
    };
    let open = store.task(id)?.is_some_and(|task| is_open(task.state));
    Ok(open.then_some(id))
}

fn create(
    store: &Store,
    name: &str,
    routine: &Routine,
    tag: Option<char>,
    now: Timestamp,
) -> Result<Task> {
    let new = NewTask {
        title: name.to_owned(),
        details: routine.prompt.clone(),
        project: routine.project.clone(),
        member: Some(routine.member.clone()),
        ..NewTask::default()
    };
    let draft = Draft {
        new,
        source: Source::Routine(name.to_owned()),
        trust: Trust::Owner,
        parent: None,
        depth: 0,
        thread_key: None,
        branch: None,
        requires: Vec::new(),
        heavy: routine.heavy,
        readonly: routine.readonly || routine.auto,
    };
    tasks::create(store, draft, tag, now)
}

/// Makes the task of every routine that is due, and starts the scan of every
/// flow that is due or that a delivery woke. One rest, or one stretch of the
/// daemon being off, costs one run however many were missed.
pub async fn run_due(ctx: &Arc<Ctx>) -> Result<()> {
    let (tag, now) = (ctx.local.tag, ctx.now());
    let woken = ctx.flows.take_wanted();
    let scans = ctx
        .edit("routines", |store| {
            Ok((make_due(store, &woken, tag, now)?, Vec::new()))
        })
        .await?;
    for name in scans {
        flows::scan(ctx, &name);
    }
    Ok(())
}

/// Returns the flows to scan.
fn make_due(
    store: &Store,
    woken: &BTreeSet<String>,
    tag: Option<char>,
    now: Timestamp,
) -> Result<Vec<String>> {
    let settings = store.settings()?;
    let projects = listed(store.projects())?;
    let zone = schedule::zone(&settings.owner.timezone);
    let before = load_runs(store)?;
    let mut runs = before.clone();
    let mut scans = Vec::new();
    // A disabled one is forgotten, so enabling it again does not run it at once.
    runs.retain(|name, _| settings.routines.get(name).is_some_and(|r| !r.disabled));
    for (name, routine) in settings.routines.iter().filter(|(_, r)| !r.disabled) {
        let every = routine.every.parse::<Every>();
        let Some(run) = runs.get_mut(name) else {
            if let Err(error) = every {
                warn!(routine = name, %error, "never runs");
            }
            let new = RoutineRun {
                since: now,
                last: None,
                task: None,
            };
            runs.insert(name.clone(), new);
            continue;
        };
        let Ok(every) = every else {
            continue;
        };
        if !schedule::due(every, run.last, run.since, &zone, now) && !woken.contains(name) {
            continue;
        }
        let project = routine
            .project
            .as_deref()
            .and_then(|slug| projects.iter().find(|project| project.slug == slug));
        if project.is_some_and(|project| project.archived)
            || rest::state(&settings, project, now).resting
        {
            continue;
        }
        run.last = Some(now);
        if routine.flow.is_some() {
            scans.push(name.clone());
            continue;
        }
        // While the previous run is open this one is skipped, not postponed.
        if open_run(store, run)?.is_none() {
            run.task = Some(create(store, name, routine, tag, now)?.meta.id);
        }
    }
    if runs != before {
        save_runs(store, &runs)?;
    }
    Ok(scans)
}

/// Runs a routine now because the owner asked: no rest, no approval. Returns
/// what happened.
pub(crate) async fn run_now(ctx: &Arc<Ctx>, name: &str) -> Result<String> {
    let (tag, now) = (ctx.local.tag, ctx.now());
    let is_flow = ctx
        .settings()
        .routines
        .get(name)
        .is_some_and(|routine| routine.flow.is_some());
    if is_flow {
        flows::scan(ctx, name);
        return Ok(format!(
            "The flow {name} looks for work now; each thing it finds becomes a task."
        ));
    }
    let done = ctx
        .edit(&format!("run routine {name}"), |store| {
            let settings = store.settings()?;
            let routine = settings
                .routines
                .get(name)
                .with_context(|| format!("there is no routine `{name}`"))?;
            let mut runs = load_runs(store)?;
            let run = runs.entry(name.to_owned()).or_insert(RoutineRun {
                since: now,
                last: None,
                task: None,
            });
            if let Some(id) = open_run(store, run)? {
                let said = format!("Routine {name} is still running as {id}.");
                return Ok((said, Vec::new()));
            }
            let mut task = create(store, name, routine, tag, now)?;
            if task.state == TaskState::Proposed {
                task.state = TaskState::Inbox;
                store.put_task(&task)?;
            }
            let said = format!("Routine {name} started as {}.", task.meta.id);
            run.last = Some(now);
            run.task = Some(task.meta.id);
            save_runs(store, &runs)?;
            Ok((said, Vec::new()))
        })
        .await?;
    Ok(done)
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Idle {
    /// Since when nothing is queued or running.
    since: Option<Timestamp>,
    /// The last idle task, and when it was made.
    task: Option<String>,
    made: Option<Timestamp>,
    /// Idle tasks in a row the owner did not answer.
    unanswered: u32,
}

/// Offers the owner next work, or starts some, when nothing has been queued or
/// running for a while.
pub async fn idle(ctx: &Arc<Ctx>) -> Result<()> {
    let settings = ctx.settings();
    let now = ctx.now();
    if settings.idle.mode == IdleMode::Off || rest::state(&settings, None, now).resting {
        return Ok(());
    }
    let before: Idle = queue::load_local(ctx, IDLE);
    let mut idle = before.clone();
    if let Some(minutes) = idle_due(ctx, &settings, &mut idle, now)? {
        idle.task = Some(start_idle(ctx, &settings, minutes).await?);
        idle.made = Some(now);
    }
    if idle != before {
        queue::save_local(ctx, IDLE, &idle)?;
    }
    Ok(())
}

/// The minutes the team has been idle, when it is time for an idle task.
fn idle_due(
    ctx: &Ctx,
    settings: &Settings,
    idle: &mut Idle,
    now: Timestamp,
) -> Result<Option<i64>> {
    let store = ctx.store();
    let projects = ctx.projects();
    let archived = |task: &Task| {
        projects
            .iter()
            .any(|p| p.archived && task.meta.project.as_ref() == Some(&p.slug))
    };
    let mut queued = listed(store.tasks(TaskState::Inbox))?;
    queued.extend(listed(store.tasks(TaskState::Active))?);
    queued.retain(|task| !archived(task));
    if !queued.is_empty() || !ctx.runs.running().is_empty() {
        idle.since = None;
        // The owner is back.
        if queued.iter().any(|task| task.meta.source == Source::Owner) {
            idle.unanswered = 0;
        }
        return Ok(None);
    }
    let waited = now.duration_since(*idle.since.get_or_insert(now));
    if waited < SignedDuration::from_mins(settings.idle.after_minutes.into()) {
        return Ok(None);
    }
    // The planner or menu before this one may still be at work.
    if tasks::find_thread(store, decisions::MENU_KEY).is_some_and(|task| {
        matches!(
            task.state,
            TaskState::Inbox | TaskState::Active | TaskState::Waiting
        )
    }) {
        return Ok(None);
    }
    let cooldown = SignedDuration::from_mins(settings.idle.cooldown_minutes.into());
    let open = listed(store.decisions(true))?;
    if open.iter().any(|card| {
        card.meta.kind == DecisionKind::Menu && now.duration_since(card.meta.created) < cooldown
    }) {
        return Ok(None);
    }
    let Some(made) = idle.made else {
        return Ok(Some(waited.as_mins()));
    };
    let since_last = now.duration_since(made);
    if since_last < MENU_GAP {
        return Ok(None);
    }
    // A planner raises no card, so only a menu can go unanswered.
    let unanswered = settings.idle.mode == IdleMode::Menu
        && match &idle.task {
            Some(task) => !answered(store, task)?,
            None => false,
        };
    if unanswered {
        let doubled = cooldown.saturating_mul(1 << idle.unanswered.min(16));
        if since_last < doubled.min(cooldown.max(DAY)) {
            return Ok(None);
        }
        idle.unanswered += 1;
    } else {
        idle.unanswered = 0;
    }
    Ok(Some(waited.as_mins()))
}

/// Whether the owner answered a card of the task.
fn answered(store: &Store, task: &str) -> Result<bool> {
    Ok(listed(store.decisions(false))?.iter().any(|card| {
        card.meta.answered_by == Some(AnsweredBy::Owner)
            && card.meta.tasks.iter().any(|t| t == task)
    }))
}

/// The sentence that says which projects idle work may be for: those chosen
/// in the settings, without archived and resting ones.
fn idle_scope(settings: &Settings, projects: &[Project], now: Timestamp) -> String {
    let chosen = &settings.idle.projects;
    let names: Vec<String> = projects
        .iter()
        .filter(|p| !p.archived && (chosen.is_empty() || chosen.contains(&p.slug)))
        .filter(|p| !rest::state(settings, Some(p), now).resting)
        .map(|p| format!("{} ({})", p.name, p.slug))
        .collect();
    match (names.is_empty(), chosen.is_empty()) {
        (true, true) => "There is no project yet: only work outside projects qualifies.".to_owned(),
        (true, false) => {
            "None of the projects chosen for idle work is active now, so nothing qualifies."
                .to_owned()
        }
        (false, true) => format!("The active projects: {}.", names.join(", ")),
        (false, false) => format!(
            "Only work for these projects qualifies: {}.",
            names.join(", ")
        ),
    }
}

async fn start_idle(ctx: &Ctx, settings: &Settings, minutes: i64) -> Result<String> {
    let (tag, now) = (ctx.local.tag, ctx.now());
    let zh = settings.owner.language == Language::Zh;
    let scope = idle_scope(settings, &ctx.projects(), now);
    let explore = settings.idle.mode == IdleMode::Explore;
    let (member, title, details) = if explore {
        (
            "lead",
            if zh {
                "团队空闲：推进项目目标"
            } else {
                "Team idle: work towards the goals"
            },
            format!(
                "The team has been idle for {minutes} minutes. Read the projects' goals, memory/focus.md, the recent journal and unfinished work. {scope} Pick the one to four most valuable tasks that need no decision of the owner and finish with them as followups, each with its project, its goal, how to tell it is done and the evidence to bring back. If nothing qualifies, finish as done and say why in one line."
            ),
        )
    } else {
        (
            "chief-of-staff",
            if zh {
                "团队空闲：下一步做什么"
            } else {
                "Team idle: what next?"
            },
            format!(
                "The team has been idle for {minutes} minutes. Read the projects' goals, memory/focus.md, the recent journal and unfinished work. {scope} Build the owner's menu of next actions: finish with needs_decision offering one to seven concrete tasks as options, your recommendation first, no open questions. Start each option with its project's slug in brackets, like `[slug] Fix the crash on start`. Only offer what new evidence or a prepared result makes worth picking; if nothing qualifies, finish as done and say so in one line."
            ),
        )
    };
    let id = ctx
        .edit("idle work", |store| {
            let draft = Draft {
                new: NewTask {
                    title: title.to_owned(),
                    details: details.clone(),
                    member: Some(member.to_owned()),
                    priority: Priority::Normal,
                    ..NewTask::default()
                },
                source: Source::Idle,
                trust: Trust::Owner,
                parent: None,
                depth: 0,
                // Makes the card of its answer a menu.
                thread_key: Some(decisions::MENU_KEY.into()),
                branch: None,
                requires: Vec::new(),
                heavy: false,
                readonly: true,
            };
            let task = tasks::create(store, draft, tag, now)?;
            Ok((task.meta.id, Vec::new()))
        })
        .await?;
    Ok(id)
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Rests {
    /// When the rests were last looked at.
    looked: Option<Timestamp>,
    /// When each rest under way began, by project; `""` is the owner's own
    /// hours.
    since: BTreeMap<String, Timestamp>,
}

/// Posts one digest per project that has something, when a rest has ended
/// since the last tick, also one the daemon slept through.
pub async fn digest(ctx: &Arc<Ctx>) -> Result<()> {
    let settings = ctx.settings();
    let projects = ctx.projects();
    let now = ctx.now();
    let before: Rests = queue::load_local(ctx, RESTS);
    let from = before.looked.unwrap_or(now);
    let mut since = before.since.clone();
    let mut digests = Vec::new();
    let own = projects.iter().filter(|p| p.rest.is_some() && !p.archived);
    for scope in std::iter::once(None).chain(own.map(Some)) {
        let key = scope.map_or("", |project| project.slug.as_str());
        let mut under_way = since.remove(key);
        if let Some(begin) = ended_rest(&settings, scope, from, now, &mut under_way) {
            digests.extend(digest_of(
                ctx.store(),
                &settings,
                &projects,
                scope,
                begin,
                now,
            )?);
        }
        if let Some(begin) = under_way {
            since.insert(key.to_owned(), begin);
        }
    }
    if !digests.is_empty() {
        ctx.post(digests).await;
    }
    // Saved after posting: a crash repeats a digest rather than losing it.
    queue::save_local(
        ctx,
        RESTS,
        &Rests {
            looked: Some(now),
            since,
        },
    )
}

/// Walks the rests from `from` to `now`. `since` is when the one under way
/// began; returns when the ones that ended since `from` began.
fn ended_rest(
    settings: &Settings,
    project: Option<&Project>,
    from: Timestamp,
    now: Timestamp,
    since: &mut Option<Timestamp>,
) -> Option<Timestamp> {
    let mut ended = None;
    let mut see = |at: Timestamp, resting: bool| {
        if resting {
            since.get_or_insert(at);
        } else if let Some(begin) = since.take() {
            ended.get_or_insert(begin);
        }
    };
    let mut at = from.min(now);
    loop {
        let state = rest::state(settings, project, at);
        see(at, state.resting);
        match state.until {
            Some(until) if until > at && until <= now => at = until,
            _ => break,
        }
    }
    // A switch by hand since `from` shows only in the state at `now`.
    see(now, rest::state(settings, project, now).resting);
    ended
}

/// What happened from `begin` to `now` in the projects that rest by `scope`.
fn digest_of(
    store: &Store,
    settings: &Settings,
    projects: &[Project],
    scope: Option<&Project>,
    begin: Timestamp,
    now: Timestamp,
) -> Result<Vec<HubEvent>> {
    // The project a line goes to, when the line belongs to this digest.
    let channel = |slug: Option<&str>| -> Option<Option<String>> {
        let project = slug.and_then(|slug| projects.iter().find(|p| p.slug == slug));
        let covered = match (scope, project) {
            (_, Some(project)) if project.archived => false,
            (Some(scope), project) => project.is_some_and(|p| p.slug == scope.slug),
            (None, project) => project.is_none_or(|p| p.rest.is_none()),
        };
        covered.then(|| project.map(|p| p.slug.clone()))
    };
    // Done, failed, cards to answer, new webhook tasks.
    let mut found: BTreeMap<Option<String>, [Vec<String>; 4]> = BTreeMap::new();
    let mut add = |project: Option<&str>, list: usize, line: String| {
        if let Some(project) = channel(project) {
            found.entry(project).or_default()[list].push(line);
        }
    };
    for state in TaskState::ALL {
        for task in listed(store.tasks(state))? {
            let meta = &task.meta;
            let line = || format!("{} {}", meta.id, meta.title);
            let list = match state {
                TaskState::Done => Some(0),
                TaskState::Failed => Some(1),
                _ => None,
            };
            if let Some(list) = list
                && meta.finished.unwrap_or(meta.updated) >= begin
            {
                add(meta.project.as_deref(), list, line());
            }
            if matches!(meta.source, Source::Webhook(_)) && meta.created >= begin {
                add(meta.project.as_deref(), 3, line());
            }
        }
    }
    for card in listed(store.decisions(true))? {
        if card.meta.created >= begin {
            let line = format!("{} {}", card.meta.id, card.meta.question);
            add(card.meta.project.as_deref(), 2, line);
        }
    }
    let zh = settings.owner.language == Language::Zh;
    let headings = if zh {
        ["完成", "失败", "等你回复", "新的 webhook 任务"]
    } else {
        ["Done", "Failed", "Waiting for you", "New webhook tasks"]
    };
    Ok(found
        .into_iter()
        .map(|(project, lists)| {
            let mut text = if zh {
                "休息期间："
            } else {
                "While the team rested:"
            }
            .to_owned();
            for (heading, lines) in headings.iter().zip(lists) {
                if lines.is_empty() {
                    continue;
                }
                text.push_str(&format!("\n\n{heading} ({})", lines.len()));
                for line in lines.iter().take(DIGEST_LINES) {
                    text.push_str(&format!("\n- {line}"));
                }
                if let Some(more) = lines.len().checked_sub(DIGEST_LINES).filter(|n| *n > 0) {
                    text.push_str(&if zh {
                        format!("\n- 另有 {more} 项")
                    } else {
                        format!("\n- and {more} more")
                    });
                }
            }
            events::say(EventKind::Digest, "hub", text)
                .project(project.as_deref())
                .build(now)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::testing;

    fn at(text: &str) -> Timestamp {
        text.parse().expect("test time")
    }

    async fn settings_with_routine(ctx: &Arc<Ctx>, every: &str) {
        let mut settings = ctx.settings();
        settings.routines.clear();
        settings.routines.insert(
            "report".to_owned(),
            Routine {
                project: None,
                every: every.to_owned(),
                member: "reporter".to_owned(),
                prompt: "Write the report.".to_owned(),
                readonly: true,
                ..Routine::default()
            },
        );
        ctx.edit("settings", |store| {
            store.save_settings(&settings)?;
            Ok(((), Vec::new()))
        })
        .await
        .expect("saves");
    }

    fn queued(ctx: &Ctx) -> Vec<Task> {
        listed(ctx.store().tasks(TaskState::Inbox)).expect("lists")
    }

    #[tokio::test]
    async fn a_routine_missed_three_times_runs_once() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        // Noon in Shanghai.
        ctx.set_now(at("2026-12-28T04:00:00Z"));
        settings_with_routine(&ctx, "daily 12:30").await;
        run_due(&ctx).await.expect("runs");
        assert!(queued(&ctx).is_empty(), "a new routine waits its period");

        ctx.set_now(at("2026-12-31T05:00:00Z"));
        run_due(&ctx).await.expect("runs");
        run_due(&ctx).await.expect("runs");
        let tasks = queued(&ctx);
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].meta.source, Source::Routine("report".to_owned()));

        // The next time, while that one is still open.
        ctx.set_now(at("2027-01-01T05:00:00Z"));
        run_due(&ctx).await.expect("runs");
        assert_eq!(queued(&ctx).len(), 1);
    }

    #[tokio::test]
    async fn no_routine_runs_during_the_rest() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        ctx.set_now(at("2026-12-28T14:00:00Z"));
        settings_with_routine(&ctx, "daily 23:30").await;
        run_due(&ctx).await.expect("runs");
        // 23:40 and then 08:00 the next morning are both rest.
        for now in ["2026-12-28T15:40:00Z", "2026-12-29T00:00:00Z"] {
            ctx.set_now(at(now));
            run_due(&ctx).await.expect("runs");
            assert!(queued(&ctx).is_empty());
        }
        ctx.set_now(at("2026-12-29T01:30:00Z"));
        run_due(&ctx).await.expect("runs");
        assert_eq!(queued(&ctx).len(), 1);
    }

    async fn finish_a_task(ctx: &Arc<Ctx>, finished: Timestamp) {
        let task: Task = serde_json::from_value(json!({
            "state": "done",
            "id": "T-0001",
            "title": "fix the parser",
            "member": "lead",
            "source": "owner",
            "created": finished,
            "updated": finished,
            "finished": finished,
        }))
        .expect("a task");
        ctx.edit("task", |store| {
            store.put_task(&task)?;
            Ok(((), Vec::new()))
        })
        .await
        .expect("saves");
    }

    fn digests(hub: &testing::Hub) -> Vec<HubEvent> {
        let mut events = hub.events();
        events.retain(|event| event.kind == EventKind::Digest);
        events
    }

    #[tokio::test]
    async fn one_digest_after_the_rest() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        // 02:00 in Shanghai, resting.
        ctx.set_now(at("2026-12-29T18:00:00Z"));
        digest(&ctx).await.expect("digests");
        finish_a_task(&ctx, at("2026-12-29T19:00:00Z")).await;
        assert!(digests(&hub).is_empty());

        ctx.set_now(at("2026-12-30T01:30:00Z"));
        digest(&ctx).await.expect("digests");
        digest(&ctx).await.expect("digests");
        let posted = digests(&hub);
        assert_eq!(posted.len(), 1);
        assert!(
            posted[0].text.contains("T-0001 fix the parser"),
            "{}",
            posted[0].text
        );
    }

    #[tokio::test]
    async fn a_rest_the_daemon_slept_through_has_its_digest() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        // 22:00 in Shanghai, the last tick before the daemon stops.
        ctx.set_now(at("2026-12-29T14:00:00Z"));
        digest(&ctx).await.expect("digests");
        finish_a_task(&ctx, at("2026-12-29T16:00:00Z")).await;
        // Back at noon the next day.
        ctx.set_now(at("2026-12-30T04:00:00Z"));
        digest(&ctx).await.expect("digests");
        digest(&ctx).await.expect("digests");
        assert_eq!(digests(&hub).len(), 1);
    }
}
