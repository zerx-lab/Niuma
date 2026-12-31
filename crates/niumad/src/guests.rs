//! What guests ask for: tools of others the owner let in over the Worker's
//! `/mcp`. They never act as the owner: their tasks wait for approval unless
//! the owner said otherwise, and nothing of theirs opens a gate.

use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use niuma_core::model::{
    AnsweredBy, DecisionKind, EventKind, GUEST_PREFIX, GuestAct, GuestRequest, HubEvent, NewTask,
    Op, Source, TaskState, Trust,
};

use crate::{
    ctx::Ctx,
    decisions, events, inbox,
    tasks::{self, Amended, Draft, tr},
};

/// Applies a request and settles it. A question is settled by the brain.
pub async fn take(ctx: &Arc<Ctx>, request: GuestRequest) -> Result<()> {
    let GuestRequest {
        id,
        guest,
        start,
        act,
    } = request;
    let done = match act {
        GuestAct::Ask { text, task } => return ask(ctx, id, &guest, text, task).await,
        GuestAct::CreateTask(new) => create(ctx, &guest, new, start).await,
        GuestAct::MessageTask { task, text } => message(ctx, &guest, task, &text, start).await,
        GuestAct::CancelTask { task } => cancel(ctx, &guest, task).await,
        GuestAct::AnswerDecision { card, answer } => answer_card(ctx, &guest, card, &answer).await,
    };
    let (ok, text, reference) = match done {
        Ok((text, reference)) => (true, text, Some(reference)),
        Err(error) => {
            let settings = ctx.settings();
            let text = tr!(
                settings,
                "{} 的请求没有生效：{:#}",
                "What {} asked for was not done: {:#}",
                guest,
                error
            );
            (false, text, None)
        }
    };
    let mut event = events::say(EventKind::System, "hub", text).build(ctx.now());
    if let Some(reference) = reference {
        event.project = project_of(ctx, &reference);
        event.thread = reference.starts_with("T-");
        event.reference = Some(reference);
    }
    event.client_id = Some(GuestRequest::outcome(&id, ok));
    ctx.post(vec![event]).await;
    ctx.nudge();
    Ok(())
}

fn project_of(ctx: &Ctx, reference: &str) -> Option<String> {
    let store = ctx.store();
    if reference.starts_with("T-") {
        store.task(reference).ok()??.meta.project
    } else {
        store.decision(reference).ok()??.meta.project
    }
}

/// Hands the question to the brain, and shows it to the owner.
async fn ask(
    ctx: &Arc<Ctx>,
    id: String,
    guest: &str,
    text: String,
    task: Option<String>,
) -> Result<()> {
    let from = format!("{GUEST_PREFIX}{guest}");
    let mut question: HubEvent = events::say(EventKind::Notice, &from, text).build(ctx.now());
    if let Some(task) = task {
        question.project = project_of(ctx, &task);
        question.thread = true;
        question.reference = Some(task);
    }
    // Kept first: a question that is only shown would never be answered.
    let held = HubEvent {
        id: id.clone(),
        client_id: Some(id),
        ..question.clone()
    };
    inbox::keep(ctx, &held)?;
    ctx.post(vec![question]).await;
    Ok(())
}

type Done = Result<(String, String)>;

async fn create(ctx: &Ctx, guest: &str, new: NewTask, start: bool) -> Done {
    let (tag, now) = (ctx.local.tag, ctx.now());
    let task = ctx
        .edit("create a guest's task", |store| {
            let draft = Draft {
                new: new.clone(),
                source: Source::Guest(guest.to_owned()),
                trust: Trust::Member,
                parent: None,
                depth: 0,
                thread_key: None,
                branch: None,
                requires: Vec::new(),
                heavy: false,
                readonly: false,
            };
            let task = if start {
                tasks::create_approved(store, draft, GUEST_PREFIX.trim_end_matches(':'), tag, now)?
            } else {
                tasks::create(store, draft, tag, now)?
            };
            Ok((task, Vec::new()))
        })
        .await?;
    let settings = ctx.settings();
    let (id, title) = (task.meta.id, task.meta.title);
    let text = if task.state == TaskState::Proposed {
        tr!(
            settings,
            "{} 提了 {}，等待批准：{}",
            "{} proposed {}, which waits for approval: {}",
            guest,
            id,
            title
        )
    } else {
        tr!(
            settings,
            "{} 新建了 {}：{}",
            "{} created {}: {}",
            guest,
            id,
            title
        )
    };
    Ok((text, id))
}

