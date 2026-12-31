//! Cards: decisions, menus of next work and batches of proposals, as
//! synchronous functions on the store. The caller posts the events they return.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use jiff::{SignedDuration, Timestamp};
use niuma_core::{
    Answered, AnsweredBy, DecisionKind, DecisionMeta, EventKind, HubEvent, Language, NewTask,
    Priority, Project, RunResult, Settings, Source, Task, TaskState, Trust, Verdict, autonomy,
    rest, schedule,
    store::{self, Decision, Store},
};

use crate::{
    events,
    tasks::{self, APPROVAL, Draft, stamp, tr},
};

/// The thread key of the idle task that asks what to do next: its question is a
/// menu.
pub const MENU_KEY: &str = "idle:menu";

/// Proposals are offered this long after the first one, or once there are
/// [`BATCH_COUNT`].
const BATCH_AFTER: SignedDuration = SignedDuration::from_mins(15);
const BATCH_COUNT: usize = 5;
const BATCH_SIZE: usize = 9;
/// How often an unanswered batch may change.
const REFRESH: SignedDuration = SignedDuration::from_hours(3);
/// How long what the owner skipped is not offered again.
const SKIPPED_FOR: SignedDuration = SignedDuration::from_hours(24);
/// On a proposed task: when the owner skipped the batch that held it.
const SKIPPED: &str = "skipped";
/// On a menu card: the task made for each picked number.
const CREATED: &str = "created_tasks";
/// What may stand between an option's label and its text.
const SEPARATORS: [char; 15] = [
    ':', '：', ',', '，', '.', '。', ')', '）', '、', ';', '；', '!', '！', '(', '（',
];

/// Asks the task's question on a card, refreshing the one it has open. The
/// events are empty while the judge has to read the card first.
pub fn open(
    store: &Store,
    task: &Task,
    result: &RunResult,
    tag: Option<char>,
    now: Timestamp,
) -> Result<(DecisionMeta, Vec<HubEvent>)> {
    let settings = store.settings()?;
    let menu = task.meta.thread_key.as_deref() == Some(MENU_KEY) && !result.options.is_empty();
    let options = if menu {
        numbered(&result.options)
    } else {
        lettered(&result.options, settings.owner.language)
    };
    let recommendation = result
        .recommendation
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| match choose(&options, text).0 {
            Some(index) => options[index].clone(),
            None => text.to_owned(),
        });
    let summary = result.summary.trim();
    let question = result
        .question
        .as_deref()
        .map(str::trim)
        .filter(|question| !question.is_empty())
        .or_else(|| summary.lines().next())
        .unwrap_or(&task.meta.title)
        .to_owned();

    let cards = store.decisions(true)?.0;
    let mut prior = cards.iter().find(|card| {
        card.meta.kind != DecisionKind::Proposals && card.meta.tasks.contains(&task.meta.id)
    });
    // A routine asks its standing question from a new task every round.
    if prior.is_none() && !menu && matches!(task.meta.source, Source::Routine(_)) {
        for card in &cards {
            if card.meta.kind == DecisionKind::Decision
                && card.meta.member == task.meta.member
                && question_key(&card.meta.question) == question_key(&question)
                && let Some(first) = card.meta.tasks.first()
                && store
                    .task(first)?
                    .is_some_and(|first| first.meta.source == task.meta.source)
            {
                prior = Some(card);
                break;
            }
        }
    }
    let unchanged =
        prior.is_some_and(|card| card.meta.question == question && card.meta.options == options);
    let was_held = prior.is_some_and(|card| card.meta.held);
    let mut asking = prior.map_or_else(Vec::new, |card| card.meta.tasks.clone());
    if !asking.contains(&task.meta.id) {
        asking.push(task.meta.id.clone());
    }
    let meta = DecisionMeta {
        id: match prior {
            Some(card) => card.meta.id.clone(),
            None => store.next_decision_id('D', tag)?,
        },
        kind: if menu {
            DecisionKind::Menu
        } else {
            DecisionKind::Decision
        },
        tasks: asking,
        project: task.meta.project.clone(),
        member: task.meta.member.clone(),
        created: prior.map_or(now, |card| card.meta.created),
        question,
        options,
        recommendation,
        attachments: result.attachments.clone(),
        // A menu is always the owner's call.
        held: menu || !settings.judge.enabled || was_held,
        shadow: prior
            .filter(|_| unchanged)
            .and_then(|card| card.meta.shadow.clone()),
        answer: None,
        answered_by: None,
        answered: None,
        agreed: None,
        extra: BTreeMap::new(),
    };
    let mut body = String::new();
    store::append_section(&mut body, "Context", summary);
    let list: String = meta
        .options
        .iter()
        .map(|option| format!("- {option}\n"))
        .collect();
    store::append_section(&mut body, "Options", &list);
    store.put_decision(&meta, &body, true)?;
    tasks::journal(
        store,
        &settings,
        now,
        &tr!(
            settings,
            "{} 问（{}）：{}",
            "{} asks ({}): {}",
            meta.id,
            task.meta.id,
            meta.question
        ),
    )?;

    let mut events = Vec::new();
    if menu {
        // An older menu no longer says what the team would offer now.
        for card in &cards {
            if card.meta.kind == DecisionKind::Menu && card.meta.id != meta.id {
                let why = tr!(settings, "有了新的清单", "a newer menu replaced it");
                events.extend(withdraw(store, &card.meta.id, &why, now)?);
            }
        }
    }
    if meta.held && !(was_held && unchanged) {
        events.push(card_event(&meta, now));
    }
    Ok((meta, events))
}

