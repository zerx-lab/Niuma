//! Every change of a task, as synchronous functions on the store. The caller
//! runs them inside `Ctx::edit` or `Ctx::claim` and posts the events they
//! return. See the Tasks section of `docs/architecture.md`.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, anyhow, bail};
use jiff::{SignedDuration, Timestamp};
use niuma_core::{
    AnsweredBy, EventKind, Followup, HubEvent, NewTask, Priority, Project, PublicPolicy, RunResult,
    RunStatus, Settings, Source, Task, TaskMeta, TaskState, Trust, Wait, WaitReason, autonomy,
    rest, schedule,
    store::{self, Store},
};

use crate::{decisions, events};

/// `format!` of the text in the owner's language.
macro_rules! tr {
    ($settings:expr, $zh:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        match $settings.owner.language {
            niuma_core::Language::Zh => format!($zh $(, $arg)*),
            niuma_core::Language::En => format!($en $(, $arg)*),
        }
    };
}
pub(crate) use tr;

/// The member that takes what nobody else can.
const LEAD: &str = "lead";
const MAX_WAKES: u32 = 6;
const MAX_FOLLOWUPS: usize = 8;
/// Set on a task that got words while it ran and no prompt carried them yet.
const UNREAD: &str = "unread";
/// Which proposals card approved the task, or `rejected:<card>`.
pub(crate) const APPROVAL: &str = "approval";
/// Set when the creator chose the member, so the planner keeps it.
pub(crate) const NAMED_MEMBER: &str = "named_member";
/// Set on a task that only looks: its run may not push or write with `gh`.
pub(crate) const READONLY: &str = "readonly";
/// A wait for CI with neither a check nor a time still ends.
const CI_FALLBACK: SignedDuration = SignedDuration::from_hours(1);

pub(crate) fn reads_only(meta: &TaskMeta) -> bool {
    meta.extra.contains_key(READONLY)
}

/// A task to be made.
#[derive(Clone, Debug)]
pub struct Draft {
    pub new: NewTask,
    pub source: Source,
    pub trust: Trust,
    pub parent: Option<String>,
    pub depth: u32,
    pub thread_key: Option<String>,
    pub branch: Option<String>,
    pub requires: Vec<String>,
    pub heavy: bool,
    pub readonly: bool,
}

/// What became of a task that got more words.
#[derive(Clone, Debug)]
pub enum Amended {
    /// It is not running; the words are there for its next run.
    Queued(Task),
    /// It is running; the caller hands the words to the run.
    Running(Task),
}

/// How a run ended.
#[derive(Clone, Debug)]
#[expect(clippy::large_enum_variant, reason = "one per run, moved once")]
pub enum Outcome {
    Result(RunResult),
    /// `jitter` is in 0–1 and spreads the retry.
    Error {
        message: String,
        jitter: f64,
    },
}

/// Makes a task, `proposed` when the owner has to approve it first.
pub fn create(store: &Store, draft: Draft, tag: Option<char>, now: Timestamp) -> Result<Task> {
    let settings = store.settings()?;
    let projects = store.projects()?.0;
    insert(store, &settings, &projects, draft, tag, now, false)
}

/// Makes a task that needs no approval; `by` says whose word that is.
pub fn create_approved(
    store: &Store,
    draft: Draft,
    by: &str,
    tag: Option<char>,
    now: Timestamp,
) -> Result<Task> {
    let settings = store.settings()?;
    let projects = store.projects()?.0;
    let mut task = insert(store, &settings, &projects, draft, tag, now, true)?;
    task.meta.extra.insert(APPROVAL.to_owned(), by.into());
    store.put_task(&task)?;
    Ok(task)
}

fn insert(
    store: &Store,
    settings: &Settings,
    projects: &[Project],
    draft: Draft,
    tag: Option<char>,
    now: Timestamp,
    approved: bool,
) -> Result<Task> {
    let Draft {
        new,
        source,
        trust,
        parent,
        depth,
        thread_key,
        branch,
        requires,
        heavy,
        readonly,
    } = draft;
    // A newer menu is made while the old one still waits; its card replaces it.
    if let Some(key) = &thread_key
        && key != decisions::MENU_KEY
        && find_thread(store, key).is_some_and(|task| !task.state.closed())
    {
        bail!("the thread {key} already has an open task");
    }
    let title = title_of(&new.title, &new.details);
    if title.is_empty() {
        bail!(tr!(settings, "任务没有内容", "the task is empty"));
    }
    let parent_task = lookup(store, parent.as_deref())?;
    let follows = lookup(store, new.follows.as_deref())?;
    let slug = store::project_of(&new, projects, parent_task.as_ref(), follows.as_ref());
    let project = slug
        .as_deref()
        .and_then(|slug| projects.iter().find(|project| project.slug == slug));
    let member = member_for(store, settings, new.member.as_deref(), project)?;
    let mut extra = BTreeMap::new();
    if new.member.as_deref() == Some(member.as_str()) {
        extra.insert(NAMED_MEMBER.to_owned(), true.into());
    }
    let policy = project.map_or_else(PublicPolicy::default, |project| project.webhooks.public);
    let proposed =
        !approved && autonomy::needs_approval(settings, &member, &source, trust, policy, readonly);

    let details = new.details.trim();
    let mut body = if details.is_empty() {
        title.clone()
    } else {
        details.to_owned()
    };
    body.push('\n');
    if !new.attachments.is_empty() {
        body.push_str("\nAttachments:\n");
        for attachment in &new.attachments {
            body.push_str("- ");
            body.push_str(attachment);
            body.push('\n');
        }
    }
    let task = Task {
        state: if proposed {
            TaskState::Proposed
        } else {
            TaskState::Inbox
        },
        meta: TaskMeta {
            id: store.next_task_id(tag)?,
            title,
            project: slug,
            member,
            source,
            trust,
            priority: new.priority,
            created: now,
            updated: now,
            repo: new.repo,
            thread_key,
            branch,
            runtime: new.runtime,
            host: None,
            requires,
            heavy,
            depth,
            parent,
            children: Vec::new(),
            follows: new.follows,
            decision: None,
            gate_override: None,
            claimed_by: None,
            started: None,
            finished: None,
            not_before: None,
            wait: None,
            attempt: 0,
            stalls: 0,
            wakes: 0,
            session: None,
            model_pin: None,
            effort_pin: None,
            model: None,
            effort: None,
            account: None,
            summary: None,
            extra,
        },
        body,
    };
    store.put_task(&task)?;
    let meta = &task.meta;
    journal(
        store,
        settings,
        now,
        &tr!(
            settings,
            "{} 新任务（{}，{}）：{}",
            "{} new ({}, {}): {}",
            meta.id,
            meta.source,
            meta.member,
            meta.title
        ),
    )?;
    Ok(task)
}

