//! What waits at the hub for the primary, in order: the owner's messages and
//! operations, and webhook deliveries.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    slice,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use anyhow::{Context as _, Result, bail};
use niuma_core::{
    autonomy,
    model::{
        AnsweredBy, DecisionKind, Delivery, DeliveryOutcome, DeliveryState, EventKind, HubEvent,
        InboxItem, InboxKind, Language, Op, Source, Trust,
    },
    rest,
};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::{
    brain,
    ctx::Ctx,
    decisions, events, flows,
    github::route,
    guests, queue, routines,
    tasks::{self, Amended, Draft},
};

/// How far the inbox is applied, in `~/.niuma`.
const STATE: &str = "inbox.json";
/// The messages the brain has not answered yet, one per line, in `~/.niuma`.
const HELD: &str = "held.jsonl";
/// Times a delivery that cannot be routed is tried before it is given up.
const DELIVERY_TRIES: u32 = 3;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Applied {
    /// The `seq` of the last item whose effect is committed.
    last: u64,
    /// Failed tries of the delivery after it.
    failures: u32,
}

/// Applies what the inbox holds and hands the other messages to the brain.
pub async fn drain(ctx: &Arc<Ctx>) -> Result<()> {
    let taken = take(ctx).await;
    answer_held(ctx);
    taken
}

async fn take(ctx: &Arc<Ctx>) -> Result<()> {
    let mut applied: Applied = queue::load_local(ctx, STATE);
    loop {
        // Asking for what follows `last` is what acknowledges it.
        let items = ctx.hub.inbox(applied.last).await?;
        if items.iter().all(|item| item.seq <= applied.last) {
            return Ok(());
        }
        apply_items(ctx, &mut applied, items).await?;
    }
}

/// Applies the items not applied before, noting each as soon as its effect is
/// committed.
async fn apply_items(ctx: &Arc<Ctx>, applied: &mut Applied, items: Vec<InboxItem>) -> Result<()> {
    for item in items {
        if item.seq <= applied.last {
            continue;
        }
        match item.what {
            InboxKind::Message(message) => take_message(ctx, &message).await?,
            InboxKind::Op(op) => {
                if let Err(error) = apply(ctx, op).await {
                    warn!(seq = item.seq, "cannot apply: {error:#}");
                    tell(ctx, ("操作没有生效", "That did not work"), &error).await;
                }
            }
            InboxKind::Delivery(delivery) => take_delivery(ctx, applied, &delivery).await?,
            InboxKind::Guest(request) => guests::take(ctx, request).await?,
        }
        applied.last = item.seq;
        applied.failures = 0;
        queue::save_local(ctx, STATE, applied)?;
    }
    Ok(())
}

/// Says in the general channel what went wrong with something of the owner's.
async fn tell(ctx: &Ctx, what: (&str, &str), error: &anyhow::Error) {
    let text = match ctx.settings().owner.language {
        Language::Zh => format!("{}：{error}", what.0),
        Language::En => format!("{}: {error}", what.1),
    };
    let event = events::say(EventKind::Notice, "hub", text).build(ctx.now());
    ctx.post(vec![event]).await;
}

async fn take_delivery(ctx: &Arc<Ctx>, applied: &mut Applied, delivery: &Delivery) -> Result<()> {
    let outcome = match route::delivery(ctx, delivery).await {
        Ok(outcome) => outcome,
        // It may pass: keep it, and what follows it, for the next tick.
        Err(error) if applied.failures + 1 < DELIVERY_TRIES => {
            applied.failures += 1;
            queue::save_local(ctx, STATE, applied)?;
            return Err(error.context(format!("cannot route the delivery {}", delivery.id)));
        }
        Err(error) => DeliveryOutcome {
            id: delivery.id.clone(),
            state: DeliveryState::Failed,
            reason: Some(format!("{error:#}")),
            task: None,
        },
    };
    if let Some(repo) = delivery.payload["repository"]["full_name"].as_str() {
        flows::wake(ctx, repo);
    }
    ctx.hub.post_outcomes(slice::from_ref(&outcome)).await?;
    Ok(())
}