/// Records an answer and lets the tasks go on with it. The owner may answer a
/// closed card again, which corrects it.
pub fn answer(
    store: &Store,
    id: &str,
    answer: &str,
    by: AnsweredBy,
    tag: Option<char>,
    now: Timestamp,
) -> Result<Vec<HubEvent>> {
    let settings = store.settings()?;
    let Some(card) = store.decision(id)? else {
        bail!(tr!(settings, "没有决策卡 {}", "no card {}", id));
    };
    let correction = !card.open;
    if correction && by != AnsweredBy::Owner {
        return Ok(Vec::new());
    }
    let Decision {
        mut meta, mut body, ..
    } = card;
    let words = answer.trim();
    let reading = match meta.kind {
        DecisionKind::Decision => (!words.is_empty()).then(|| {
            let (choice, note) = choose(&meta.options, words);
            Reading {
                choice,
                picks: Vec::new(),
                note: note.to_owned(),
            }
        }),
        DecisionKind::Menu | DecisionKind::Proposals => {
            let count = if meta.kind == DecisionKind::Menu {
                meta.options.len()
            } else {
                meta.tasks.len()
            };
            autonomy::parse_picks(words, count).map(|picks| Reading {
                choice: None,
                picks,
                note: words
                    .split_once([':', '：'])
                    .map_or("", |(_, note)| note.trim())
                    .to_owned(),
            })
        }
    };
    let Some(reading) = reading else {
        let text = tr!(
            settings,
            "没看懂这个回复，{} 保持原样。回编号（比如 1,3）、all 或 none。",
            "I could not read that, so {} stays as it was. Reply with numbers (like 1,3), all or none.",
            meta.id
        );
        return Ok(vec![
            events::say(EventKind::Notice, &meta.member, text)
                .card(&meta)
                .project(meta.project.as_deref())
                .build(now),
        ]);
    };
    let stored = match reading.choice {
        Some(index) if reading.note.is_empty() => meta.options[index].clone(),
        Some(index) => format!("{} — {}", meta.options[index], reading.note),
        None => words.to_owned(),
    };
    let prior_by = meta.answered_by;
    let prior = meta.answer.replace(stored.clone());
    meta.answered_by = Some(by);
    meta.answered = Some(now);
    meta.agreed = (by == AnsweredBy::Owner)
        .then(|| shadow_agrees(&meta, &reading, words))
        .flatten();
    let by_word = match by {
        AnsweredBy::Owner => "owner",
        AnsweredBy::Judge => "judge",
        AnsweredBy::Guest => "guest",
        AnsweredBy::System => "system",
    };
    let heading = if correction {
        format!("Correction ({by_word})")
    } else {
        format!("Answer ({by_word})")
    };
    store::append_section(&mut body, &heading, words);

    let said = match meta.kind {
        DecisionKind::Decision => {
            let chosen = reading.choice.map(|index| meta.options[index].as_str());
            // The approvable gates open only on the owner's yes.
            let unlock = by == AnsweredBy::Owner
                && !refuses(chosen.map_or(words, text_of))
                && !refuses(&reading.note);
            let title = if correction {
                "Correction to"
            } else {
                "Decision"
            };
            let heading = format!(
                "{title} {} · {by_word} · {}",
                meta.id,
                stamp(&settings, now)
            );
            let mut text = format!("Q: {}\nA: **{stored}**", meta.question);
            if let Some(chosen) = chosen {
                text.push_str("\n\nChosen option (act on this text, not on the letter):\n> ");
                text.push_str(chosen);
            }
            if correction {
                text.push_str("\n\nThis overrides the earlier answer.");
            }
            if by == AnsweredBy::Guest {
                text.push_str(
                    "\n\nA guest answered, not the owner: what needs the owner's approval \
                     still does.",
                );
            }
            text.push_str("\n\nContinue the task accordingly.");
            resume(store, &meta, &heading, &text, unlock, correction, now)?;
            if by == AnsweredBy::Owner {
                let judged = prior.filter(|_| prior_by == Some(AnsweredBy::Judge));
                learn(store, &settings, &meta, reading.choice, judged, now)?;
            }
            if correction {
                tr!(
                    settings,
                    "已更正 {}：{}",
                    "Corrected {}: {}",
                    meta.id,
                    stored
                )
            } else if by == AnsweredBy::Judge {
                tr!(
                    settings,
                    "按先例替你回答了 {}：{}",
                    "Answered {} from your precedents: {}",
                    meta.id,
                    stored
                )
            } else {
                tr!(
                    settings,
                    "已回答 {}：{}",
                    "Answered {}: {}",
                    meta.id,
                    stored
                )
            }
        }
        DecisionKind::Proposals => {
            let approved = apply_picks(store, &meta, &reading, now)?;
            if approved.is_empty() {
                tr!(settings, "{}：这批不做", "{}: none of these", meta.id)
            } else {
                let list = approved.join(", ");
                tr!(settings, "{}：通过 {}", "{}: approved {}", meta.id, list)
            }
        }
        DecisionKind::Menu => {
            let made = pick_menu(store, &mut meta, &reading, tag, now)?;
            if made.is_empty() {
                tr!(settings, "{}：这次都不做", "{}: nothing this time", meta.id)
            } else {
                let list = made.join(", ");
                tr!(settings, "{}：开始做 {}", "{}: starting {}", meta.id, list)
            }
        }
    };
    store.put_decision(&meta, &body, false)?;
    tasks::journal(store, &settings, now, &said)?;
    let reason = match (by, meta.shadow.take()) {
        (AnsweredBy::Judge, Some(verdict)) => verdict.reason,
        _ => String::new(),
    };
    let mut line = system_line(&meta, said, now);
    line.answered = Some(Answered {
        by,
        answer: stored,
        reason,
    });
    Ok(vec![line])
}

/// The owner skips a card: no choice and no rejection.
pub fn ignore(store: &Store, id: &str, now: Timestamp) -> Result<Vec<HubEvent>> {
    let Some(card) = open_card(store, id)? else {
        return Ok(Vec::new());
    };
    let settings = store.settings()?;
    let meta = dismiss(store, card, "ignored", now)?;
    for id in &meta.tasks {
        let Some(mut task) = store.task(id)? else {
            continue;
        };
        match (meta.kind, task.state) {
            (DecisionKind::Decision, TaskState::Blocked) => {
                tasks::requeue(&mut task);
                tasks::reset_counts(&mut task);
                let heading = format!("Decision {} · skipped · {}", meta.id, stamp(&settings, now));
                let text = format!(
                    "Q: {}\nThe owner skipped this card without choosing. That is not a rejection: \
                     decide yourself and do not ask it again. Leave undone what needs their approval.",
                    meta.question
                );
                store::append_section(&mut task.body, &heading, &text);
            }
            (DecisionKind::Menu, TaskState::Blocked) => {
                tasks::close(&mut task, TaskState::Done, now);
            }
            (DecisionKind::Proposals, TaskState::Proposed) => {
                task.meta
                    .extra
                    .insert(SKIPPED.to_owned(), now.to_string().into());
            }
            _ => continue,
        }
        task.meta.updated = now;
        store.put_task(&task)?;
    }
    let text = tr!(settings, "已忽略 {}", "Skipped {}", meta.id);
    Ok(vec![system_line(&meta, text, now)])
}