/// The open task of a thread, else the newest closed one.
pub fn find_thread(store: &Store, key: &str) -> Option<Task> {
    let mut newest: Option<Task> = None;
    // The open states come first in `ALL`.
    for state in TaskState::ALL {
        let Ok((tasks, _)) = store.tasks(state) else {
            continue;
        };
        for task in tasks {
            if task.meta.thread_key.as_deref() != Some(key) {
                continue;
            }
            if !state.closed() {
                return Some(task);
            }
            if newest
                .as_ref()
                .is_none_or(|found| task.meta.updated > found.meta.updated)
            {
                newest = Some(task);
            }
        }
    }
    newest
}

/// Adds words to a task: it goes on with them, reopened when it was closed. On
/// a blocked task the owner's words answer the card.
pub fn amend(
    store: &Store,
    id: &str,
    words: &str,
    by: &str,
    tag: Option<char>,
    now: Timestamp,
) -> Result<(Amended, Vec<HubEvent>)> {
    let settings = store.settings()?;
    let words = words.trim();
    if words.is_empty() {
        bail!(tr!(settings, "没有要补充的内容", "there is nothing to add"));
    }
    let mut task = load(store, &settings, id)?;
    let heading = format!("{by} · {}", stamp(&settings, now));
    store::append_section(&mut task.body, &heading, words);
    task.meta.updated = now;
    match task.state {
        TaskState::Active => {
            mark_unread(&mut task);
            store.put_task(&task)?;
            return Ok((Amended::Running(task), Vec::new()));
        }
        TaskState::Waiting => {
            requeue(&mut task);
            task.meta.wakes = 0;
        }
        // Only the owner answers a card; anyone else's words are kept for later.
        TaskState::Blocked if by == "owner" => {
            if let Some(card) = decisions::open_card_of(store, id)? {
                store.put_task(&task)?;
                let events =
                    decisions::answer(store, &card.meta.id, words, AnsweredBy::Owner, tag, now)?;
                return Ok((Amended::Queued(load(store, &settings, id)?), events));
            }
            requeue(&mut task);
        }
        TaskState::Done | TaskState::Failed | TaskState::Rejected => {
            requeue(&mut task);
            reset_counts(&mut task);
        }
        TaskState::Blocked | TaskState::Inbox | TaskState::Proposed => {}
    }
    store.put_task(&task)?;
    Ok((Amended::Queued(task), Vec::new()))
}

/// The run has sent the owner's words to its agent, so its result covers them.
/// Without this a task that got words while it ran is run once more.
pub fn heard(store: &Store, id: &str) -> Result<()> {
    if let Some(mut task) = store.task(id)?
        && task.meta.extra.remove(UNREAD).is_some()
    {
        store.put_task(&task)?;
    }
    Ok(())
}

/// Closes a task, as done or cancelled, and cancels its subtasks. Returns the
/// ids of the runs to stop and the events of the cards taken back.
pub fn cancel(
    store: &Store,
    id: &str,
    done: bool,
    now: Timestamp,
) -> Result<(Vec<String>, Vec<HubEvent>)> {
    let settings = store.settings()?;
    let root = load(store, &settings, id)?;
    let mut stop = Vec::new();
    let mut closed = Vec::new();
    for mut task in subtree(store, root)? {
        if task.state.closed() {
            continue;
        }
        if task.state == TaskState::Active {
            stop.push(task.meta.id.clone());
        }
        let done = done && task.meta.id == id;
        close(
            &mut task,
            if done {
                TaskState::Done
            } else {
                TaskState::Rejected
            },
            now,
        );
        let note = if done {
            "Closed as done."
        } else {
            "Cancelled."
        };
        store::append_section(&mut task.body, &stamp(&settings, now), note);
        store.put_task(&task)?;
        journal(
            store,
            &settings,
            now,
            &if done {
                tr!(settings, "{} 标记为完成", "{} closed as done", task.meta.id)
            } else {
                tr!(settings, "{} 已取消", "{} cancelled", task.meta.id)
            },
        )?;
        closed.push(task.meta.id);
    }
    let why = if done {
        tr!(settings, "任务已完成", "the task is done")
    } else {
        tr!(settings, "任务已取消", "the task was cancelled")
    };
    let events = decisions::drop_tasks(store, &closed, &why, now)?;
    wake_parents(store, now)?;
    Ok((stop, events))
}

/// Queues a task again from the start of its attempts, keeping its session.
pub fn retry(store: &Store, id: &str, now: Timestamp) -> Result<Task> {
    let settings = store.settings()?;
    let mut task = load(store, &settings, id)?;
    if matches!(
        task.state,
        TaskState::Active | TaskState::Blocked | TaskState::Proposed
    ) {
        bail!(tr!(
            settings,
            "{} 现在是 {}，不能重试",
            "{} is {} and cannot be retried",
            id,
            task.state
        ));
    }
    requeue(&mut task);
    reset_counts(&mut task);
    task.meta.gate_override = None;
    task.meta.updated = now;
    store.put_task(&task)?;
    Ok(task)
}

/// Queues a proposed task the owner approved by itself, not on its card, which
/// goes once nothing on it waits any more.
pub fn approve(store: &Store, id: &str, now: Timestamp) -> Result<Vec<HubEvent>> {
    let settings = store.settings()?;
    let mut task = load(store, &settings, id)?;
    if task.state != TaskState::Proposed {
        bail!(tr!(
            settings,
            "{} 现在是 {}，不用批准",
            "{} is {} and needs no approval",
            id,
            task.state
        ));
    }
    requeue(&mut task);
    task.meta.extra.insert(APPROVAL.to_owned(), "owner".into());
    task.meta.updated = now;
    store.put_task(&task)?;
    let why = tr!(settings, "任务已批准", "the task was approved");
    decisions::drop_tasks(store, &[id.to_owned()], &why, now)
}

pub fn set_priority(store: &Store, id: &str, priority: Priority, now: Timestamp) -> Result<Task> {
    let settings = store.settings()?;
    let mut task = load(store, &settings, id)?;
    task.meta.priority = priority;
    task.meta.updated = now;
    store.put_task(&task)?;
    Ok(task)
}

/// Moves a task, its subtasks and its open card to a project, or out of all.
pub fn move_to(store: &Store, id: &str, project: Option<&str>, now: Timestamp) -> Result<Task> {
    let settings = store.settings()?;
    if let Some(slug) = project
        && store.project(slug)?.is_none()
    {
        bail!(tr!(settings, "没有项目 {}", "no project {}", slug));
    }
    let root = load(store, &settings, id)?;
    let mut moved = Vec::new();
    for mut task in subtree(store, root)? {
        task.meta.project = project.map(str::to_owned);
        task.meta.updated = now;
        store.put_task(&task)?;
        moved.push(task.meta.id);
    }
    decisions::move_cards(store, &moved, project)?;
    load(store, &settings, id)
}

/// Who and what a task goes to. None keeps what it has; `any` lifts the pin of
/// a machine or a runtime.
#[derive(Clone, Copy, Default)]
pub struct Assign<'a> {
    pub member: Option<&'a str>,
    pub host: Option<&'a str>,
    pub runtime: Option<&'a str>,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
}

