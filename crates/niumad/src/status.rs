//! What a machine says about itself (`fleet/hosts/<name>.json`) and the
//! `Status` the primary publishes for the app.

use std::{fs, sync::Arc};

use anyhow::Result;
use jiff::{SignedDuration, Timestamp};
use niuma_core::{
    autonomy,
    model::{
        DecisionKind, DecisionView, Hold, HostView, MemberView, Settings, Status, Task, TaskState,
        TaskView,
    },
    rest,
    store::Store,
};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::{
    ctx::Ctx,
    judge,
    queue::{self, View},
    runtimes,
};

/// A status goes out at most this often.
const MIN_GAP: SignedDuration = SignedDuration::from_secs(2);
/// An unchanged status still goes out this often, so the app's "last seen" and
/// load stay fresh.
const REFRESH: SignedDuration = SignedDuration::from_mins(5);
/// The closed tasks the lists show.
const CLOSED_SHOWN: usize = 30;
/// The last status sent, in `~/.niuma`.
const SENT: &str = "status.json";

#[derive(Serialize, Deserialize)]
struct Sent {
    at: Timestamp,
    status: Status,
}

/// This machine as it is now.
pub fn host_view(ctx: &Ctx, settings: &Settings) -> HostView {
    let name = ctx.local.host.clone();
    let mut caps = ctx.local.caps.clone();
    if let Some(own) = settings.hosts.get(&name) {
        for tag in &own.tags {
            if !caps.contains(tag) {
                caps.push(tag.clone());
            }
        }
    }
    HostView {
        primary: ctx.local.primary,
        seen: ctx.now(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        upkeep: Some(ctx.upkeep.view()),
        caps,
        load: ctx.governor.sample(),
        running: ctx.runs.running(),
        max_parallel: ctx.governor.max_parallel(settings, &name),
        accounts: ctx.accounts.views(ctx),
        runtimes: runtimes::available(ctx),
        activity: ctx.runs.activity(),
        name,
    }
}

/// Every machine's last heartbeat, by name.
pub fn hosts(store: &Store) -> Vec<HostView> {
    let Ok(entries) = fs::read_dir(store.root().join("fleet/hosts")) else {
        return Vec::new();
    };
    let mut hosts: Vec<HostView> = entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension()? != "json" || path.file_name()?.to_str()?.starts_with('.') {
                return None;
            }
            let text = fs::read_to_string(&path).ok()?;
            serde_json::from_str(&text)
                .inspect_err(|error| warn!(path = %path.display(), %error, "bad heartbeat"))
                .ok()
        })
        .collect();
    hosts.sort_by(|a, b| a.name.cmp(&b.name));
    hosts
}

/// This machine's file and what it says now.
fn own_file(ctx: &Ctx) -> Result<(String, String)> {
    let view = host_view(ctx, &ctx.settings());
    let path = format!("fleet/hosts/{}.json", view.name);
    let mut text = serde_json::to_string_pretty(&view)?;
    text.push('\n');
    Ok((path, text))
}

pub async fn heartbeat(ctx: &Arc<Ctx>) -> Result<()> {
    let (path, text) = own_file(ctx)?;
    ctx.edit("heartbeat", |store| {
        store.write(&path, &text)?;
        Ok(((), Vec::new()))
    })
    .await?;
    Ok(())
}

/// A heartbeat the owner waits for: it goes up at once, not when the next one
/// is due, and the primary publishes it before its loop may end.
pub async fn report(ctx: &Arc<Ctx>) -> Result<()> {
    let (path, text) = own_file(ctx)?;
    ctx.claim("upkeep", |store| {
        store.write(&path, &text)?;
        Ok(Some(()))
    })
    .await?;
    if ctx.local.primary {
        let now = ctx.now();
        send(ctx, now, build(ctx, now)?).await?;
    }
    Ok(())
}

/// Sends the status when it changed, at most every [`MIN_GAP`].
pub async fn publish(ctx: &Arc<Ctx>) -> Result<()> {
    let now = ctx.now();
    let status = build(ctx, now)?;
    if let Some(last) = queue::load_local::<Option<Sent>>(ctx, SENT) {
        let age = now.duration_since(last.at);
        if age < REFRESH && same(&last.status, &status) {
            return Ok(());
        }
        if age < MIN_GAP {
            // Too soon: a later tick sends what is true then.
            let wait = (MIN_GAP - age.max(SignedDuration::ZERO)).unsigned_abs();
            let ctx = ctx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                ctx.nudge();
            });
            return Ok(());
        }
    }
    send(ctx, now, status).await
}

async fn send(ctx: &Ctx, now: Timestamp, status: Status) -> Result<()> {
    ctx.hub.put_state(&status).await?;
    queue::save_local(ctx, SENT, &Sent { at: now, status })
}