/// Takes back a card nobody has to answer any more. It approves nothing.
pub fn withdraw(store: &Store, id: &str, why: &str, now: Timestamp) -> Result<Vec<HubEvent>> {
    let Some(card) = open_card(store, id)? else {
        return Ok(Vec::new());
    };
    let settings = store.settings()?;
    let meta = dismiss(store, card, &format!("withdrawn: {why}"), now)?;
    for id in &meta.tasks {
        let Some(mut task) = store.task(id)? else {
            continue;
        };
        if task.state != TaskState::Blocked {
            continue;
        }
        if meta.kind == DecisionKind::Menu {
            tasks::close(&mut task, TaskState::Rejected, now);
        } else {
            tasks::requeue(&mut task);
            task.meta.gate_override = None;
            let heading = format!("Decision {} withdrawn · {}", meta.id, stamp(&settings, now));
            let text = format!(
                "Q: {}\nWithdrawn before the owner answered: {why}\nThis approves nothing. Check how \
                 things stand, and finish if nothing is left to do.",
                meta.question
            );
            store::append_section(&mut task.body, &heading, &text);
        }
        task.meta.updated = now;
        store.put_task(&task)?;
    }
    let text = tr!(settings, "{} 已撤回：{}", "Withdrew {}: {}", meta.id, why);
    let mut event = system_line(&meta, text, now);
    event.withdrawn = Some(why.to_owned());
    Ok(vec![event])
}

/// Shows a card to the owner, with what the judge would have answered. A card
/// already shown only records the judge's answer.
pub fn hold(
    store: &Store,
    id: &str,
    shadow: Option<Verdict>,
    now: Timestamp,
) -> Result<Vec<HubEvent>> {
    let Some(mut card) = open_card(store, id)? else {
        return Ok(Vec::new());
    };
    if card.meta.held && shadow.is_none() {
        return Ok(Vec::new());
    }
    let shown = card.meta.held;
    card.meta.held = true;
    if shadow.is_some() {
        card.meta.shadow = shadow;
    }
    store.put_decision(&card.meta, &card.body, true)?;
    Ok(if shown {
        Vec::new()
    } else {
        vec![card_event(&card.meta, now)]
    })
}

/// Offers the proposed tasks for approval, one card per project and at most
/// nine items on it. Projects at rest are left for later.
pub fn propose_batch(store: &Store, tag: Option<char>, now: Timestamp) -> Result<Vec<HubEvent>> {
    let proposed = store.tasks(TaskState::Proposed)?.0;
    let mut cards = store.decisions(true)?.0;
    cards.retain(|card| card.meta.kind == DecisionKind::Proposals);
    let mut events = Vec::new();
    if proposed.is_empty() && cards.is_empty() {
        return Ok(events);
    }
    let settings = store.settings()?;
    let projects = store.projects()?.0;
    let mut live = Vec::new();
    for card in cards {
        if proposed
            .iter()
            .any(|task| card.meta.tasks.contains(&task.meta.id))
        {
            live.push(card);
        } else {
            let why = tr!(settings, "没有要确认的了", "nothing is left to approve");
            events.extend(withdraw(store, &card.meta.id, &why, now)?);
        }
    }

    let mut groups: BTreeMap<Option<String>, Vec<Task>> = BTreeMap::new();
    for task in proposed {
        let skipped = task
            .meta
            .extra
            .get(SKIPPED)
            .and_then(|value| value.as_str())
            .and_then(|text| text.parse::<Timestamp>().ok())
            .is_some_and(|at| now.duration_since(at) < SKIPPED_FOR);
        if !skipped {
            groups
                .entry(task.meta.project.clone())
                .or_default()
                .push(task);
        }
    }
    for (slug, mut group) in groups {
        let project = projects
            .iter()
            .find(|project| Some(&project.slug) == slug.as_ref());
        if rest::state(&settings, project, now).resting {
            continue;
        }
        group.sort_by(schedule::candidate_order);
        let items = &group[..group.len().min(BATCH_SIZE)];
        let id = match live.iter().find(|card| card.meta.project == slug) {
            Some(card) => {
                let listed = &card.meta.tasks;
                let stale = listed
                    .iter()
                    .any(|id| group.iter().all(|task| task.meta.id != *id));
                let arrived = group.iter().any(|task| {
                    !listed.contains(&task.meta.id)
                        && (listed.len() < BATCH_SIZE || task.meta.created > card.meta.created)
                });
                if !(stale || arrived)
                    || now.duration_since(card.meta.created) < REFRESH
                    || items.iter().map(|task| &task.meta.id).eq(listed)
                {
                    continue;
                }
                card.meta.id.clone()
            }
            None => {
                let due = group.len() >= BATCH_COUNT
                    || group
                        .iter()
                        .any(|task| now.duration_since(task.meta.created) >= BATCH_AFTER);
                if !due {
                    continue;
                }
                store.next_decision_id('P', tag)?
            }
        };
        events.push(put_batch(store, &settings, id, slug, items, now)?);
    }
    Ok(events)
}

fn put_batch(
    store: &Store,
    settings: &Settings,
    id: String,
    project: Option<String>,
    items: &[Task],
    now: Timestamp,
) -> Result<HubEvent> {
    let mut options = Vec::with_capacity(items.len());
    let mut context = String::new();
    let mut list = String::new();
    for (index, task) in items.iter().enumerate() {
        let meta = &task.meta;
        let number = index + 1;
        let option = tr!(
            settings,
            "{}: {}（{}）",
            "{}: {} ({})",
            number,
            meta.title,
            meta.member
        );
        context.push_str(&format!(
            "- {number}: {} · {} · {}\n",
            meta.id, meta.source, meta.title
        ));
        list.push_str("- ");
        list.push_str(&option);
        list.push('\n');
        options.push(option);
    }
    let meta = DecisionMeta {
        id,
        kind: DecisionKind::Proposals,
        tasks: items.iter().map(|task| task.meta.id.clone()).collect(),
        project,
        member: "lead".to_owned(),
        created: now,
        question: tr!(
            settings,
            "这几件事要做哪些？",
            "Which of these should go ahead?"
        ),
        options,
        recommendation: None,
        attachments: Vec::new(),
        held: true,
        shadow: None,
        answer: None,
        answered_by: None,
        answered: None,
        agreed: None,
        extra: BTreeMap::new(),
    };
    let mut body = String::new();
    store::append_section(&mut body, "Context", &context);
    store::append_section(&mut body, "Options", &list);
    store.put_decision(&meta, &body, true)?;
    for task in items {
        if task.meta.decision.as_deref() != Some(&meta.id) {
            let mut task = task.clone();
            task.meta.decision = Some(meta.id.clone());
            store.put_task(&task)?;
        }
    }
    Ok(card_event(&meta, now))
}