/// Gives a task to another member, machine, runtime or model. The model and
/// the thinking level belong to the runtime, so another one drops them.
pub fn reassign(store: &Store, id: &str, to: Assign<'_>, now: Timestamp) -> Result<Task> {
    let settings = store.settings()?;
    let mut task = load(store, &settings, id)?;
    if let Some(member) = to.member {
        if member_for(store, &settings, Some(member), None)? != member {
            bail!(tr!(
                settings,
                "没有可用的成员 {}",
                "no member {} to take it",
                member
            ));
        }
        task.meta.member = member.to_owned();
        task.meta.extra.insert(NAMED_MEMBER.to_owned(), true.into());
    }
    let pin = |value: &str| (!matches!(value, "" | "any" | "auto")).then(|| value.to_owned());
    let meta = &mut task.meta;
    if let Some(host) = to.host {
        meta.host = pin(host);
    }
    if let Some(runtime) = to.runtime {
        let runtime = pin(runtime);
        let had = meta
            .runtime
            .as_ref()
            .or(meta.session.as_ref().map(|session| &session.runtime));
        if runtime.as_ref() != had {
            (meta.model_pin, meta.effort_pin) = (None, None);
            (meta.model, meta.effort) = (None, None);
        }
        meta.runtime = runtime;
    }
    if let Some(model) = to.model {
        meta.model_pin = Some(model.to_owned());
        meta.model.clone_from(&meta.model_pin);
    }
    if let Some(effort) = to.effort {
        meta.effort_pin = Some(effort.to_owned());
        meta.effort.clone_from(&meta.effort_pin);
    }
    meta.updated = now;
    store.put_task(&task)?;
    Ok(task)
}

/// Takes a queued task for a machine; none when it is no longer queued.
pub fn claim(store: &Store, id: &str, host: &str, now: Timestamp) -> Result<Option<Task>> {
    let Some(mut task) = store
        .task(id)?
        .filter(|task| task.state == TaskState::Inbox)
    else {
        return Ok(None);
    };
    task.state = TaskState::Active;
    let meta = &mut task.meta;
    meta.claimed_by = Some(host.to_owned());
    meta.started = Some(now);
    meta.updated = now;
    meta.not_before = None;
    meta.wait = None;
    // The new run reads the whole body.
    meta.extra.remove(UNREAD);
    store.put_task(&task)?;
    Ok(Some(task))
}

/// Puts a claimed task back without counting an attempt. `started` is the
/// claimed task's: a claim that is no longer this one is left alone.
pub fn release(
    store: &Store,
    id: &str,
    host: &str,
    started: Timestamp,
    note: &str,
    not_before: Option<Timestamp>,
    now: Timestamp,
) -> Result<()> {
    let Some(mut task) = claimed(store, id, host, started)? else {
        return Ok(());
    };
    let settings = store.settings()?;
    requeue(&mut task);
    task.meta.not_before = not_before;
    task.meta.updated = now;
    if !note.is_empty() {
        let heading = format!("Requeued {} · {host}", stamp(&settings, now));
        store::append_section(&mut task.body, &heading, note);
    }
    store.put_task(&task)?;
    Ok(())
}

/// Records how a run ended and moves the task on: done, a card, a wait,
/// subtasks, a retry or failed. Nothing happens when the claim (`host` and the
/// claimed task's `started`) is another's now.
pub fn settle(
    store: &Store,
    id: &str,
    host: &str,
    started: Timestamp,
    outcome: Outcome,
    tag: Option<char>,
    now: Timestamp,
) -> Result<Vec<HubEvent>> {
    let Some(task) = claimed(store, id, host, started)? else {
        return Ok(Vec::new());
    };
    let settings = store.settings()?;
    match outcome {
        Outcome::Result(result) => finish(store, &settings, task, host, result, tag, now),
        Outcome::Error { message, jitter } => {
            fail(store, &settings, task, host, &message, jitter, now)
        }
    }
}

fn finish(
    store: &Store,
    settings: &Settings,
    mut task: Task,
    host: &str,
    mut result: RunResult,
    tag: Option<char>,
    now: Timestamp,
) -> Result<Vec<HubEvent>> {
    // What cannot be acted on is a failed run, so it is tried again.
    let wait = if result.status == RunStatus::Waiting {
        match usable_wait(result.wait.take(), now) {
            Ok(wait) => Some(wait),
            Err(why) => return fail(store, settings, task, host, why, 0.5, now),
        }
    } else {
        None
    };
    result
        .followups
        .retain(|followup| !title_of(&followup.title, &followup.body).is_empty());
    if result.status == RunStatus::Delegated {
        if result.followups.is_empty() {
            let why = "`delegated` without `followups`";
            return fail(store, settings, task, host, why, 0.5, now);
        }
        if task.meta.depth >= settings.runs.max_followup_depth {
            let mut why = "the follow-up depth limit is reached, do this yourself:".to_owned();
            for followup in &result.followups {
                why.push_str("\n- ");
                why.push_str(&title_of(&followup.title, &followup.body));
            }
            return fail(store, settings, task, host, &why, 0.5, now);
        }
    }

    let status = match result.status {
        RunStatus::Done => "done",
        RunStatus::NeedsDecision => "needs_decision",
        RunStatus::Failed => "failed",
        RunStatus::Delegated => "delegated",
        RunStatus::Waiting => "waiting",
    };
    record(&mut task, settings, host, status, &result.summary, now);
    remember(store, &task.meta, &result.lessons)?;
    task.meta.updated = now;
    // The owner added to the request while it ran: a result without that is
    // stale. Subtasks already asked for are still wanted.
    if task.meta.extra.remove(UNREAD).is_some() && result.status != RunStatus::Delegated {
        requeue(&mut task);
        store.put_task(&task)?;
        return Ok(Vec::new());
    }
    let summary = result.summary.trim();
    task.meta.summary = (!summary.is_empty()).then(|| summary.to_owned());
    task.meta.attempt = 0;
    task.meta.stalls = 0;
    let line = tr!(
        settings,
        "{} {} {}：{}",
        "{} {} {}: {}",
        host,
        task.meta.id,
        status,
        summary.lines().next().unwrap_or(&task.meta.title)
    );
    journal(store, settings, now, &line)?;

    let mut events = Vec::new();
    match result.status {
        RunStatus::Done => {
            close(&mut task, TaskState::Done, now);
            let followups = std::mem::take(&mut result.followups);
            spawn(store, settings, &mut task, followups, false, tag, now)?;
            store.put_task(&task)?;
            // Routine and follow-up work stays in the thread, unless the owner
            // wrote on it and waits for the answer.
            let thread = !owner_asked(&task.meta.source) && !task.body.contains("\n## owner · ");
            let text = task.meta.summary.as_deref().unwrap_or(&task.meta.title);
            let mut event = event(&task.meta, EventKind::Result, text, thread, now);
            event.attachments = result.attachments;
            events.push(event);
        }
        RunStatus::Failed => {
            close(&mut task, TaskState::Failed, now);
            store.put_task(&task)?;
            let mut event = failure(settings, &task.meta, summary, now);
            event.attachments = result.attachments;
            events.push(event);
        }
        RunStatus::NeedsDecision => {
            events = ask(store, &mut task, &result, tag, now)?;
        }
        RunStatus::Delegated => {
            let followups = std::mem::take(&mut result.followups);
            let made = spawn(store, settings, &mut task, followups, true, tag, now)?;
            let mut list = String::new();
            for (id, title) in &made {
                list.push_str("\n- ");
                list.push_str(id);
                list.push(' ');
                list.push_str(title);
                if !task.meta.children.contains(id) {
                    task.meta.children.push(id.clone());
                }
            }
            let ids: Vec<&str> = made.iter().map(|(id, _)| id.as_str()).collect();
            park(
                &mut task,
                Wait {
                    reason: WaitReason::Tasks,
                    on: tr!(settings, "子任务 {}", "subtasks {}", ids.join(", ")),
                    until: None,
                    check: None,
                },
            );
            store.put_task(&task)?;
            let text = tr!(settings, "分成了子任务：{}", "Split into subtasks:{}", list);
            events.push(event(&task.meta, EventKind::Notice, &text, true, now));
        }
        RunStatus::Waiting => {
            let Some(wait) = wait else {
                return Ok(events);
            };
            if task.meta.wakes >= MAX_WAKES {
                let question = tr!(
                    settings,
                    "唤醒 {} 次了还没等到「{}」，怎么办？",
                    "Woken {} times and still waiting for \"{}\". What now?",
                    task.meta.wakes,
                    wait.on
                );
                let options = match settings.owner.language {
                    niuma_core::Language::Zh => ["继续等", "换个办法处理", "放弃这件事"],
                    niuma_core::Language::En => ["keep waiting", "find another way", "drop it"],
                };
                let stuck = RunResult {
                    status: RunStatus::NeedsDecision,
                    question: Some(question),
                    options: options.map(str::to_owned).to_vec(),
                    recommendation: None,
                    wait: None,
                    ..result
                };
                events = ask(store, &mut task, &stuck, tag, now)?;
                // This one is for the owner, not the judge.
                if let Some(card) = &task.meta.decision {
                    events.extend(decisions::hold(store, card, None, now)?);
                }
                return Ok(events);
            }
            task.meta.wakes += 1;
            let waiting = tr!(settings, "等待：{}", "Waiting for: {}", wait.on);
            let text = if summary.is_empty() {
                waiting
            } else {
                format!("{summary}\n{waiting}")
            };
            let thread = wait.reason != WaitReason::Person;
            park(&mut task, wait);
            store.put_task(&task)?;
            let mut event = event(&task.meta, EventKind::Notice, &text, thread, now);
            event.attachments = result.attachments;
            events.push(event);
        }
    }
    Ok(events)
}