/// Applies an answer or words for a task directly; the rest is the brain's.
async fn take_message(ctx: &Arc<Ctx>, message: &HubEvent) -> Result<()> {
    match direct(ctx, message).await {
        Ok(true) => Ok(()),
        Ok(false) => keep(ctx, message),
        Err(error) => {
            warn!(message = %message.id, "cannot apply it directly: {error:#}");
            keep(ctx, message)
        }
    }
}

/// `D-0001 B`: the card's id and what follows it.
fn bare_answer(text: &str) -> Option<(&str, &str)> {
    let text = text.trim();
    let rest = text
        .strip_prefix("D-")
        .or_else(|| text.strip_prefix("P-"))?;
    let number = rest
        .strip_prefix(|c: char| c.is_ascii_uppercase())
        .unwrap_or(rest);
    let after = number.trim_start_matches(|c: char| c.is_ascii_digit());
    if number.len() - after.len() < 4 || after.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return None;
    }
    let id = &text[..text.len() - after.len()];
    let answer = after.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, ':' | '：' | ',' | '，' | '-')
    });
    Some((id, answer))
}

/// Whether the message was a plain answer to an open card or words in a task's
/// thread, and is applied.
async fn direct(ctx: &Ctx, message: &HubEvent) -> Result<bool> {
    let reference = message.reference.as_deref();
    if let Some((id, answer)) = bare_answer(&message.text) {
        return answer_card(ctx, id, answer).await;
    }
    let Some(reference) = reference else {
        return Ok(false);
    };
    if reference.starts_with("D-") || reference.starts_with("P-") {
        return answer_card(ctx, reference, message.text.trim()).await;
    }
    if !message.thread || ctx.store().task(reference)?.is_none() {
        return Ok(false);
    }
    let mut words = message.text.clone();
    if !message.attachments.is_empty() {
        words.push_str("\n\nAttachments: ");
        words.push_str(&message.attachments.join(" "));
    }
    amend(ctx, reference, &words).await?;
    Ok(true)
}

/// Answers an open card. Words to a closed one, and words that pick nothing
/// from a batch of proposals, are for the brain.
async fn answer_card(ctx: &Ctx, id: &str, answer: &str) -> Result<bool> {
    let (tag, now) = (ctx.local.tag, ctx.now());
    if answer.is_empty() {
        return Ok(false);
    }
    ctx.edit(&format!("answer {id}"), |store| {
        let takes = store.decision(id)?.is_some_and(|card| {
            card.open
                && (card.meta.kind != DecisionKind::Proposals
                    || autonomy::parse_picks(answer, card.meta.tasks.len()).is_some())
        });
        if !takes {
            return Ok((false, Vec::new()));
        }
        let events = decisions::answer(store, id, answer, AnsweredBy::Owner, tag, now)?;
        Ok((true, events))
    })
    .await
}

/// Adds words to a task, handing them to its run when it runs here.
async fn amend(ctx: &Ctx, id: &str, words: &str) -> Result<Amended> {
    let (tag, now) = (ctx.local.tag, ctx.now());
    let amended = ctx
        .edit(&format!("words for {id}"), |store| {
            tasks::amend(store, id, words, "owner", tag, now)
        })
        .await?;
    if matches!(amended, Amended::Running(_)) {
        // Elsewhere, its machine finds them in the file.
        ctx.runs.words(id, words);
    }
    Ok(amended)
}