/// The last `limit` answers of the owner and the judge, oldest first, for a
/// prompt.
pub fn precedents(store: &Store, limit: usize) -> String {
    let Ok((mut cards, _)) = store.decisions(false) else {
        return String::new();
    };
    // Picks of a menu or a batch mean nothing without their lists.
    cards.retain(|card| {
        card.meta.kind == DecisionKind::Decision
            && matches!(
                card.meta.answered_by,
                Some(AnsweredBy::Owner | AnsweredBy::Judge)
            )
    });
    cards.sort_by_key(|card| card.meta.answered);
    let mut text = String::new();
    for card in &cards[cards.len().saturating_sub(limit)..] {
        let meta = &card.meta;
        let by = if meta.answered_by == Some(AnsweredBy::Judge) {
            "judge"
        } else {
            "owner"
        };
        text.push_str(&format!(
            "- {} [{}] Q: {}\n  → **{}** (by {by})\n",
            meta.id,
            meta.member,
            one_line(&meta.question),
            one_line(meta.answer.as_deref().unwrap_or_default()),
        ));
    }
    text
}

/// The open question card a task waits on.
pub(crate) fn open_card_of(store: &Store, task: &str) -> Result<Option<Decision>> {
    Ok(store.decisions(true)?.0.into_iter().find(|card| {
        card.meta.kind != DecisionKind::Proposals && card.meta.tasks.iter().any(|id| id == task)
    }))
}

/// Takes closed tasks off the open cards, and the cards nothing is left on.
pub(crate) fn drop_tasks(
    store: &Store,
    closed: &[String],
    why: &str,
    now: Timestamp,
) -> Result<Vec<HubEvent>> {
    let mut events = Vec::new();
    if closed.is_empty() {
        return Ok(events);
    }
    for mut card in store.decisions(true)?.0 {
        if !card.meta.tasks.iter().any(|id| closed.contains(id)) {
            continue;
        }
        if card.meta.kind == DecisionKind::Proposals {
            // Its items keep their numbers, so it goes only as a whole.
            let mut waiting = false;
            for id in &card.meta.tasks {
                waiting |= store
                    .task(id)?
                    .is_some_and(|task| task.state == TaskState::Proposed);
            }
            if waiting {
                continue;
            }
        } else if card.meta.tasks.iter().any(|id| !closed.contains(id)) {
            card.meta.tasks.retain(|id| !closed.contains(id));
            store.put_decision(&card.meta, &card.body, true)?;
            continue;
        }
        events.extend(withdraw(store, &card.meta.id, why, now)?);
    }
    Ok(events)
}

/// Moves the open cards of moved tasks along.
pub(crate) fn move_cards(store: &Store, moved: &[String], project: Option<&str>) -> Result<()> {
    for mut card in store.decisions(true)?.0 {
        if card.meta.kind != DecisionKind::Proposals
            && !card.meta.tasks.is_empty()
            && card.meta.tasks.iter().all(|id| moved.contains(id))
        {
            card.meta.project = project.map(str::to_owned);
            store.put_decision(&card.meta, &card.body, true)?;
        }
    }
    Ok(())
}

/// What an answer says: the option it names, or the numbers it picks, and the
/// words besides.
struct Reading {
    choice: Option<usize>,
    picks: Vec<usize>,
    note: String,
}

fn open_card(store: &Store, id: &str) -> Result<Option<Decision>> {
    Ok(store.decision(id)?.filter(|card| card.open))
}

/// Closes a card without an answer to its question.
fn dismiss(store: &Store, card: Decision, why: &str, now: Timestamp) -> Result<DecisionMeta> {
    let Decision {
        mut meta, mut body, ..
    } = card;
    meta.answer = Some(why.to_owned());
    meta.answered_by = Some(AnsweredBy::System);
    meta.answered = Some(now);
    store::append_section(&mut body, "Closed", why);
    store.put_decision(&meta, &body, false)?;
    Ok(meta)
}

/// Sends the tasks of a question back to the queue with the answer, or, on a
/// correction, tells those that have moved on.
fn resume(
    store: &Store,
    card: &DecisionMeta,
    heading: &str,
    text: &str,
    unlock: bool,
    correction: bool,
    now: Timestamp,
) -> Result<()> {
    for id in &card.tasks {
        let Some(mut task) = store.task(id)? else {
            continue;
        };
        let asked_this = task.meta.decision.as_deref() == Some(card.id.as_str());
        let requeue = match task.state {
            TaskState::Blocked => !correction || asked_this,
            TaskState::Inbox | TaskState::Waiting | TaskState::Done | TaskState::Failed => {
                correction
            }
            TaskState::Active | TaskState::Proposed | TaskState::Rejected => false,
        };
        let tell = correction
            && matches!(
                task.state,
                TaskState::Active | TaskState::Blocked | TaskState::Proposed
            );
        if !requeue && !tell {
            continue;
        }
        store::append_section(&mut task.body, heading, text);
        task.meta.updated = now;
        if requeue {
            tasks::requeue(&mut task);
            tasks::reset_counts(&mut task);
            task.meta.priority = task.meta.priority.min(Priority::High);
            task.meta.decision = Some(card.id.clone());
            task.meta.gate_override = unlock.then(|| card.id.clone());
        } else if task.state == TaskState::Active {
            task.meta.gate_override = unlock.then(|| card.id.clone());
            tasks::mark_unread(&mut task);
        }
        store.put_task(&task)?;
    }
    Ok(())
}