/// Blocks the task on a card with the result's question.
fn ask(
    store: &Store,
    task: &mut Task,
    result: &RunResult,
    tag: Option<char>,
    now: Timestamp,
) -> Result<Vec<HubEvent>> {
    task.state = TaskState::Blocked;
    let meta = &mut task.meta;
    meta.claimed_by = None;
    meta.started = None;
    meta.gate_override = None;
    let (card, events) = decisions::open(store, task, result, tag, now)?;
    task.meta.decision = Some(card.id);
    store.put_task(task)?;
    Ok(events)
}

fn fail(
    store: &Store,
    settings: &Settings,
    mut task: Task,
    host: &str,
    message: &str,
    jitter: f64,
    now: Timestamp,
) -> Result<Vec<HubEvent>> {
    record(&mut task, settings, host, "error", message, now);
    task.meta.updated = now;
    // The owner's words are a reason to run again that is not another attempt.
    if task.meta.extra.remove(UNREAD).is_some() {
        requeue(&mut task);
        store.put_task(&task)?;
        return Ok(Vec::new());
    }
    task.meta.attempt += 1;
    if task.meta.attempt < settings.runs.max_attempts {
        let delay = schedule::retry_delay(task.meta.attempt, jitter);
        requeue(&mut task);
        task.meta.not_before = Some(now.checked_add(delay).unwrap_or(Timestamp::MAX));
        store.put_task(&task)?;
        return Ok(Vec::new());
    }
    close(&mut task, TaskState::Failed, now);
    let reason = message.lines().next().unwrap_or_default();
    task.meta.summary = Some(reason.to_owned());
    store.put_task(&task)?;
    journal(
        store,
        settings,
        now,
        &tr!(
            settings,
            "{} {} 失败：{}",
            "{} {} failed: {}",
            host,
            task.meta.id,
            reason
        ),
    )?;
    Ok(vec![failure(settings, &task.meta, reason, now)])
}

/// A subtask's failure stays in the thread: its parent reports the whole.
fn failure(settings: &Settings, meta: &TaskMeta, reason: &str, now: Timestamp) -> HubEvent {
    let text = tr!(
        settings,
        "没做成「{}」：{}",
        "Could not finish \"{}\": {}",
        meta.title,
        reason
    );
    event(meta, EventKind::Notice, &text, meta.parent.is_some(), now)
}

fn event(meta: &TaskMeta, kind: EventKind, text: &str, thread: bool, now: Timestamp) -> HubEvent {
    let say = events::say(kind, &meta.member, text)
        .task(meta)
        .project(meta.project.as_deref());
    if thread { say.thread() } else { say }.build(now)
}

fn owner_asked(source: &Source) -> bool {
    matches!(source, Source::Owner | Source::Webhook(_) | Source::Idle)
}