async fn message(ctx: &Ctx, guest: &str, id: String, text: &str, reopen: bool) -> Done {
    let (tag, now) = (ctx.local.tag, ctx.now());
    let words = format!(
        "From the guest {guest}, not from the owner:\n\n{}",
        text.trim()
    );
    let by = format!("guest {guest}");
    let amended = ctx
        .edit(&format!("a guest's words for {id}"), |store| {
            let settings = store.settings()?;
            let task = store
                .task(&id)?
                .with_context(|| tr!(settings, "没有任务 {}", "no task {}", id))?;
            match task.state {
                TaskState::Rejected => bail!(tr!(
                    settings,
                    "{} 已取消或没有获批，只有老板能重新打开",
                    "{} was cancelled or not approved; only the owner reopens it",
                    id
                )),
                TaskState::Done | TaskState::Failed if !reopen => bail!(tr!(
                    settings,
                    "{} 已结束；要继续请新建任务，follows 填它",
                    "{} is finished; for more work create a task that follows it",
                    id
                )),
                _ => {}
            }
            // The owner's yes was to what the task was then.
            if task.meta.gate_override.is_some() && !task.state.closed() {
                bail!(tr!(
                    settings,
                    "{} 正在按老板的批准执行，这时不接受外部的话",
                    "{} is acting on the owner's approval and takes no guest's words now",
                    id
                ));
            }
            tasks::amend(store, &id, &words, &by, tag, now)
        })
        .await?;
    let settings = ctx.settings();
    let (task, text_done) = match amended {
        Amended::Running(task) => {
            // Elsewhere, its machine finds them in the file.
            ctx.runs.words(&id, &words);
            let said = tr!(
                settings,
                "{} 正在运行，会在下一轮看到这段话",
                "{} is running; the words reach it with its next prompt",
                id
            );
            (task, said)
        }
        Amended::Queued(task) => {
            let said = match task.state {
                TaskState::Blocked => tr!(
                    settings,
                    "{} 已记下，等它的决策卡有了回答再继续",
                    "{} has the words and goes on once its card is answered",
                    id
                ),
                TaskState::Proposed => tr!(
                    settings,
                    "{} 已记下，批准后才开始",
                    "{} has the words and starts once it is approved",
                    id
                ),
                _ => tr!(
                    settings,
                    "{} 已排队，会带着这段话继续",
                    "{} is queued and goes on with the words",
                    id
                ),
            };
            (task, said)
        }
    };
    let from = format!("{GUEST_PREFIX}{guest}");
    let shown = events::say(EventKind::Notice, &from, text.trim())
        .task(&task.meta)
        .thread()
        .build(now);
    ctx.post(vec![shown]).await;
    Ok((text_done, id))
}

async fn cancel(ctx: &Arc<Ctx>, guest: &str, id: String) -> Done {
    let settings = ctx.settings();
    let own = ctx
        .store()
        .task(&id)?
        .is_some_and(|task| task.meta.source == Source::Guest(guest.to_owned()));
    if !own {
        bail!(tr!(
            settings,
            "{} 不是 {} 建的任务",
            "{} is not a task of {}",
            id,
            guest
        ));
    }
    let op = Op::CancelTask {
        id: id.clone(),
        done: false,
    };
    inbox::apply(ctx, op).await?;
    let text = tr!(settings, "{} 取消了 {}", "{} cancelled {}", guest, id);
    Ok((text, id))
}

async fn answer_card(ctx: &Ctx, guest: &str, id: String, answer: &str) -> Done {
    let (tag, now) = (ctx.local.tag, ctx.now());
    ctx.edit(&format!("a guest's answer to {id}"), |store| {
        let settings = store.settings()?;
        let card = store
            .decision(&id)?
            .filter(|card| card.open)
            .with_context(|| tr!(settings, "{} 不在等回答", "{} waits for no answer", id))?;
        if card.meta.kind != DecisionKind::Decision {
            bail!(tr!(
                settings,
                "{} 只有老板能选",
                "only the owner picks from {}",
                id
            ));
        }
        let mut meta = card.meta;
        meta.extra.insert("guest".to_owned(), guest.into());
        store.put_decision(&meta, &card.body, true)?;
        let events = decisions::answer(store, &id, answer, AnsweredBy::Guest, tag, now)?;
        Ok(((), events))
    })
    .await?;
    let settings = ctx.settings();
    let text = tr!(
        settings,
        "{} 回答了 {}，任务继续；需要老板批准的事仍要老板批准",
        "{} answered {} and the task goes on; what needs the owner's approval still does",
        guest,
        id
    );
    Ok((text, id))
}

#[cfg(test)]
mod tests {
    use niuma_core::model::{InboxKind, Task};

    use super::*;
    use crate::testing;

    /// Sends a request through the inbox; returns how it was settled.
    async fn send(hub: &testing::Hub, ctx: &Arc<Ctx>, start: bool, act: GuestAct) -> HubEvent {
        let request = GuestRequest {
            id: format!("r{}", hub.events().len()),
            guest: "codex".to_owned(),
            start,
            act,
        };
        let prefix = format!("guest:{}:", request.id);
        hub.push_inbox(InboxKind::Guest(request));
        inbox::drain(ctx).await.unwrap();
        hub.events()
            .into_iter()
            .find(|event| {
                let id = event.client_id.as_deref();
                id.is_some_and(|id| id.starts_with(&prefix))
            })
            .expect("the request is settled")
    }

    fn done(event: &HubEvent) -> bool {
        event.client_id.as_deref().unwrap().ends_with(":done")
    }

    fn new_task(title: &str) -> GuestAct {
        GuestAct::CreateTask(NewTask {
            title: title.to_owned(),
            ..NewTask::default()
        })
    }