/// Approves the picked proposals and rejects the rest; again on a correction,
/// for those not started yet. Returns the newly approved.
fn apply_picks(
    store: &Store,
    card: &DecisionMeta,
    reading: &Reading,
    now: Timestamp,
) -> Result<Vec<String>> {
    let rejected = format!("rejected:{}", card.id);
    let mut approved = Vec::new();
    for (index, id) in card.tasks.iter().enumerate() {
        let Some(mut task) = store.task(id)? else {
            continue;
        };
        let mark = task.meta.extra.get(APPROVAL).and_then(|mark| mark.as_str());
        if reading.picks.contains(&(index + 1)) {
            let revived = task.state == TaskState::Proposed
                || (task.state == TaskState::Rejected && mark == Some(rejected.as_str()));
            if revived {
                tasks::requeue(&mut task);
                task.meta
                    .extra
                    .insert(APPROVAL.to_owned(), card.id.clone().into());
                approved.push(id.clone());
            }
            let noted = !reading.note.is_empty() && !task.state.closed();
            if noted {
                let heading = format!("Owner note ({})", card.id);
                store::append_section(&mut task.body, &heading, &reading.note);
                if task.state == TaskState::Active {
                    tasks::mark_unread(&mut task);
                }
            }
            if !revived && !noted {
                continue;
            }
        } else {
            if task.state != TaskState::Proposed && !unstarted(&task, &card.id) {
                continue;
            }
            tasks::close(&mut task, TaskState::Rejected, now);
            task.meta
                .extra
                .insert(APPROVAL.to_owned(), rejected.clone().into());
        }
        task.meta.updated = now;
        store.put_task(&task)?;
    }
    Ok(approved)
}

/// Whether the card queued the task and no run has touched it.
fn unstarted(task: &Task, card: &str) -> bool {
    task.state == TaskState::Inbox
        && task.meta.session.is_none()
        && task.meta.attempt == 0
        && task.meta.extra.get(APPROVAL).and_then(|mark| mark.as_str()) == Some(card)
}

/// The project a menu item names in front, as `[slug] what to do`, and the
/// rest of it.
fn named_project<'a>(text: &'a str, projects: &[Project]) -> Option<(String, &'a str)> {
    let (slug, rest) = text.trim_start().strip_prefix('[')?.split_once(']')?;
    let rest = rest.trim_start();
    (!rest.is_empty() && projects.iter().any(|p| p.slug == slug)).then(|| (slug.to_owned(), rest))
}

/// Makes one task per picked item and finishes the task that asked. Returns the
/// tasks the picks stand for.
fn pick_menu(
    store: &Store,
    card: &mut DecisionMeta,
    reading: &Reading,
    tag: Option<char>,
    now: Timestamp,
) -> Result<Vec<String>> {
    let mut made: BTreeMap<usize, String> = card
        .extra
        .get(CREATED)
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default();
    let rejected = format!("rejected:{}", card.id);
    let open = tasks::open_tasks(store)?;
    let projects = store.projects()?.0;
    let mut picked = Vec::new();
    for (index, option) in card.options.iter().enumerate() {
        let number = index + 1;
        let existing = match made.get(&number) {
            Some(id) => store.task(id)?,
            None => None,
        };
        if !reading.picks.contains(&number) {
            if let Some(mut task) = existing
                && unstarted(&task, &card.id)
            {
                tasks::close(&mut task, TaskState::Rejected, now);
                task.meta
                    .extra
                    .insert(APPROVAL.to_owned(), rejected.clone().into());
                store.put_task(&task)?;
            }
            continue;
        }
        let id = if let Some(mut task) = existing {
            let mark = task.meta.extra.get(APPROVAL).and_then(|mark| mark.as_str());
            if task.state == TaskState::Rejected && mark == Some(rejected.as_str()) {
                tasks::requeue(&mut task);
                task.meta.updated = now;
                task.meta
                    .extra
                    .insert(APPROVAL.to_owned(), card.id.clone().into());
                store.put_task(&task)?;
            }
            task.meta.id
        } else {
            let text = text_of(option);
            let (project, text) = match named_project(text, &projects) {
                Some((slug, rest)) => (Some(slug), rest),
                None => (card.project.clone(), text),
            };
            let title = tasks::title_of(text, "");
            let twin = open.iter().find(|task| {
                task.meta.title == title
                    && task.meta.project == project
                    && !card.tasks.contains(&task.meta.id)
            });
            if let Some(twin) = twin {
                twin.meta.id.clone()
            } else {
                let mut details = format!("{text}\n\nPicked by the owner from {}.", card.id);
                if !reading.note.is_empty() {
                    details.push_str("\nOwner's note: ");
                    details.push_str(&reading.note);
                }
                let draft = Draft {
                    new: NewTask {
                        title,
                        details,
                        project,
                        follows: card.tasks.first().cloned(),
                        ..NewTask::default()
                    },
                    source: Source::Idle,
                    trust: Trust::Owner,
                    parent: None,
                    depth: 0,
                    thread_key: None,
                    branch: None,
                    requires: Vec::new(),
                    heavy: false,
                    readonly: false,
                };
                let mut task = tasks::create(store, draft, tag, now)?;
                task.meta
                    .extra
                    .insert(APPROVAL.to_owned(), card.id.clone().into());
                store.put_task(&task)?;
                task.meta.id
            }
        };
        made.insert(number, id.clone());
        picked.push(id);
    }
    card.extra
        .insert(CREATED.to_owned(), serde_json::to_value(&made)?);
    for id in &card.tasks {
        if let Some(mut task) = store.task(id)?
            && task.state == TaskState::Blocked
        {
            tasks::close(&mut task, TaskState::Done, now);
            store.put_task(&task)?;
        }
    }
    Ok(picked)
}

/// Whether the judge's shadow answer was the owner's.
fn shadow_agrees(card: &DecisionMeta, reading: &Reading, words: &str) -> Option<bool> {
    let guess = card.shadow.as_ref()?.answer.trim();
    if guess.is_empty() {
        return None;
    }
    Some(match card.kind {
        DecisionKind::Decision => match (choose(&card.options, guess).0, reading.choice) {
            (Some(guess), Some(answer)) => guess == answer,
            (None, None) => guess.eq_ignore_ascii_case(words),
            _ => false,
        },
        DecisionKind::Menu => {
            autonomy::parse_picks(guess, card.options.len()).as_ref() == Some(&reading.picks)
        }
        DecisionKind::Proposals => {
            autonomy::parse_picks(guess, card.tasks.len()).as_ref() == Some(&reading.picks)
        }
    })
}