/// Does what the owner asked; returns what happened, for the brain.
pub async fn apply(ctx: &Arc<Ctx>, op: Op) -> Result<String> {
    let (tag, now) = (ctx.local.tag, ctx.now());
    let done = match op {
        Op::CreateTask(new) => {
            let task = ctx
                .edit("create a task", |store| {
                    let draft = Draft {
                        new: new.clone(),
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
                    Ok((tasks::create(store, draft, tag, now)?, Vec::new()))
                })
                .await?;
            format!(
                "Created {} ({}): {}",
                task.meta.id, task.state, task.meta.title
            )
        }
        Op::AmendTask { id, text } => match amend(ctx, &id, &text).await? {
            Amended::Queued(task) => format!("{id} has the words and is {}.", task.state),
            Amended::Running(_) => {
                format!("{id} is running; the words reach it with its next prompt.")
            }
        },
        Op::CancelTask { id, done } => {
            let stopped = ctx
                .edit(&format!("close {id}"), |store| {
                    tasks::cancel(store, &id, done, now)
                })
                .await?;
            for task in &stopped {
                ctx.runs.stop(task);
            }
            let how = if done { "done" } else { "cancelled" };
            format!("Closed {id} as {how}.")
        }
        Op::RetryTask { id } => {
            ctx.edit(&format!("retry {id}"), |store| {
                Ok((tasks::retry(store, &id, now)?, Vec::new()))
            })
            .await?;
            format!("{id} is queued again.")
        }
        Op::ApproveTask { id } => {
            ctx.edit(&format!("approve {id}"), |store| {
                Ok(((), tasks::approve(store, &id, now)?))
            })
            .await?;
            format!("Approved {id}.")
        }
        Op::SetPriority { id, priority } => {
            ctx.edit(&format!("priority of {id}"), |store| {
                Ok((tasks::set_priority(store, &id, priority, now)?, Vec::new()))
            })
            .await?;
            format!("{id} has priority {priority:?}.")
        }
        Op::MoveTask { id, project } => {
            ctx.edit(&format!("move {id}"), |store| {
                let task = tasks::move_to(store, &id, project.as_deref(), now)?;
                Ok((task, Vec::new()))
            })
            .await?;
            let to = project.as_deref().unwrap_or("no project");
            format!("Moved {id} to {to}.")
        }
        Op::Reassign {
            id,
            member,
            host,
            runtime,
            model,
            effort,
        } => {
            ctx.edit(&format!("reassign {id}"), |store| {
                let to = tasks::Assign {
                    member: member.as_deref(),
                    host: host.as_deref(),
                    runtime: runtime.as_deref(),
                    model: model.as_deref(),
                    effort: effort.as_deref(),
                };
                let task = tasks::reassign(store, &id, to, now)?;
                Ok((task, Vec::new()))
            })
            .await?;
            format!("Reassigned {id}.")
        }
        Op::AnswerDecision { id, answer } => {
            ctx.edit(&format!("answer {id}"), |store| {
                let events = decisions::answer(store, &id, &answer, AnsweredBy::Owner, tag, now)?;
                Ok(((), events))
            })
            .await?;
            format!("Answered {id}.")
        }
        Op::IgnoreDecision { id } => {
            ctx.edit(&format!("ignore {id}"), |store| {
                Ok(((), decisions::ignore(store, &id, now)?))
            })
            .await?;
            format!("Ignored {id}.")
        }
        Op::Remember { file, text } => {
            remember(ctx, &file, &text).await?;
            format!("Noted in {file}.")
        }
        Op::EditMemory {
            file,
            matching,
            text,
        } => {
            edit_memory(ctx, &file, &matching, text.as_deref()).await?;
            format!("Updated {file}.")
        }
        Op::SaveMember {
            id,
            name,
            about,
            profile,
        } => {
            ctx.edit(&format!("member {id}"), |store| {
                store.put_profile(&id, name.trim(), about.trim(), &profile)?;
                Ok(((), Vec::new()))
            })
            .await?;
            format!("Saved the member {id}.")
        }
        Op::RunRoutine { name } => routines::run_now(ctx, &name).await?,
    };
    ctx.nudge();
    Ok(done)
}

/// Whether the owner's memory lives at the path.
fn check_memory_file(file: &str) -> Result<()> {
    let name = |name: &str| {
        !name.starts_with('.')
            && !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let parts: Vec<&str> = file.split('/').collect();
    let memory = match parts.as_slice() {
        ["memory", file] | ["memory", "projects", file] => file.ends_with(".md") && name(file),
        ["agents", member, "memory.md"] => name(member),
        _ => false,
    };
    if !memory {
        bail!("`{file}` is not a memory file");
    }
    Ok(())
}

/// An entry on one line.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

async fn remember(ctx: &Ctx, file: &str, text: &str) -> Result<()> {
    check_memory_file(file)?;
    let entry = one_line(text);
    if entry.is_empty() {
        bail!("there is nothing to remember");
    }
    let line = format!("- {entry}");
    ctx.edit("remember", |store| {
        let known = store.read(file)?.unwrap_or_default();
        if !known.lines().any(|old| old == line) {
            store.append_line(file, &line)?;
        }
        Ok(((), Vec::new()))
    })
    .await
}

/// Replaces the one entry with `matching` in it, or deletes it without `text`.
async fn edit_memory(ctx: &Ctx, file: &str, matching: &str, text: Option<&str>) -> Result<()> {
    check_memory_file(file)?;
    if matching.trim().is_empty() {
        bail!("say which entry");
    }
    let entry = text.map(one_line).filter(|entry| !entry.is_empty());
    ctx.edit("edit memory", |store| {
        let old = store
            .read(file)?
            .with_context(|| format!("there is no {file}"))?;
        let mut found = old.lines().filter(|line| line.contains(matching));
        let (Some(line), None) = (found.next(), found.next()) else {
            bail!("`{matching}` is not in exactly one entry of {file}");
        };
        let mut new = String::with_capacity(old.len());
        for kept in old.lines() {
            if kept != line {
                new.push_str(kept);
                new.push('\n');
            } else if let Some(entry) = &entry {
                new.push_str("- ");
                new.push_str(entry.trim_start_matches(['-', ' ']));
                new.push('\n');
            }
        }
        store.write(file, &new)?;
        Ok(((), Vec::new()))
    })
    .await
}

/// Guards `held.jsonl`; holds the files a task is answering from.
static ANSWERING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn answering() -> MutexGuard<'static, BTreeSet<PathBuf>> {
    ANSWERING.lock().unwrap_or_else(PoisonError::into_inner)
}

fn held(path: &Path) -> Vec<HubEvent> {
    let text = fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            serde_json::from_str(line)
                .inspect_err(|error| warn!(%error, "a held message cannot be read"))
                .ok()
        })
        .collect()
}