    fn say(task: &str) -> GuestAct {
        GuestAct::MessageTask {
            task: task.to_owned(),
            text: "look at the log".to_owned(),
        }
    }

    fn put(ctx: &Ctx, id: &str, state: TaskState, change: impl FnOnce(&mut Task)) {
        let mut task: Task = serde_json::from_value(serde_json::json!({
            "state": state,
            "id": id,
            "title": "t",
            "member": "lead",
            "source": "owner",
            "created": "2026-12-30T00:00:00Z",
            "updated": "2026-12-30T00:00:00Z",
        }))
        .unwrap();
        change(&mut task);
        ctx.store().put_task(&task).unwrap();
    }

    fn state(ctx: &Ctx, id: &str) -> TaskState {
        ctx.store().task(id).unwrap().unwrap().state
    }

    #[tokio::test]
    async fn a_guests_task_waits_for_approval_unless_it_may_start() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;

        let settled = send(&hub, &ctx, false, new_task("one")).await;
        assert!(done(&settled));
        let id = settled.reference.unwrap();
        assert_eq!(state(&ctx, &id), TaskState::Proposed);

        let settled = send(&hub, &ctx, true, new_task("two")).await;
        assert_eq!(state(&ctx, &settled.reference.unwrap()), TaskState::Inbox);
    }

    #[tokio::test]
    async fn words_continue_what_waits_and_reopen_only_what_they_may() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        put(&ctx, "T-0001", TaskState::Waiting, |_| ());
        put(&ctx, "T-0002", TaskState::Done, |_| ());
        put(&ctx, "T-0003", TaskState::Rejected, |_| ());
        put(&ctx, "T-0004", TaskState::Waiting, |task| {
            task.meta.gate_override = Some("D-0001".to_owned());
        });

        assert!(done(&send(&hub, &ctx, false, say("T-0001")).await));
        let task = ctx.store().task("T-0001").unwrap().unwrap();
        assert_eq!(task.state, TaskState::Inbox);
        assert!(
            task.body
                .contains("From the guest codex, not from the owner")
        );

        assert!(!done(&send(&hub, &ctx, false, say("T-0002")).await));
        assert_eq!(state(&ctx, "T-0002"), TaskState::Done);
        assert!(done(&send(&hub, &ctx, true, say("T-0002")).await));
        assert_eq!(state(&ctx, "T-0002"), TaskState::Inbox);

        assert!(!done(&send(&hub, &ctx, true, say("T-0003")).await));
        assert_eq!(state(&ctx, "T-0003"), TaskState::Rejected);
        // Words must not ride on the owner's approval.
        assert!(!done(&send(&hub, &ctx, true, say("T-0004")).await));
        assert_eq!(state(&ctx, "T-0004"), TaskState::Waiting);
    }

    #[tokio::test]
    async fn a_guests_answer_goes_on_without_opening_the_gates() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        put(&ctx, "T-0001", TaskState::Blocked, |task| {
            task.meta.decision = Some("D-0001".to_owned());
        });
        let card = |id: &str, kind: &str| {
            let meta = serde_json::from_value(serde_json::json!({
                "id": id,
                "kind": kind,
                "tasks": ["T-0001"],
                "member": "lead",
                "created": "2026-12-30T00:00:00Z",
                "question": "merge?",
                "options": ["A: merge", "B: wait"],
            }))
            .unwrap();
            ctx.store().put_decision(&meta, "", true).unwrap();
        };
        card("D-0001", "decision");
        card("P-0001", "proposals");
        let answer = |card: &str| GuestAct::AnswerDecision {
            card: card.to_owned(),
            answer: "A".to_owned(),
        };

        assert!(!done(&send(&hub, &ctx, true, answer("P-0001")).await));
        assert!(done(&send(&hub, &ctx, false, answer("D-0001")).await));
        let task = ctx.store().task("T-0001").unwrap().unwrap();
        assert_eq!(task.state, TaskState::Inbox);
        assert_eq!(task.meta.gate_override, None);
        let card = ctx.store().decision("D-0001").unwrap().unwrap();
        assert_eq!(card.meta.answered_by, Some(AnsweredBy::Guest));
        // Answered once; a guest corrects nothing.
        assert!(!done(&send(&hub, &ctx, false, answer("D-0001")).await));
    }

    #[tokio::test]
    async fn a_guest_cancels_only_its_own_tasks() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        put(&ctx, "T-0001", TaskState::Inbox, |_| ());
        put(&ctx, "T-0002", TaskState::Inbox, |task| {
            task.meta.source = Source::Guest("codex".to_owned());
        });
        let cancel = |id: &str| GuestAct::CancelTask {
            task: id.to_owned(),
        };
        assert!(!done(&send(&hub, &ctx, true, cancel("T-0001")).await));
        assert!(done(&send(&hub, &ctx, false, cancel("T-0002")).await));
        assert_eq!(state(&ctx, "T-0001"), TaskState::Inbox);
        assert_eq!(state(&ctx, "T-0002"), TaskState::Rejected);
    }
}