/// Whether nothing but the hosts' clocks and load differs.
fn same(a: &Status, b: &Status) -> bool {
    let hosts = |a: &HostView, b: &HostView| {
        let HostView {
            name,
            primary,
            seen: _,
            os,
            arch,
            version,
            upkeep,
            caps,
            load: _,
            running,
            max_parallel,
            accounts,
            runtimes,
            activity,
        } = a;
        *name == b.name
            && *primary == b.primary
            && *os == b.os
            && *arch == b.arch
            && *version == b.version
            && *upkeep == b.upkeep
            && *caps == b.caps
            && *running == b.running
            && *max_parallel == b.max_parallel
            && *accounts == b.accounts
            && *runtimes == b.runtimes
            && *activity == b.activity
    };
    a.tasks == b.tasks
        && a.decisions == b.decisions
        && a.members == b.members
        && a.runtimes == b.runtimes
        && a.rest == b.rest
        && a.project_rest == b.project_rest
        && a.hosts.len() == b.hosts.len()
        && a.hosts.iter().zip(&b.hosts).all(|(a, b)| hosts(a, b))
}

fn build(ctx: &Ctx, now: Timestamp) -> Result<Status> {
    let store = ctx.store();
    let view = View::new(ctx)?;
    let settings = &view.settings;

    let mut open = Vec::new();
    let mut closed = Vec::new();
    for state in TaskState::ALL {
        let into = match state {
            TaskState::Done | TaskState::Failed | TaskState::Rejected => &mut closed,
            _ => &mut open,
        };
        into.extend(queue::listed(store.tasks(state))?);
    }
    closed.sort_by_key(|task| std::cmp::Reverse(task.meta.finished.unwrap_or(task.meta.updated)));
    closed.truncate(CLOSED_SHOWN);
    open.append(&mut closed);
    open.sort_by(|a, b| (b.meta.created, &b.meta.id).cmp(&(a.meta.created, &a.meta.id)));
    let tasks = open.iter().map(|task| task_view(task, &view)).collect();

    let decisions = queue::listed(store.decisions(true))?
        .into_iter()
        .filter(|card| card.meta.held || card.meta.kind != DecisionKind::Decision)
        .map(|card| DecisionView {
            id: card.meta.id,
            kind: card.meta.kind,
            project: card.meta.project,
            task: card.meta.tasks.into_iter().next(),
            member: card.meta.member,
            question: card.meta.question,
            body: card.body,
            options: card.meta.options,
            recommendation: card.meta.recommendation,
            attachments: card.meta.attachments,
            created: card.meta.created,
        })
        .collect();

    let members = queue::listed(store.members())?
        .into_iter()
        .map(|member| {
            let own = settings.members.get(&member.id);
            MemberView {
                runtimes: own
                    .map(|own| &own.runtimes)
                    .filter(|runtimes| !runtimes.is_empty())
                    .unwrap_or(&settings.runtime_order)
                    .clone(),
                model: own.and_then(|own| own.model.clone()),
                autonomy: autonomy::level(settings, &member.id),
                id: member.id,
                name: member.name,
                about: member.about,
            }
        })
        .collect();

    Ok(Status {
        tasks,
        decisions,
        members,
        runtimes: runtimes::views(ctx, &view.hosts),
        rest: rest::state(settings, None, now),
        project_rest: view
            .projects
            .iter()
            .filter(|project| project.rest.is_some())
            .map(|project| {
                (
                    project.slug.clone(),
                    rest::state(settings, Some(project), now),
                )
            })
            .collect(),
        hosts: view.hosts,
    })
}

fn task_view(task: &Task, view: &View) -> TaskView {
    let meta = &task.meta;
    let session = meta.session.as_ref();
    TaskView {
        id: meta.id.clone(),
        title: meta.title.clone(),
        state: task.state,
        project: meta.project.clone(),
        member: meta.member.clone(),
        source: meta.source.clone(),
        priority: meta.priority,
        repo: meta.repo.clone(),
        thread_key: meta.thread_key.clone(),
        branch: meta.branch.clone(),
        host: meta
            .claimed_by
            .clone()
            .or_else(|| session.map(|session| session.host.clone()))
            .or_else(|| meta.host.clone().filter(|host| host != "any")),
        runtime: meta
            .runtime
            .clone()
            .or_else(|| session.map(|session| session.runtime.clone())),
        model: meta.model.clone(),
        effort: meta.effort.clone(),
        decision: meta.decision.clone(),
        parent: meta.parent.clone(),
        summary: meta.summary.clone(),
        wait: meta.wait.clone(),
        hold: (task.state == TaskState::Inbox)
            .then(|| {
                queue::hold_of(view, task)
                    .or_else(|| judge::awaits_plan(task, view.now).then_some(Hold::Planning))
            })
            .flatten(),
        activity: view
            .hosts
            .iter()
            .find(|host| Some(&host.name) == meta.claimed_by.as_ref())
            .and_then(|host| host.activity.get(&meta.id))
            .cloned(),
        created: meta.created,
        updated: meta.updated,
        started: meta.started,
        finished: meta.finished,
    }
}