/// Creates the tasks a result asks for, as subtasks or as follow-ups of a
/// finished one, and notes in the body what was not created. Returns ids and
/// titles of those the result stands for.
fn spawn(
    store: &Store,
    settings: &Settings,
    parent: &mut Task,
    followups: Vec<Followup>,
    subtasks: bool,
    tag: Option<char>,
    now: Timestamp,
) -> Result<Vec<(String, String)>> {
    if followups.is_empty() {
        return Ok(Vec::new());
    }
    let projects = store.projects()?.0;
    let depth = parent.meta.depth + 1;
    let capped = depth > settings.runs.max_followup_depth;
    let room = if capped { 0 } else { MAX_FOLLOWUPS };
    // Subtasks are part of work already wanted; follow-ups are new work.
    let approved = subtasks && wanted(store, parent)?;
    let mut open = open_tasks(store)?;
    open.retain(|task| task.meta.id != parent.meta.id);
    let mut made = Vec::new();
    let mut left = Vec::new();
    for (index, followup) in followups.into_iter().enumerate() {
        let title = title_of(&followup.title, &followup.body);
        if index >= room {
            left.push(title);
            continue;
        }
        // What a stranger's text led to stays in its own project.
        let project = followup
            .project
            .filter(|slug| {
                parent.meta.trust == Trust::Owner && projects.iter().any(|p| p.slug == *slug)
            })
            .or_else(|| parent.meta.project.clone());
        let id = Some(parent.meta.id.as_str());
        let twin = open.iter().find(|task| {
            task.meta.title == title
                && task.meta.project == project
                // Waiting on somebody else's subtask would let a cancel reach it.
                && (!subtasks
                    || task.meta.parent.as_deref() == id
                    || task.meta.follows.as_deref() == id)
        });
        if let Some(twin) = twin {
            if subtasks {
                made.push((twin.meta.id.clone(), title));
            }
            continue;
        }
        let priority = if followup.priority == Priority::Normal {
            parent.meta.priority
        } else {
            followup.priority
        };
        let draft = Draft {
            new: NewTask {
                title,
                details: followup.body,
                repo: parent
                    .meta
                    .repo
                    .clone()
                    .filter(|_| project == parent.meta.project),
                project,
                member: followup.member.or_else(|| Some(parent.meta.member.clone())),
                priority,
                follows: (!subtasks).then(|| parent.meta.id.clone()),
                ..NewTask::default()
            },
            source: Source::Followup(parent.meta.id.clone()),
            trust: parent.meta.trust,
            parent: subtasks.then(|| parent.meta.id.clone()),
            depth,
            thread_key: None,
            branch: None,
            requires: followup.requires,
            heavy: false,
            readonly: false,
        };
        let task = insert(store, settings, &projects, draft, tag, now, approved)?;
        made.push((task.meta.id.clone(), task.meta.title.clone()));
        open.push(task);
    }
    if !left.is_empty() {
        let mut note = if capped {
            "The follow-up depth limit is reached:".to_owned()
        } else {
            format!("Over {MAX_FOLLOWUPS} per result:")
        };
        for title in &left {
            note.push_str("\n- ");
            note.push_str(title);
        }
        store::append_section(&mut parent.body, "Not created", &note);
    }
    Ok(made)
}

/// Whether the work a task belongs to was asked for or approved, so that its
/// subtasks need no approval of their own.
fn wanted(store: &Store, task: &Task) -> Result<bool> {
    if task.meta.trust == Trust::Public {
        return Ok(false);
    }
    let mut above: Option<Task> = None;
    // Bounded, so files that name each other as parents cannot hang the run.
    for _ in 0..32 {
        let current = above.as_ref().unwrap_or(task);
        let Some(parent) = lookup(store, current.meta.parent.as_deref())? else {
            break;
        };
        above = Some(parent);
    }
    let root = &above.as_ref().unwrap_or(task).meta;
    Ok(root.extra.contains_key(APPROVAL)
        || matches!(
            root.source,
            Source::Owner | Source::Idle | Source::Webhook(_) | Source::System
        ))
}

/// Moves a waiting task back to the queue; false when it is not waiting.
pub fn wake(store: &Store, id: &str, note: &str, now: Timestamp) -> Result<bool> {
    let Some(mut task) = store
        .task(id)?
        .filter(|task| task.state == TaskState::Waiting)
    else {
        return Ok(false);
    };
    let settings = store.settings()?;
    requeue(&mut task);
    task.meta.updated = now;
    if !note.is_empty() {
        let heading = format!("Woken {}", stamp(&settings, now));
        store::append_section(&mut task.body, &heading, note);
    }
    store.put_task(&task)?;
    Ok(true)
}

/// Queues again, with priority at least high, the tasks whose subtasks are all
/// closed, unless their project rests. Returns their ids.
pub fn wake_parents(store: &Store, now: Timestamp) -> Result<Vec<String>> {
    let waiting = store.tasks(TaskState::Waiting)?.0;
    let mut woken = Vec::new();
    if waiting.is_empty() {
        return Ok(woken);
    }
    let settings = store.settings()?;
    let projects = store.projects()?.0;
    'parents: for mut task in waiting {
        if task
            .meta
            .wait
            .as_ref()
            .is_none_or(|wait| wait.reason != WaitReason::Tasks)
        {
            continue;
        }
        let mut results = String::new();
        for id in &task.meta.children {
            let Some(child) = store.task(id)? else {
                continue;
            };
            if !child.state.closed() {
                continue 'parents;
            }
            results.push_str(&format!(
                "- {id} [{}] {}: {}\n",
                child.state,
                child.meta.title,
                child.meta.summary.as_deref().unwrap_or("-")
            ));
        }
        let project = project_named(&projects, task.meta.project.as_deref());
        let source = &task.meta.source;
        if rest::may_start(&settings, project, source, task.meta.priority, now).is_err() {
            continue;
        }
        requeue(&mut task);
        task.meta.priority = task.meta.priority.min(Priority::High);
        task.meta.updated = now;
        results.push_str("\nPut these together into the outcome of this task.");
        let heading = format!("Subtasks closed {}", stamp(&settings, now));
        store::append_section(&mut task.body, &heading, &results);
        store.put_task(&task)?;
        woken.push(task.meta.id);
    }
    Ok(woken)
}

/// The wait as the queue can act on it, or why it cannot.
fn usable_wait(wait: Option<Wait>, now: Timestamp) -> Result<Wait, &'static str> {
    let mut wait = wait.ok_or("`waiting` without `wait`")?;
    if wait.on.trim().is_empty() {
        return Err("`wait.on` is empty");
    }
    wait.check = wait.check.filter(|check| !check.trim().is_empty());
    match wait.reason {
        WaitReason::Tasks => {
            return Err("`wait.reason` tasks is not for `waiting`: return `delegated`");
        }
        WaitReason::Time if wait.until.is_none() => return Err("a time wait needs `wait.until`"),
        WaitReason::Ci if wait.check.is_none() && wait.until.is_none() => {
            wait.until = now.checked_add(CI_FALLBACK).ok();
        }
        WaitReason::Time | WaitReason::Ci | WaitReason::Person => {}
    }
    Ok(wait)
}

/// Adds what a run learned to the member's memory and the project's. A run that
/// read a stranger's text does not write memory, which later prompts trust.
fn remember(store: &Store, meta: &TaskMeta, lessons: &[String]) -> Result<()> {
    if lessons.is_empty() || meta.trust == Trust::Public {
        return Ok(());
    }
    let member = format!("agents/{}/memory.md", meta.member);
    let project = meta
        .project
        .as_ref()
        .map(|slug| format!("memory/projects/{slug}.md"));
    for path in std::iter::once(member).chain(project) {
        let mut text = store.read(&path)?.unwrap_or_default();
        let mut known: BTreeSet<String> = text
            .lines()
            .map(|line| line.trim_start_matches(['-', ' ']).to_owned())
            .collect();
        let before = text.len();
        for lesson in lessons {
            let lesson = lesson.split_whitespace().collect::<Vec<_>>().join(" ");
            if lesson.is_empty() || !known.insert(lesson.clone()) {
                continue;
            }
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str("- ");
            text.push_str(&lesson);
            text.push('\n');
        }
        if text.len() != before {
            store.write(&path, &text)?;
        }
    }
    Ok(())
}