fn save_held(path: &Path, messages: &[HubEvent]) -> Result<()> {
    let mut text = Vec::new();
    for message in messages {
        serde_json::to_writer(&mut text, message)?;
        text.push(b'\n');
    }
    queue::write_local(path, &text)
}

/// Keeps a message until the brain has answered it.
pub(crate) fn keep(ctx: &Ctx, message: &HubEvent) -> Result<()> {
    let path = ctx.home.path(HELD);
    let _guard = answering();
    let mut messages = held(&path);
    if messages.iter().all(|held| held.id != message.id) {
        messages.push(message.clone());
        save_held(&path, &messages)?;
    }
    Ok(())
}

fn chat_answers(ctx: &Ctx) -> bool {
    !ctx.stopping() && rest::chat_answers(&ctx.settings(), ctx.now())
}

/// Has the brain answer what is held, one at a time and in order, beside the
/// tick. During a rest without `chat` the messages stay.
fn answer_held(ctx: &Arc<Ctx>) {
    if !chat_answers(ctx) {
        return;
    }
    let path = ctx.home.path(HELD);
    {
        let mut answering = answering();
        if held(&path).is_empty() || !answering.insert(path.clone()) {
            return;
        }
    }
    let ctx = ctx.clone();
    tokio::spawn(async move {
        loop {
            let next = {
                let mut answering = answering();
                let next = chat_answers(&ctx)
                    .then(|| held(&path).into_iter().next())
                    .flatten();
                if next.is_none() {
                    answering.remove(&path);
                }
                next
            };
            let Some(message) = next else {
                break;
            };
            if let Err(error) = brain::answer(&ctx, &message).await {
                warn!(message = %message.id, "no answer: {error:#}");
                tell(&ctx, ("没能回复这条消息", "Could not answer"), &error).await;
            }
            let _guard = answering();
            let mut messages = held(&path);
            messages.retain(|held| held.id != message.id);
            if let Err(error) = save_held(&path, &messages) {
                // It would be answered over and over.
                warn!("cannot forget an answered message: {error:#}");
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use niuma_core::model::{NewTask, RestMode, RestOverride, Task, TaskState};

    use super::*;
    use crate::testing;

    fn create_op(title: &str) -> InboxKind {
        InboxKind::Op(Op::CreateTask(NewTask {
            title: title.to_owned(),
            ..NewTask::default()
        }))
    }

    fn queued(ctx: &Ctx) -> Vec<Task> {
        queue::listed(ctx.store().tasks(TaskState::Inbox)).expect("lists")
    }

    #[tokio::test]
    async fn an_item_applied_before_a_crash_is_not_applied_again() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        hub.push_inbox(create_op("write the docs"));
        // Applied, and the daemon dies before the hub hears of it.
        let items = ctx.hub.inbox(0).await.expect("reads");
        apply_items(&ctx, &mut Applied::default(), items)
            .await
            .expect("applies");
        assert_eq!(hub.inbox().len(), 1);

        drain(&ctx).await.expect("drains");
        assert_eq!(queued(&ctx).len(), 1);
        assert!(hub.inbox().is_empty());

        hub.push_inbox(create_op("ship it"));
        drain(&ctx).await.expect("drains");
        assert_eq!(queued(&ctx).len(), 2);
    }

    fn message(id: &str, text: &str) -> HubEvent {
        let mut event = events::say(EventKind::Owner, "owner", text)
            .build("2026-12-30T04:00:00Z".parse().expect("test time"));
        event.id = id.to_owned();
        event
    }

    #[tokio::test]
    async fn without_chat_a_message_waits_for_the_end_of_the_rest() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        ctx.set_now("2026-12-30T04:00:00Z".parse().expect("test time"));
        let mut settings = ctx.settings();
        settings.rest.except.chat = false;
        settings.rest.manual = Some(RestOverride {
            mode: RestMode::Rest,
            until: "2026-12-30T05:00:00Z".parse().expect("test time"),
        });
        ctx.edit("settings", |store| {
            store.save_settings(&settings)?;
            Ok(((), Vec::new()))
        })
        .await
        .expect("saves");
        hub.push_inbox(InboxKind::Message(message("m1", "how is it going?")));
        drain(&ctx).await.expect("drains");
        assert!(hub.inbox().is_empty());
        let kept = held(&ctx.home.path(HELD));
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, "m1");
    }

    #[test]
    fn bare_answers() {
        let cases = [
            ("D-0001 B", Some(("D-0001", "B"))),
            (" P-0012: 1,3 ", Some(("P-0012", "1,3"))),
            ("D-M0002，都不要", Some(("D-M0002", "都不要"))),
            ("D-0001选第二个", Some(("D-0001", "选第二个"))),
            ("D-0001", Some(("D-0001", ""))),
            ("D-12 B", None),
            ("D-0001B", None),
            ("T-0001 go", None),
            ("what about D-0001?", None),
        ];
        for (text, expected) in cases {
            assert_eq!(bare_answer(text), expected, "{text}");
        }
    }
}