/// Keeps what the owner's answer teaches: a correction of the judge, or a
/// choice against the recommendation.
fn learn(
    store: &Store,
    settings: &Settings,
    card: &DecisionMeta,
    choice: Option<usize>,
    judged: Option<String>,
    now: Timestamp,
) -> Result<()> {
    // Later prompts trust these files; a stranger's question stays out of them.
    for id in &card.tasks {
        if store
            .task(id)?
            .is_some_and(|task| task.meta.trust == Trust::Public)
        {
            return Ok(());
        }
    }
    let when = stamp(settings, now);
    let answer = card.answer.as_deref().unwrap_or_default();
    if let Some(judged) = judged {
        store.append_line(
            "memory/judge-feedback.md",
            &format!(
                "- {when} {}: Q「{}」judge said「{judged}」, owner chose「{answer}」",
                card.id, card.question
            ),
        )?;
    }
    if let Some(recommended) = &card.recommendation
        && choose(&card.options, recommended)
            .0
            .is_some_and(|index| choice != Some(index))
    {
        store.append_line(
            "memory/lessons.md",
            &format!(
                "- {when} {} [{}]: Q「{}」recommended「{recommended}」, owner chose「{answer}」",
                card.id, card.member, card.question
            ),
        )?;
    }
    Ok(())
}

fn card_event(card: &DecisionMeta, now: Timestamp) -> HubEvent {
    let kind = match card.kind {
        DecisionKind::Decision => EventKind::Decision,
        DecisionKind::Menu => EventKind::Menu,
        DecisionKind::Proposals => EventKind::Proposals,
    };
    let mut event = events::say(kind, &card.member, card.question.as_str())
        .card(card)
        .project(card.project.as_deref())
        .build(now);
    // A recommendation in the agent's own words marks no option.
    event
        .recommendation
        .take_if(|recommended| !card.options.contains(recommended));
    event
}

/// A quiet line about a card.
fn system_line(card: &DecisionMeta, text: String, now: Timestamp) -> HubEvent {
    events::say(EventKind::System, "hub", text)
        .card(card)
        .project(card.project.as_deref())
        .build(now)
}

/// An option's label (`A`, `2`) and the text after it.
fn split_label(text: &str) -> Option<(&str, &str)> {
    let first = text.chars().next()?;
    let end = if first.is_ascii_alphabetic() {
        1
    } else if first.is_ascii_digit() {
        text.find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len())
    } else {
        return None;
    };
    let (label, rest) = text.split_at(end);
    if rest.is_empty() {
        return Some((label, rest));
    }
    if !rest.trim_start_matches(' ').starts_with([':', '：']) && !rest.starts_with(SEPARATORS) {
        return None;
    }
    // A bracket belongs to the text.
    let rest = rest.trim_start_matches(|c: char| {
        c.is_whitespace() || (SEPARATORS.contains(&c) && !matches!(c, '(' | '（'))
    });
    Some((label, rest.trim_end()))
}

fn text_of(option: &str) -> &str {
    match split_label(option) {
        Some((_, text)) if !text.is_empty() => text,
        _ => option,
    }
}

/// The options with letters, keeping the labels they have when all have one.
fn lettered(options: &[String], language: Language) -> Vec<String> {
    let options: Vec<&str> = options
        .iter()
        .map(|option| option.trim())
        .filter(|option| !option.is_empty())
        .collect();
    if options.is_empty() {
        let defaults = match language {
            Language::Zh => ["A: 同意", "B: 不同意"],
            Language::En => ["A: approve", "B: reject"],
        };
        return defaults.map(str::to_owned).to_vec();
    }
    let mut labels = BTreeSet::new();
    if options.iter().all(|option| {
        split_label(option)
            .is_some_and(|(label, text)| !text.is_empty() && labels.insert(label.to_uppercase()))
    }) {
        return options.into_iter().map(str::to_owned).collect();
    }
    options
        .into_iter()
        .zip('A'..='Z')
        .map(|(option, letter)| format!("{letter}: {}", text_of(option)))
        .collect()
}

fn numbered(options: &[String]) -> Vec<String> {
    options
        .iter()
        .map(|option| option.trim())
        .filter(|option| !option.is_empty())
        .enumerate()
        .map(|(index, option)| format!("{}: {}", index + 1, text_of(option)))
        .collect()
}

/// The option an answer names, by label (`B`, `b`, `B: …`) or by its text, and
/// what the answer says besides.
fn choose<'a>(options: &[String], answer: &'a str) -> (Option<usize>, &'a str) {
    let answer = answer
        .trim()
        .trim_end_matches(['吧', '。', '.', '!', '！'])
        .trim_end();
    let named = options.iter().position(|option| {
        answer.eq_ignore_ascii_case(option) || answer.eq_ignore_ascii_case(text_of(option))
    });
    if named.is_some() {
        return (named, "");
    }
    if let Some((label, rest)) = split_label(answer)
        && let Some(index) = options.iter().position(|option| {
            split_label(option).is_some_and(|(own, _)| own.eq_ignore_ascii_case(label))
        })
    {
        let repeated = rest.eq_ignore_ascii_case(text_of(&options[index]));
        return (Some(index), if repeated { "" } else { rest });
    }
    (None, "")
}

/// Whether the words start as a no. A wrong yes would open the gates; a wrong
/// no only leaves them closed for the agent to ask again.
fn refuses(text: &str) -> bool {
    const CHINESE: [&str; 14] = [
        "不", "别", "先别", "先不", "先等", "等", "拒", "否", "算了", "取消", "驳回", "放弃", "停",
        "暂",
    ];
    const ENGLISH: [&str; 17] = [
        "no", "nope", "not", "don't", "dont", "do not", "reject", "rejected", "deny", "decline",
        "cancel", "stop", "hold", "wait", "skip", "never", "abort",
    ];
    let text = text
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '(' | '（'))
        .to_lowercase();
    CHINESE.iter().any(|word| text.starts_with(word))
        || ENGLISH.iter().any(|word| {
            text.strip_prefix(word)
                .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric()))
        })
}