fn record(
    task: &mut Task,
    settings: &Settings,
    host: &str,
    status: &str,
    text: &str,
    now: Timestamp,
) {
    let runtime = task
        .meta
        .session
        .as_ref()
        .map(|session| session.runtime.as_str())
        .or(task.meta.runtime.as_deref())
        .unwrap_or("?");
    let mut heading = format!("Run {} · {host} · {runtime}", stamp(settings, now));
    if let Some(started) = task.meta.started {
        let seconds = now.duration_since(started).as_secs().max(0);
        heading = format!("{heading} · {seconds}s");
    }
    let text = format!("**{status}** — {}", text.trim());
    store::append_section(&mut task.body, &heading, &text);
}

/// The member named, else the project's, else `lead`; one without a profile or
/// switched off is `lead`.
fn member_for(
    store: &Store,
    settings: &Settings,
    named: Option<&str>,
    project: Option<&Project>,
) -> Result<String> {
    let Some(id) = named.or_else(|| project?.member.as_deref()) else {
        return Ok(LEAD.to_owned());
    };
    let disabled = settings
        .members
        .get(id)
        .is_some_and(|member| member.disabled);
    let known = !disabled && store.members()?.0.iter().any(|member| member.id == id);
    Ok(if known { id } else { LEAD }.to_owned())
}

/// The title on one line, from the first line of the details when there is none.
pub(crate) fn title_of(title: &str, details: &str) -> String {
    let title = title.trim();
    let text = if title.is_empty() {
        details.trim()
    } else {
        title
    };
    text.lines().next().unwrap_or_default().trim().to_owned()
}

fn project_named<'a>(projects: &'a [Project], slug: Option<&str>) -> Option<&'a Project> {
    projects
        .iter()
        .find(|project| Some(project.slug.as_str()) == slug)
}

fn load(store: &Store, settings: &Settings, id: &str) -> Result<Task> {
    store
        .task(id)?
        .ok_or_else(|| anyhow!(tr!(settings, "没有任务 {}", "no task {}", id)))
}

fn lookup(store: &Store, id: Option<&str>) -> Result<Option<Task>> {
    Ok(match id {
        Some(id) => store.task(id)?,
        None => None,
    })
}

/// The task while this claim of it holds.
fn claimed(store: &Store, id: &str, host: &str, started: Timestamp) -> Result<Option<Task>> {
    Ok(store.task(id)?.filter(|task| {
        task.state == TaskState::Active
            && task.meta.claimed_by.as_deref() == Some(host)
            && task.meta.started == Some(started)
    }))
}

pub(crate) fn open_tasks(store: &Store) -> Result<Vec<Task>> {
    let mut tasks = Vec::new();
    for state in TaskState::ALL {
        if !state.closed() {
            tasks.extend(store.tasks(state)?.0);
        }
    }
    Ok(tasks)
}

/// The task and everything below it, itself first.
fn subtree(store: &Store, root: Task) -> Result<Vec<Task>> {
    let mut open = open_tasks(store)?;
    open.retain(|task| task.meta.id != root.meta.id);
    let mut tree = vec![root];
    let mut next = 0;
    while next < tree.len() {
        let id = tree[next].meta.id.clone();
        let children = tree[next].meta.children.clone();
        let (below, rest): (Vec<_>, Vec<_>) = open.into_iter().partition(|task| {
            task.meta.parent.as_deref() == Some(id.as_str()) || children.contains(&task.meta.id)
        });
        open = rest;
        tree.extend(below);
        // A closed child may still have open ones below it.
        for child in children {
            if tree.iter().all(|task| task.meta.id != child)
                && let Some(task) = store.task(&child)?
            {
                tree.push(task);
            }
        }
        next += 1;
    }
    Ok(tree)
}

/// Back to the queue, unclaimed. The session stays.
pub(crate) fn requeue(task: &mut Task) {
    task.state = TaskState::Inbox;
    let meta = &mut task.meta;
    meta.claimed_by = None;
    meta.started = None;
    meta.finished = None;
    meta.not_before = None;
    meta.wait = None;
}

pub(crate) fn reset_counts(task: &mut Task) {
    task.meta.attempt = 0;
    task.meta.stalls = 0;
    task.meta.wakes = 0;
}

pub(crate) fn mark_unread(task: &mut Task) {
    task.meta.extra.insert(UNREAD.to_owned(), true.into());
}

fn park(task: &mut Task, wait: Wait) {
    task.state = TaskState::Waiting;
    let meta = &mut task.meta;
    meta.claimed_by = None;
    meta.started = None;
    meta.wait = Some(wait);
}

pub(crate) fn close(task: &mut Task, state: TaskState, now: Timestamp) {
    task.state = state;
    let meta = &mut task.meta;
    meta.finished = Some(now);
    meta.updated = now;
    meta.gate_override = None;
    meta.not_before = None;
    meta.wait = None;
}

/// `2026-12-30 09:55` in the owner's time zone.
pub(crate) fn stamp(settings: &Settings, now: Timestamp) -> String {
    now.to_zoned_datetime(schedule::zone(&settings.owner.timezone))
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

pub(crate) fn journal(
    store: &Store,
    settings: &Settings,
    now: Timestamp,
    line: &str,
) -> Result<()> {
    let zoned = now.to_zoned_datetime(schedule::zone(&settings.owner.timezone));
    store.journal(&zoned, line)?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU32, Ordering},
    };

    use niuma_core::{Autonomy, SessionRef};

    use super::*;

    /// A store with the members `lead`, `reviewer` and `chief-of-staff`,
    /// removed when dropped.
    pub(crate) struct Fixture {
        pub store: Store,
        root: PathBuf,
    }

    impl Fixture {
        pub(crate) fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let root = std::env::temp_dir().join(format!(
                "niumad-rules-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            let store = Store::open(&root).expect("opens the store");
            for member in ["lead", "reviewer", "chief-of-staff"] {
                store
                    .write(
                        &format!("agents/{member}/profile.md"),
                        &format!("---\nname: {member}\n---\n"),
                    )
                    .expect("writes a profile");
            }
            Self { store, root }
        }

        pub(crate) fn task(&self, id: &str) -> Task {
            self.store
                .task(id)
                .expect("reads")
                .expect("the task exists")
        }

        /// Claims the task for `mac` and settles it.
        pub(crate) fn run(&self, id: &str, outcome: Outcome, now: Timestamp) -> Vec<HubEvent> {
            claim(&self.store, id, "mac", now)
                .expect("claims")
                .expect("it is queued");
            settle(&self.store, id, "mac", now, outcome, None, now).expect("settles")
        }

        pub(crate) fn create(&self, title: &str, source: Source, now: Timestamp) -> Task {
            create(&self.store, draft(title, source), None, now).expect("creates")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// Minutes after noon in the owner's zone, outside the rest hours.
    pub(crate) fn at(minutes: i64) -> Timestamp {
        let noon: Timestamp = "2026-12-30T04:00:00Z".parse().expect("a time");
        noon + SignedDuration::from_mins(minutes)
    }

    pub(crate) fn draft(title: &str, source: Source) -> Draft {
        Draft {
            new: NewTask {
                title: title.to_owned(),
                ..NewTask::default()
            },
            source,
            trust: Trust::Owner,
            parent: None,
            depth: 0,
            thread_key: None,
            branch: None,
            requires: Vec::new(),
            heavy: false,
            readonly: false,
        }
    }

    pub(crate) fn result(status: RunStatus, summary: &str) -> RunResult {
        RunResult {
            status,
            summary: summary.to_owned(),
            question: None,
            options: Vec::new(),
            recommendation: None,
            wait: None,
            followups: Vec::new(),
            lessons: Vec::new(),
            attachments: Vec::new(),
        }
    }

    fn followup(title: &str) -> Followup {
        Followup {
            title: title.to_owned(),
            body: String::new(),
            project: None,
            member: None,
            priority: Priority::Normal,
            requires: Vec::new(),
        }
    }

    fn delegated(titles: &[&str]) -> Outcome {
        let mut result = result(RunStatus::Delegated, "split");
        result.followups = titles.iter().map(|title| followup(title)).collect();
        Outcome::Result(result)
    }

    fn done(summary: &str) -> Outcome {
        Outcome::Result(result(RunStatus::Done, summary))
    }

    #[test]
    fn a_parent_goes_on_when_its_subtasks_are_closed() {
        let fx = Fixture::new();
        let mut draft = draft("ship it", Source::Owner);
        draft.new.priority = Priority::Low;
        let parent = create(&fx.store, draft, None, at(0)).expect("creates");
        let id = parent.meta.id.as_str();
        fx.run(id, delegated(&["build", "review"]), at(1));

        let parent = fx.task(id);
        assert_eq!(parent.state, TaskState::Waiting);
        let [build, review] = parent.meta.children.as_slice() else {
            panic!("two subtasks: {:?}", parent.meta.children);
        };
        let child = fx.task(build);
        // Subtasks of the owner's work start without approval.
        assert_eq!(child.state, TaskState::Inbox);
        assert_eq!(child.meta.parent.as_deref(), Some(id));
        assert_eq!((child.meta.depth, child.meta.priority), (1, Priority::Low));

        fx.run(build, done("built"), at(2));
        assert!(wake_parents(&fx.store, at(3)).expect("wakes").is_empty());
        fx.run(review, done("reviewed"), at(4));
        assert_eq!(wake_parents(&fx.store, at(5)).expect("wakes"), [id]);
        let parent = fx.task(id);
        assert_eq!(parent.state, TaskState::Inbox);
        assert_eq!(parent.meta.priority, Priority::High);
        assert!(parent.body.contains("built") && parent.body.contains("reviewed"));
    }

    #[test]
    fn cancelling_a_running_subtask_stops_it_and_wakes_the_parent() {
        let fx = Fixture::new();
        let parent = fx.create("ship it", Source::Owner, at(0)).meta.id;
        fx.run(&parent, delegated(&["build"]), at(1));
        let child = fx.task(&parent).meta.children[0].clone();
        claim(&fx.store, &child, "linux", at(2)).expect("claims");

        let (stop, _) = cancel(&fx.store, &child, false, at(3)).expect("cancels");
        assert_eq!(stop, std::slice::from_ref(&child));
        assert_eq!(fx.task(&child).state, TaskState::Rejected);
        assert_eq!(fx.task(&parent).state, TaskState::Inbox);
        // The stopped run's result no longer counts.
        let late = settle(&fx.store, &child, "linux", at(2), done("late"), None, at(4));
        assert!(late.expect("settles").is_empty());
        assert_eq!(fx.task(&child).state, TaskState::Rejected);
    }

    #[test]
    fn cancelling_a_parent_reaches_every_subtask() {
        let fx = Fixture::new();
        let parent = fx.create("ship it", Source::Owner, at(0)).meta.id;
        fx.run(&parent, delegated(&["a", "b", "c"]), at(1));
        let children = fx.task(&parent).meta.children;
        claim(&fx.store, &children[0], "mac", at(2)).expect("claims");
        let mut ask = result(RunStatus::NeedsDecision, "stuck");
        ask.question = Some("Which?".to_owned());
        fx.run(&children[1], Outcome::Result(ask), at(2));

        let (stop, events) = cancel(&fx.store, &parent, true, at(3)).expect("cancels");
        assert_eq!(stop, [children[0].clone()]);
        assert_eq!(fx.task(&parent).state, TaskState::Done);
        for child in &children {
            assert_eq!(fx.task(child).state, TaskState::Rejected);
        }
        assert!(fx.store.decisions(true).expect("lists").0.is_empty());
        assert!(events.iter().any(|event| event.withdrawn.is_some()));
    }

    #[test]
    fn a_stale_claim_changes_nothing() {
        let fx = Fixture::new();
        let id = fx.create("work", Source::Owner, at(0)).meta.id;
        claim(&fx.store, &id, "mac", at(1)).expect("claims");
        release(&fx.store, &id, "mac", at(1), "asleep", None, at(2)).expect("releases");
        claim(&fx.store, &id, "linux", at(3)).expect("claims");

        release(&fx.store, &id, "mac", at(1), "again", None, at(4)).expect("releases");
        let events = settle(&fx.store, &id, "mac", at(1), done("old"), None, at(4));
        assert!(events.expect("settles").is_empty());
        // The same host with an earlier claim is just as stale.
        let events = settle(&fx.store, &id, "linux", at(1), done("old"), None, at(4));
        assert!(events.expect("settles").is_empty());
        let task = fx.task(&id);
        assert_eq!(task.state, TaskState::Active);
        assert_eq!(task.meta.claimed_by.as_deref(), Some("linux"));
        assert!(!task.body.contains("old"));
    }

    #[test]
    fn the_seventh_wait_asks_the_owner() {
        let fx = Fixture::new();
        let id = fx.create("release", Source::Owner, at(0)).meta.id;
        let waiting = || {
            let mut result = result(RunStatus::Waiting, "not yet");
            result.wait = Some(Wait {
                reason: WaitReason::Person,
                on: "the tag".to_owned(),
                until: None,
                check: None,
            });
            Outcome::Result(result)
        };
        for round in 0..6 {
            fx.run(&id, waiting(), at(round));
            assert!(
                wake(&fx.store, &id, "", at(round)).expect("wakes"),
                "{round}"
            );
        }
        let events = fx.run(&id, waiting(), at(10));
        let task = fx.task(&id);
        assert_eq!(task.state, TaskState::Blocked);
        let card = task.meta.decision.expect("a card");
        let card = fx.store.decision(&card).expect("reads").expect("exists");
        assert!(card.meta.held);
        assert!(events.iter().any(|event| event.kind == EventKind::Decision));
    }

    #[test]
    fn errors_retry_and_then_fail_with_one_event() {
        let fx = Fixture::new();
        let id = fx.create("work", Source::Owner, at(0)).meta.id;
        let error = || Outcome::Error {
            message: "boom".to_owned(),
            jitter: 0.5,
        };
        assert!(fx.run(&id, error(), at(1)).is_empty());
        let task = fx.task(&id);
        assert_eq!(task.state, TaskState::Inbox);
        assert_eq!(task.meta.attempt, 1);
        assert_eq!(
            task.meta.not_before,
            Some(at(1) + SignedDuration::from_secs(30))
        );
        assert!(fx.run(&id, error(), at(2)).is_empty());
        let events = fx.run(&id, error(), at(3));
        assert_eq!(fx.task(&id).state, TaskState::Failed);
        assert_eq!(events.len(), 1);
        assert!(!events[0].thread);
    }

    #[test]
    fn follow_ups_stop_at_the_depth_limit() {
        let fx = Fixture::new();
        let mut deep = draft("deep", Source::Owner);
        deep.depth = 4;
        let id = create(&fx.store, deep, None, at(0))
            .expect("creates")
            .meta
            .id;
        fx.run(&id, delegated(&["further"]), at(1));
        let task = fx.task(&id);
        // Nothing to wait for, so it is tried again and told why.
        assert_eq!(task.state, TaskState::Inbox);
        assert_eq!(task.meta.attempt, 1);
        assert!(task.meta.children.is_empty() && task.body.contains("further"));

        let mut more = result(RunStatus::Done, "finished");
        more.followups = vec![followup("and then")];
        fx.run(&id, Outcome::Result(more), at(2));
        let task = fx.task(&id);
        assert_eq!(task.state, TaskState::Done);
        assert!(task.body.contains("and then"));
        assert_eq!(open_tasks(&fx.store).expect("lists").len(), 0);
    }

    #[test]
    fn follow_ups_are_new_tasks_proposed_once_while_onboarding() {
        let fx = Fixture::new();
        let settings = fx.store.settings().expect("settings");
        assert_eq!(settings.autonomy, Autonomy::Onboarding);
        let mut more = result(RunStatus::Done, "finished");
        more.followups = (0..10).map(|n| followup(&format!("next {n}"))).collect();
        more.followups.push(followup("next 0"));
        let first = fx.create("first", Source::Owner, at(0)).meta.id;
        fx.run(&first, Outcome::Result(more.clone()), at(1));
        let proposed = fx.store.tasks(TaskState::Proposed).expect("lists").0;
        assert_eq!(proposed.len(), 8);
        assert_eq!(proposed[0].meta.follows.as_deref(), Some(first.as_str()));
        assert!(fx.task(&first).body.contains("next 9"));

        more.followups.truncate(2);
        let second = fx.create("second", Source::Owner, at(2)).meta.id;
        fx.run(&second, Outcome::Result(more), at(3));
        assert_eq!(
            fx.store.tasks(TaskState::Proposed).expect("lists").0.len(),
            8
        );
    }

    #[test]
    fn words_reopen_a_finished_task_in_its_session() {
        let fx = Fixture::new();
        let mut routine = draft("work", Source::Routine("daily".to_owned()));
        routine.readonly = true;
        let id = create(&fx.store, routine, None, at(0))
            .expect("creates")
            .meta
            .id;
        claim(&fx.store, &id, "mac", at(1)).expect("claims");
        let mut task = fx.task(&id);
        let session = SessionRef {
            runtime: "claude".to_owned(),
            id: "s1".to_owned(),
            host: "mac".to_owned(),
            cwd: "/tmp".to_owned(),
        };
        task.meta.session = Some(session.clone());
        fx.store.put_task(&task).expect("saves");
        let events = settle(&fx.store, &id, "mac", at(1), done("ok"), None, at(2));
        assert!(events.expect("settles")[0].thread);
        assert!(fx.task(&id).body.contains("· mac · claude"));

        let (amended, _) = amend(&fx.store, &id, "one more", "owner", None, at(3)).expect("amends");
        assert!(matches!(amended, Amended::Queued(_)));
        let task = fx.task(&id);
        assert_eq!(task.state, TaskState::Inbox);
        assert_eq!(task.meta.session, Some(session));
        assert_eq!(task.meta.finished, None);
        // The owner now waits for the answer, so it is not tucked in the thread.
        assert!(!fx.run(&id, done("added"), at(4))[0].thread);
    }

    #[test]
    fn a_picked_model_stays_until_another_runtime_is_picked() {
        let fx = Fixture::new();
        let id = fx.create("work", Source::Owner, at(0)).meta.id;
        let to = |runtime, model, effort| Assign {
            runtime,
            model,
            effort,
            ..Assign::default()
        };
        let picks = |to| {
            let meta = reassign(&fx.store, &id, to, at(1)).expect("reassigns").meta;
            (meta.runtime, meta.model_pin, meta.effort_pin, meta.model)
        };
        let some = |text: &str| Some(text.to_owned());

        let omp = to(Some("omp"), Some("gpt"), Some("high"));
        let held = (some("omp"), some("gpt"), some("high"), some("gpt"));
        assert_eq!(picks(omp), held);
        assert_eq!(picks(to(Some("omp"), None, None)), held);
        assert_eq!(
            picks(to(Some("claude"), None, None)),
            (some("claude"), None, None, None)
        );
    }

    #[test]
    fn words_during_a_run_make_it_run_again_unless_heard() {
        let fx = Fixture::new();
        let id = fx.create("work", Source::Owner, at(0)).meta.id;
        claim(&fx.store, &id, "mac", at(1)).expect("claims");
        let (amended, _) =
            amend(&fx.store, &id, "also this", "owner", None, at(2)).expect("amends");
        assert!(matches!(amended, Amended::Running(_)));
        let events = settle(&fx.store, &id, "mac", at(1), done("old"), None, at(3));
        assert!(events.expect("settles").is_empty());
        assert_eq!(fx.task(&id).state, TaskState::Inbox);

        claim(&fx.store, &id, "mac", at(4)).expect("claims");
        amend(&fx.store, &id, "and this", "owner", None, at(5)).expect("amends");
        heard(&fx.store, &id).expect("marks");
        settle(&fx.store, &id, "mac", at(4), done("all"), None, at(6)).expect("settles");
        assert_eq!(fx.task(&id).state, TaskState::Done);
    }

    #[test]
    fn lessons_are_kept_once_and_never_from_strangers() {
        let fx = Fixture::new();
        let learn = |trust| {
            let mut draft = draft("work", Source::Owner);
            draft.trust = trust;
            let id = create(&fx.store, draft, None, at(0))
                .expect("creates")
                .meta
                .id;
            let mut outcome = result(RunStatus::Done, "ok");
            outcome.lessons = vec![format!("{trust:?} lesson")];
            fx.run(&id, Outcome::Result(outcome), at(1));
        };
        learn(Trust::Owner);
        learn(Trust::Owner);
        learn(Trust::Public);
        let memory = fx.store.read("agents/lead/memory.md").expect("reads");
        assert_eq!(memory.as_deref(), Some("- Owner lesson\n"));
    }
}