/// The question without what varies between two askings of it.
fn question_key(question: &str) -> String {
    let mut key: String = question.chars().filter(|c| !c.is_whitespace()).collect();
    let kept = key
        .trim_end_matches(['?', '？', '!', '！', '。', '.'])
        .len();
    key.truncate(kept);
    key
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use niuma_core::{Ruling, RunStatus};

    use super::*;
    use crate::tasks::{
        Outcome,
        tests::{Fixture, at, draft, result},
    };

    /// A task blocked on a question, and its card's id.
    fn blocked(fx: &Fixture, options: &[&str], recommendation: &str) -> (String, String) {
        let task = fx.create("release", Source::Owner, at(0)).meta.id;
        let mut outcome = result(RunStatus::NeedsDecision, "two ways");
        outcome.question = Some("Publish now?".to_owned());
        outcome.options = options.iter().map(|option| option.to_string()).collect();
        outcome.recommendation = Some(recommendation.to_owned());
        fx.run(&task, Outcome::Result(outcome), at(1));
        let card = fx.task(&task).meta.decision.expect("a card");
        (task, card)
    }

    fn card(fx: &Fixture, id: &str) -> Decision {
        fx.store.decision(id).expect("reads").expect("exists")
    }

    fn reply(fx: &Fixture, id: &str, text: &str, minutes: i64) -> Vec<HubEvent> {
        answer(&fx.store, id, text, AnsweredBy::Owner, None, at(minutes)).expect("answers")
    }

    #[test]
    fn options_get_letters_and_answers_are_normalized() {
        let fx = Fixture::new();
        let (_, id) = blocked(&fx, &["publish", "keep the draft"], "publish");
        let meta = card(&fx, &id).meta;
        assert_eq!(meta.options, ["A: publish", "B: keep the draft"]);
        assert_eq!(meta.recommendation.as_deref(), Some("A: publish"));
        for (text, choice, note) in [
            ("B", Some(1), ""),
            ("b", Some(1), ""),
            ("b吧", Some(1), ""),
            ("B: after the tag", Some(1), "after the tag"),
            ("B：keep the draft", Some(1), ""),
            ("Keep the draft", Some(1), ""),
            ("a small fix first", None, ""),
        ] {
            assert_eq!(choose(&meta.options, text), (choice, note), "{text}");
        }
    }

    #[test]
    fn an_answer_requeues_and_only_a_yes_opens_the_gates() {
        let fx = Fixture::new();
        let (task, id) = blocked(&fx, &["publish", "不发布"], "A");
        hold(
            &fx.store,
            &id,
            Some(Verdict {
                ruling: Ruling::Hold,
                answer: "A".to_owned(),
                reason: String::new(),
                cite: String::new(),
            }),
            at(2),
        )
        .expect("holds");
        reply(&fx, &id, "a", 3);
        let meta = card(&fx, &id).meta;
        assert_eq!(meta.answer.as_deref(), Some("A: publish"));
        assert_eq!(meta.answered_by, Some(AnsweredBy::Owner));
        assert_eq!(meta.agreed, Some(true));
        let found = fx.task(&task);
        assert_eq!(found.state, TaskState::Inbox);
        assert_eq!(found.meta.priority, Priority::High);
        assert_eq!(found.meta.gate_override.as_deref(), Some(id.as_str()));
        assert!(found.body.contains("A: **A: publish**"));
        assert!(precedents(&fx.store, 10).contains("Publish now?"));

        let (task, id) = blocked(&fx, &["publish", "不发布"], "A");
        reply(&fx, &id, "B", 4);
        assert_eq!(fx.task(&task).meta.gate_override, None);
        let lessons = fx.store.read("memory/lessons.md").expect("reads");
        assert!(lessons.expect("a lesson").contains("B: 不发布"));

        let (task, id) = blocked(&fx, &["publish", "wait"], "A");
        answer(&fx.store, &id, "A", AnsweredBy::Judge, None, at(5)).expect("answers");
        assert_eq!(fx.task(&task).state, TaskState::Inbox);
        assert_eq!(fx.task(&task).meta.gate_override, None);
    }

    #[test]
    fn answering_again_corrects_and_tells_the_task() {
        let fx = Fixture::new();
        let (task, id) = blocked(&fx, &["publish", "do not publish"], "A");
        answer(&fx.store, &id, "A", AnsweredBy::Judge, None, at(2)).expect("answers");
        // Only the owner corrects.
        let again = answer(&fx.store, &id, "B", AnsweredBy::Judge, None, at(3));
        assert!(again.expect("answers").is_empty());
        tasks::claim(&fx.store, &task, "mac", at(3)).expect("claims");
        reply(&fx, &id, "B", 4);
        let running = fx.task(&task);
        assert_eq!(running.state, TaskState::Active);
        assert!(running.body.contains("Correction to"));
        assert_eq!(
            card(&fx, &id).meta.answer.as_deref(),
            Some("B: do not publish")
        );
        let feedback = fx.store.read("memory/judge-feedback.md").expect("reads");
        assert!(
            feedback
                .expect("feedback")
                .contains("judge said「A: publish」")
        );

        // What it was about to report is stale, so it runs again, and once more
        // after it has finished.
        let done = Outcome::Result(result(RunStatus::Done, "published"));
        tasks::settle(&fx.store, &task, "mac", at(3), done, None, at(5)).expect("settles");
        assert_eq!(fx.task(&task).state, TaskState::Inbox);
        fx.run(&task, Outcome::Result(result(RunStatus::Done, "ok")), at(6));
        reply(&fx, &id, "A", 7);
        let reopened = fx.task(&task);
        assert_eq!(reopened.state, TaskState::Inbox);
        assert_eq!(reopened.meta.gate_override.as_deref(), Some(id.as_str()));
    }

    fn menu(fx: &Fixture) -> (String, String) {
        let mut idle = draft("what next", Source::Idle);
        idle.thread_key = Some(MENU_KEY.to_owned());
        let task = tasks::create(&fx.store, idle, None, at(0)).expect("creates");
        let mut outcome = result(RunStatus::NeedsDecision, "ideas");
        outcome.options = vec![
            "fix the flaky test".to_owned(),
            "update docs".to_owned(),
            "profile startup".to_owned(),
        ];
        fx.run(&task.meta.id, Outcome::Result(outcome), at(1));
        let card = fx.task(&task.meta.id).meta.decision.expect("a card");
        (task.meta.id, card)
    }

    #[test]
    fn a_menu_pick_makes_one_task_per_number() {
        let fx = Fixture::new();
        let (idle, id) = menu(&fx);
        assert_eq!(card(&fx, &id).meta.kind, DecisionKind::Menu);

        let events = reply(&fx, &id, "the second one maybe", 2);
        assert_eq!(events.len(), 1);
        assert!(card(&fx, &id).open);

        reply(&fx, &id, "1,3", 3);
        let queued = fx.store.tasks(TaskState::Inbox).expect("lists").0;
        let titles: Vec<&str> = queued.iter().map(|task| task.meta.title.as_str()).collect();
        assert_eq!(titles, ["fix the flaky test", "profile startup"]);
        assert!(queued.iter().all(|task| task.meta.source == Source::Idle));
        assert_eq!(fx.task(&idle).state, TaskState::Done);
        assert!(!card(&fx, &id).open);

        // A correction drops what has not started and adds what is new.
        reply(&fx, &id, "1,2", 4);
        let queued = fx.store.tasks(TaskState::Inbox).expect("lists").0;
        let titles: Vec<&str> = queued.iter().map(|task| task.meta.title.as_str()).collect();
        assert_eq!(titles, ["fix the flaky test", "update docs"]);
    }

    #[test]
    fn a_picked_item_goes_to_the_project_it_names() {
        let project = serde_json::json!({
            "slug": "tern", "name": "Tern", "created": at(0).to_string()
        });
        let projects = [serde_json::from_value::<Project>(project).expect("a project")];
        for (text, expected) in [
            ("[tern] fix it", Some(("tern", "fix it"))),
            ("[other] fix it", None),
            ("[tern]", None),
            ("fix [tern] it", None),
        ] {
            let found = named_project(text, &projects);
            let found = found.as_ref().map(|(slug, rest)| (slug.as_str(), *rest));
            assert_eq!(found, expected, "{text}");
        }
    }

    #[test]
    fn a_newer_menu_replaces_the_unanswered_one() {
        let fx = Fixture::new();
        let (old_task, old) = menu(&fx);
        let (_, new) = menu(&fx);
        assert!(!card(&fx, &old).open);
        assert!(card(&fx, &new).open);
        assert_eq!(fx.task(&old_task).state, TaskState::Rejected);
    }

    fn propose(fx: &Fixture, title: &str, minutes: i64) -> String {
        let task = fx.create(title, Source::Routine("scan".to_owned()), at(minutes));
        assert_eq!(task.state, TaskState::Proposed);
        task.meta.id
    }

    #[test]
    fn proposals_wait_a_while_and_refresh_the_same_card() {
        let fx = Fixture::new();
        propose(&fx, "one", 0);
        let batch = |minutes| propose_batch(&fx.store, None, at(minutes)).expect("batches");
        assert!(batch(14).is_empty());
        let events = batch(15);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventKind::Proposals);
        let id = events[0].reference.clone().expect("a card");

        for n in 0..9 {
            propose(&fx, &format!("more {n}"), 20);
        }
        let mut urgent = draft("on fire", Source::Routine("scan".to_owned()));
        urgent.new.priority = Priority::Urgent;
        let urgent = tasks::create(&fx.store, urgent, None, at(21)).expect("creates");
        assert!(batch(60).is_empty());
        let events = batch(15 + 180);
        assert_eq!(events[0].reference.as_deref(), Some(id.as_str()));
        let meta = card(&fx, &id).meta;
        assert_eq!(meta.tasks.len(), 9);
        assert_eq!(meta.tasks[0], urgent.meta.id);
        assert_eq!(fx.store.decisions(true).expect("lists").0.len(), 1);
    }

    #[test]
    fn a_batch_goes_once_each_of_its_tasks_is_approved_by_itself() {
        let fx = Fixture::new();
        let tasks = [propose(&fx, "one", 0), propose(&fx, "two", 0)];
        let events = propose_batch(&fx.store, None, at(15)).expect("batches");
        let id = events[0].reference.clone().expect("a card");

        tasks::approve(&fx.store, &tasks[0], at(16)).expect("approves");
        assert_eq!(fx.task(&tasks[0]).state, TaskState::Inbox);
        assert!(card(&fx, &id).open);
        assert!(tasks::approve(&fx.store, &tasks[0], at(17)).is_err());

        tasks::approve(&fx.store, &tasks[1], at(18)).expect("approves");
        assert!(!card(&fx, &id).open);
    }

    #[test]
    fn five_proposals_are_offered_at_once() {
        let fx = Fixture::new();
        for n in 0..5 {
            propose(&fx, &format!("item {n}"), 0);
        }
        assert_eq!(
            propose_batch(&fx.store, None, at(1))
                .expect("batches")
                .len(),
            1
        );
    }

    #[test]
    fn picked_proposals_start_with_the_note_and_the_rest_are_rejected() {
        let fx = Fixture::new();
        let first = propose(&fx, "one", 0);
        let second = propose(&fx, "two", 1);
        propose_batch(&fx.store, None, at(20)).expect("batches");
        let id = fx.task(&first).meta.decision.expect("a card");

        reply(&fx, &id, "1：先做这个", 21);
        let picked = fx.task(&first);
        assert_eq!(picked.state, TaskState::Inbox);
        assert!(picked.body.contains("先做这个"));
        assert_eq!(fx.task(&second).state, TaskState::Rejected);

        reply(&fx, &id, "2", 22);
        assert_eq!(fx.task(&first).state, TaskState::Rejected);
        assert_eq!(fx.task(&second).state, TaskState::Inbox);
    }

    #[test]
    fn skipped_and_withdrawn_cards_approve_nothing() {
        let fx = Fixture::new();
        let (task, id) = blocked(&fx, &["publish", "keep"], "A");
        ignore(&fx.store, &id, at(2)).expect("ignores");
        assert_eq!(fx.task(&task).state, TaskState::Inbox);
        assert_eq!(fx.task(&task).meta.gate_override, None);

        let (task, id) = blocked(&fx, &["publish", "keep"], "A");
        let events = withdraw(&fx.store, &id, "merged already", at(3)).expect("withdraws");
        assert_eq!(events[0].withdrawn.as_deref(), Some("merged already"));
        assert_eq!(fx.task(&task).state, TaskState::Inbox);
        assert_eq!(fx.task(&task).meta.gate_override, None);
        assert!(precedents(&fx.store, 10).is_empty());
    }
}
