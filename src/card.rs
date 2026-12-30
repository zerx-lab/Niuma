//! A decision, menu or proposals card: its options, a free answer and, once
//! answered, the choice, who made it and a way to correct it.

use std::{cell::RefCell, rc::Rc};

use brayer::{
    kit::{Button, FieldAction, FieldHandle, TextField},
    ui::{Document, EventKind, Key, NodeId, Tag},
};
use niuma_core::{
    AnsweredBy, DecisionKind, DecisionView, EventKind as Kind, HubEvent, Op, autonomy,
};

use crate::{
    feed::{Attachments, sender},
    markdown::Markdown,
    pages::Ctx,
    shell::{Intent, Link},
    state::{Changes, Command},
    text,
    ui::{element, relative_time, text_element},
};

/// A context with more characters or lines than this starts folded.
const LONG: (usize, usize) = (240, 6);

pub struct Card {
    inner: Rc<Inner>,
    context: Markdown,
    attachments: Attachments,
}

/// What the card's handlers reach.
struct Inner {
    link: Link,
    nodes: Nodes,
    model: RefCell<Model>,
}

#[derive(Clone, Copy)]
struct Nodes {
    root: NodeId,
    kind: NodeId,
    who: NodeId,
    age: NodeId,
    question: NodeId,
    context: NodeId,
    body: NodeId,
    more: NodeId,
    done: NodeId,
    choice: NodeId,
    by: NodeId,
    reason: NodeId,
    correct: NodeId,
    form: NodeId,
    options: NodeId,
    actions: NodeId,
    confirm: NodeId,
    none: NodeId,
    cancel: NodeId,
    field: FieldHandle,
    reply: NodeId,
    sending: NodeId,
}

struct Model {
    id: String,
    kind: DecisionKind,
    options: Vec<String>,
    recommendation: Option<String>,
    rows: Vec<Row>,
    /// What is chosen on a card that takes several.
    picked: Vec<bool>,
    sent: Option<Sent>,
    correcting: bool,
    expanded: bool,
    long: bool,
    outcome: Outcome,
    /// How often the member has said it could not read an answer.
    notices: usize,
}

#[derive(Clone, Copy)]
struct Row {
    node: NodeId,
    tag: NodeId,
}

/// An answer on its way.
struct Sent {
    answer: String,
    /// The answer that stood when this one left.
    after: Option<String>,
    notices: usize,
}

#[derive(PartialEq)]
enum Outcome {
    Open,
    Answered {
        event: String,
        by: AnsweredBy,
        answer: String,
        reason: String,
    },
    Withdrawn(String),
    /// Closed, with no record of how in what has arrived.
    Closed,
}

impl Model {
    const fn several(&self) -> bool {
        !matches!(self.kind, DecisionKind::Decision)
    }

    /// Whether the card takes an answer now.
    fn open(&self) -> bool {
        self.correcting
            || self.outcome == Outcome::Open
            || self.outcome == Outcome::Closed && self.sent.is_some()
    }

    fn answered(&self) -> Option<&str> {
        match &self.outcome {
            Outcome::Answered { event, .. } => Some(event),
            _ => None,
        }
    }
}

impl Card {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, id: &str) -> Self {
        let root = element(doc, parent, Tag::Div, "dcard");
        doc.set_attr(root, "id", format!("dcard-{id}"));
        doc.set_attr(root, "tabindex", "0");
        doc.set_attr(root, "role", "group");

        let head = element(doc, root, Tag::Div, "dcard-head");
        let kind = element(doc, head, Tag::Span, "dcard-kind");
        let who = element(doc, head, Tag::Span, "dcard-who");
        let age = element(doc, head, Tag::Span, "dcard-age");
        let question = element(doc, root, Tag::P, "dcard-question");

        let context = element(doc, root, Tag::Div, "dcard-context");
        let body = element(doc, context, Tag::Div, "dcard-body");
        let markdown = Markdown::mount(doc, body);
        let more = text_element(doc, context, Tag::Button, "msg-link", text::SHOW_ALL.get());
        doc.set_attr(more, "type", "button");
        doc.set_attr(more, "id", format!("dcard-{id}-more"));
        let attachments = Attachments::mount(doc, root);

        let done = element(doc, root, Tag::Div, "dcard-done");
        let choice = element(doc, done, Tag::Div, "dcard-choice");
        let line = element(doc, done, Tag::Div, "dcard-verdict");
        let by = element(doc, line, Tag::Span, "dcard-by");
        let correct = doc.mount_component::<Button>(line, Button::default().quiet(true).sm(true));
        doc.set_attr(correct, "id", format!("dcard-{id}-correct"));
        let reason = element(doc, done, Tag::P, "dcard-reason");

        let form = element(doc, root, Tag::Div, "dcard-form");
        let options = element(doc, form, Tag::Div, "dcard-options");
        let actions = element(doc, form, Tag::Div, "dcard-actions");
        let confirm = doc.mount_component::<Button>(actions, Button::default().sm(true));
        doc.set_attr(confirm, "id", format!("dcard-{id}-confirm"));
        let none = doc.mount_component::<Button>(
            actions,
            Button::default()
                .label(text::PICK_NONE.get())
                .quiet(true)
                .sm(true),
        );
        doc.set_attr(none, "id", format!("dcard-{id}-none"));
        let free = element(doc, form, Tag::Div, "dcard-free");
        doc.set_attr(free, "id", format!("dcard-{id}-free"));
        let field = doc.mount_component::<TextField>(
            free,
            TextField::<()>::default()
                .label(text::FREE_ANSWER.get())
                .placeholder(text::FREE_ANSWER_HINT.get())
                .sm(true),
        );
        let Some(handle) = doc.component_state::<TextField>(field).map(|s| s.field()) else {
            unreachable!("a text field has its state once mounted");
        };
        let reply = doc
            .mount_component::<Button>(free, Button::default().label(text::REPLY.get()).sm(true));
        doc.set_attr(reply, "id", format!("dcard-{id}-reply"));
        let cancel = doc.mount_component::<Button>(
            free,
            Button::default()
                .label(text::CANCEL.get())
                .quiet(true)
                .sm(true),
        );
        let sending = element(doc, form, Tag::Div, "dcard-sending");
        doc.set_attr(sending, "role", "status");

        let inner = Rc::new(Inner {
            link: link.clone(),
            nodes: Nodes {
                root,
                kind,
                who,
                age,
                question,
                context,
                body,
                more,
                done,
                choice,
                by,
                reason,
                correct,
                form,
                options,
                actions,
                confirm,
                none,
                cancel,
                field: handle,
                reply,
                sending,
            },
            model: RefCell::new(Model {
                id: id.to_owned(),
                kind: DecisionKind::Decision,
                options: Vec::new(),
                recommendation: None,
                rows: Vec::new(),
                picked: Vec::new(),
                sent: None,
                correcting: false,
                expanded: false,
                long: false,
                outcome: Outcome::Open,
                notices: 0,
            }),
        });
        listen(doc, &inner, field);
        Self {
            inner,
            context: markdown,
            attachments,
        }
    }

    pub fn update(&mut self, doc: &mut Document, ctx: &Ctx, view: &DecisionView) {
        let nodes = self.inner.nodes;
        let rebuild = {
            let model = self.inner.model.borrow();
            model.kind != view.kind
                || model.options != view.options
                || model.recommendation != view.recommendation
        };
        if rebuild {
            options(doc, &self.inner, view);
        }
        doc.set_attr(nodes.root, "aria-label", view.question.clone());
        doc.set_text(nodes.kind, text::card_kind(view.kind));
        doc.set_text(nodes.who, sender(ctx.store, &view.member));
        doc.set_text(nodes.age, &relative_time(ctx.now, view.created));
        doc.set_text(nodes.question, &view.question);
        self.context.set(doc, &view.body);
        self.attachments
            .update(doc, ctx, &self.inner.link, &view.attachments);

        let (outcome, notices) = resolve(ctx, view);
        {
            let mut model = self.inner.model.borrow_mut();
            model.long = view.body.chars().count() > LONG.0 || view.body.lines().count() > LONG.1;
            model.notices = notices;
            let arrived = model.sent.as_ref().is_some_and(|sent| match &outcome {
                Outcome::Answered { event, .. } => sent.after.as_ref() != Some(event),
                Outcome::Withdrawn(_) => true,
                Outcome::Open | Outcome::Closed => false,
            });
            if arrived {
                model.sent = None;
                model.correcting = false;
                model.picked.fill(false);
                nodes.field.set_value(doc, "");
            } else if model.sent.as_ref().is_some_and(|s| notices > s.notices) {
                model.sent = None;
            }
            model.outcome = outcome;
        }
        doc.toggle_class(nodes.context, "empty", view.body.is_empty());
        paint(doc, &self.inner);
    }

    /// The last command failed: an answer on its way can be given again.
    pub fn failed(&mut self, doc: &mut Document) {
        let lost = self.inner.model.borrow_mut().sent.take().is_some();
        if lost {
            paint(doc, &self.inner);
        }
    }
}

/// How the card stands in what has arrived.
fn resolve(ctx: &Ctx, view: &DecisionView) -> (Outcome, usize) {
    let store = ctx.store;
    let feed = store
        .feeds
        .get(view.project.as_deref().unwrap_or_default())
        .map_or(&[][..], Vec::as_slice);
    let thread = view
        .task
        .as_ref()
        .and_then(|task| store.details.get(task))
        .map_or(&[][..], |detail| detail.events.as_slice());
    let mut last: Option<&HubEvent> = None;
    let mut notices = 0;
    for event in feed.iter().chain(thread) {
        if event.reference.as_deref() != Some(view.id.as_str()) {
            continue;
        }
        if event.kind == Kind::Notice {
            notices += 1;
        }
        if (event.answered.is_some() || event.withdrawn.is_some())
            && last.is_none_or(|last| event.ts >= last.ts)
        {
            last = Some(event);
        }
    }
    let outcome = match last {
        Some(HubEvent {
            withdrawn: Some(why),
            ..
        }) => Outcome::Withdrawn(why.clone()),
        Some(HubEvent {
            id,
            answered: Some(answered),
            ..
        }) => Outcome::Answered {
            event: id.clone(),
            by: answered.by,
            answer: answered.answer.clone(),
            reason: answered.reason.clone(),
        },
        _ if store.loaded(Changes::STATUS)
            && !store.status.decisions.iter().any(|d| d.id == view.id) =>
        {
            Outcome::Closed
        }
        _ => Outcome::Open,
    };
    (outcome, notices)
}

/// An option without the letter or number it starts with, and that label.
fn split_label(option: &str) -> (Option<&str>, &str) {
    let digits = option.bytes().take_while(u8::is_ascii_digit).count();
    let width = if digits > 0 {
        digits
    } else {
        usize::from(option.starts_with(|c: char| c.is_ascii_alphabetic()))
    };
    let (label, rest) = option.split_at(width);
    match rest.strip_prefix(['.', '、', ')', '）', ':', '：']) {
        Some(rest) if width > 0 => (Some(label), rest.trim_start()),
        _ => (None, option),
    }
}

/// An answer as the card says it.
fn describe(kind: DecisionKind, options: &[String], answer: &str) -> String {
    if kind != DecisionKind::Decision
        && let Some(picks) = autonomy::parse_picks(answer, options.len())
    {
        if picks.is_empty() {
            return text::PICK_NONE.get().to_owned();
        }
        let chosen: Vec<&str> = picks
            .iter()
            .filter_map(|&pick| options.get(pick - 1))
            .map(|option| split_label(option).1)
            .collect();
        return chosen.join("\n");
    }
    options
        .iter()
        .find(|option| split_label(option).0 == Some(answer))
        .map_or(answer, String::as_str)
        .to_owned()
}

/// Writes the option rows of a card.
fn options(doc: &mut Document, inner: &Rc<Inner>, view: &DecisionView) {
    let host = inner.nodes.options;
    for child in doc.children(host).to_vec() {
        doc.remove(child);
    }
    let several = view.kind != DecisionKind::Decision;
    let rows = view
        .options
        .iter()
        .enumerate()
        .map(|(at, option)| {
            let node = element(doc, host, Tag::Button, "dopt");
            doc.set_attr(node, "type", "button");
            doc.set_attr(node, "id", format!("dcard-{}-opt-{}", view.id, at + 1));
            let (label, words) = split_label(option);
            let key = if several {
                (at + 1).to_string()
            } else {
                label.map_or_else(
                    || char::from(b'A' + u8::try_from(at % 26).unwrap_or_default()).to_string(),
                    str::to_owned,
                )
            };
            text_element(doc, node, Tag::Span, "dopt-key", &key);
            text_element(doc, node, Tag::Span, "dopt-text", words);
            let tag = element(doc, node, Tag::Span, "dopt-tag");
            let held = Rc::clone(inner);
            doc.on(node, EventKind::Click, move |doc, _| choose(doc, &held, at));
            Row { node, tag }
        })
        .collect();
    let mut model = inner.model.borrow_mut();
    model.kind = view.kind;
    model.options.clone_from(&view.options);
    model.recommendation.clone_from(&view.recommendation);
    model.rows = rows;
    model.picked = vec![false; view.options.len()];
}

/// Brings the elements in line with the model.
fn paint(doc: &mut Document, inner: &Inner) {
    let nodes = inner.nodes;
    let model = inner.model.borrow();
    let open = model.open();
    let settled = !matches!(model.outcome, Outcome::Open)
        && !(model.outcome == Outcome::Closed && model.sent.is_some());
    doc.toggle_class(nodes.root, "answered", !open);
    doc.set_attr(nodes.form, "hidden", !open);
    doc.set_attr(nodes.done, "hidden", !settled);
    doc.set_attr(
        nodes.context,
        "hidden",
        !open || doc.has_class(nodes.context, "empty"),
    );
    doc.toggle_class(nodes.body, "folded", model.long && !model.expanded);
    doc.set_attr(nodes.more, "hidden", !model.long);
    doc.set_attr(
        nodes.more,
        "aria-expanded",
        if model.expanded { "true" } else { "false" },
    );
    doc.set_text(
        nodes.more,
        if model.expanded {
            text::LESS.get()
        } else {
            text::SHOW_ALL.get()
        },
    );

    let (choice, by, reason, correct) = match &model.outcome {
        Outcome::Open => (String::new(), "", String::new(), None),
        Outcome::Answered {
            by, answer, reason, ..
        } => match by {
            AnsweredBy::Owner => (
                describe(model.kind, &model.options, answer),
                text::BY_OWNER.get(),
                String::new(),
                Some(text::CORRECT.get()),
            ),
            AnsweredBy::Judge => (
                describe(model.kind, &model.options, answer),
                text::BY_JUDGE.get(),
                reason.clone(),
                Some(text::OVERRULE.get()),
            ),
            AnsweredBy::System => (String::new(), text::SKIPPED.get(), reason.clone(), None),
        },
        Outcome::Withdrawn(why) => (String::new(), text::WITHDRAWN.get(), why.clone(), None),
        Outcome::Closed => (String::new(), text::HANDLED.get(), String::new(), None),
    };
    doc.set_text(nodes.choice, &choice);
    doc.set_attr(nodes.choice, "hidden", choice.is_empty());
    doc.set_text(nodes.by, by);
    doc.set_text(nodes.reason, &reason);
    doc.set_attr(nodes.reason, "hidden", reason.is_empty());
    if let Some(label) = correct {
        doc.patch_component::<Button>(
            nodes.correct,
            Button::default().label(label).quiet(true).sm(true),
        );
    }
    doc.set_attr(
        nodes.correct,
        "hidden",
        correct.is_none() || model.correcting,
    );

    let several = model.several();
    let sent = model.sent.as_ref();
    let leaving = sent.map_or_else(Vec::new, |sent| {
        if several {
            autonomy::parse_picks(&sent.answer, model.options.len()).unwrap_or_default()
        } else {
            model
                .options
                .iter()
                .position(|option| *option == sent.answer)
                .map_or_else(Vec::new, |at| vec![at + 1])
        }
    });
    for (at, row) in model.rows.iter().enumerate() {
        let recommended = model.recommendation.as_ref() == model.options.get(at);
        let on_its_way = leaving.contains(&(at + 1));
        let picked = model.picked.get(at) == Some(&true);
        if several {
            doc.set_attr(
                row.node,
                "aria-pressed",
                if picked { "true" } else { "false" },
            );
        }
        doc.toggle_class(row.node, "picked", picked || on_its_way);
        doc.toggle_class(row.node, "recommended", recommended);
        doc.set_attr(
            row.node,
            "aria-disabled",
            if sent.is_some() { "true" } else { "false" },
        );
        doc.set_text(
            row.tag,
            if on_its_way {
                text::SENDING.get()
            } else if recommended {
                text::RECOMMENDED.get()
            } else {
                ""
            },
        );
    }

    let count = model.picked.iter().filter(|&&p| p).count();
    doc.set_attr(nodes.actions, "hidden", !several);
    doc.patch_component::<Button>(
        nodes.confirm,
        Button::default()
            .label(text::confirm_picks(count))
            .accent(true)
            .sm(true)
            .disabled(count == 0 || sent.is_some()),
    );
    doc.patch_component::<Button>(
        nodes.none,
        Button::default()
            .label(text::PICK_NONE.get())
            .quiet(true)
            .sm(true)
            .disabled(sent.is_some()),
    );
    doc.patch_component::<Button>(
        nodes.reply,
        Button::default()
            .label(text::REPLY.get())
            .sm(true)
            .disabled(sent.is_some()),
    );
    doc.set_attr(nodes.cancel, "hidden", !model.correcting || sent.is_some());
    let status = sent.map_or_else(String::new, |sent| {
        if leaving.is_empty() {
            text::sending_answer(&sent.answer)
        } else {
            text::SENDING.get().to_owned()
        }
    });
    doc.set_attr(nodes.sending, "hidden", status.is_empty());
    doc.set_text(nodes.sending, &status);
}

/// Takes option `at`: the answer itself, or one more pick of several.
fn choose(doc: &mut Document, inner: &Inner, at: usize) {
    let answer = {
        let mut model = inner.model.borrow_mut();
        if !model.open() || model.sent.is_some() {
            return;
        }
        if model.several() {
            if let Some(picked) = model.picked.get_mut(at) {
                *picked = !*picked;
            }
            None
        } else {
            model.options.get(at).cloned()
        }
    };
    match answer {
        Some(answer) => send(doc, inner, answer),
        None => paint(doc, inner),
    }
}

fn send(doc: &mut Document, inner: &Inner, answer: String) {
    let id = {
        let mut model = inner.model.borrow_mut();
        if !model.open() || model.sent.is_some() || answer.is_empty() {
            return;
        }
        model.sent = Some(Sent {
            answer: answer.clone(),
            after: model.answered().map(str::to_owned),
            notices: model.notices,
        });
        model.id.clone()
    };
    paint(doc, inner);
    let act = Command::Act(Op::AnswerDecision { id, answer });
    inner.link.send(doc, Intent::Ask(Box::new(act)));
}

fn listen(doc: &mut Document, inner: &Rc<Inner>, field: NodeId) {
    let nodes = inner.nodes;

    let held = Rc::clone(inner);
    doc.on(nodes.root, EventKind::KeyDown, move |doc, ev| {
        if ev.mods.primary || ev.mods.secondary || ev.mods.alt {
            return;
        }
        let Some(Key::Char(c @ '1'..='9')) = ev.key else {
            return;
        };
        // Digits typed into the free answer are words.
        if ev.target == held.nodes.field.input {
            return;
        }
        let at = c as usize - '1' as usize;
        let taken = {
            let model = held.model.borrow();
            model.open() && at < model.rows.len()
        };
        if taken {
            choose(doc, &held, at);
            ev.prevent();
            ev.stop();
        }
    });

    let held = Rc::clone(inner);
    doc.on(nodes.more, EventKind::Click, move |doc, _| {
        {
            let mut model = held.model.borrow_mut();
            model.expanded = !model.expanded;
        }
        paint(doc, &held);
    });

    let held = Rc::clone(inner);
    doc.on(nodes.confirm, EventKind::Click, move |doc, _| {
        let picks: Vec<String> = held
            .model
            .borrow()
            .picked
            .iter()
            .enumerate()
            .filter(|&(_, &picked)| picked)
            .map(|(at, _)| (at + 1).to_string())
            .collect();
        send(doc, &held, picks.join(","));
    });

    let held = Rc::clone(inner);
    doc.on(nodes.none, EventKind::Click, move |doc, _| {
        send(doc, &held, "none".to_owned());
    });

    let held = Rc::clone(inner);
    doc.on_action::<FieldAction>(field, move |doc, action| {
        if let FieldAction::Submit(words) = action {
            send(doc, &held, words.trim().to_owned());
        }
        true
    });

    let held = Rc::clone(inner);
    doc.on(nodes.reply, EventKind::Click, move |doc, _| {
        let words = held.nodes.field.value(doc);
        send(doc, &held, words.trim().to_owned());
    });

    for (button, correcting) in [(nodes.correct, true), (nodes.cancel, false)] {
        let held = Rc::clone(inner);
        doc.on(button, EventKind::Click, move |doc, _| {
            {
                let mut model = held.model.borrow_mut();
                model.correcting = correcting;
                model.picked.fill(false);
            }
            paint(doc, &held);
            doc.focus(held.nodes.root);
        });
    }
}

#[cfg(test)]
mod tests {
    use brayer::{harness::Session, prelude::*};

    use crate::{
        Niuma,
        feed::testing::{node, open, run, shown},
        text,
    };

    /// What the part of card `id` with this class says.
    fn part(session: &mut Session<Niuma>, id: &str, class: &str) -> String {
        let card = node(session, &format!("dcard-{id}"));
        let doc = session.app().ui();
        let mut left = vec![card];
        while let Some(node) = left.pop() {
            if doc.has_class(node, class) {
                return doc.text_content(node);
            }
            left.extend(doc.children(node).iter().copied());
        }
        panic!("{id} has no {class}")
    }

    #[test]
    fn a_click_answers_a_card() {
        let mut session = open(2000.0);
        run(
            &mut session,
            &[
                "click \"#project-tern\"",
                "wait 300",
                "click \"#dcard-D-0003-opt-2\"",
                "wait 300",
            ],
        );
        assert_eq!(
            part(&mut session, "D-0003", "dcard-choice"),
            "B. 默认关闭，在设置里可开"
        );
        assert_eq!(
            part(&mut session, "D-0003", "dcard-by"),
            text::BY_OWNER.get()
        );
        assert!(!shown(&mut session, "dcard-D-0003-opt-1"));
    }

    #[test]
    fn a_digit_answers_the_focused_card() {
        let mut session = open(2000.0);
        run(
            &mut session,
            &[
                "click \"#project-shop\"",
                "wait 300",
                "click \"#dcard-D-0004 .dcard-question\"",
                "key 1",
                "wait 300",
            ],
        );
        assert_eq!(part(&mut session, "D-0004", "dcard-choice"), "A. 可以叠加");
    }

    #[test]
    fn a_menu_takes_several_picks_and_then_a_confirmation() {
        let mut session = open(2000.0);
        run(
            &mut session,
            &[
                "click \"#project-tern\"",
                "wait 300",
                "click \"#dcard-D-0005-opt-1\"",
                "click \"#dcard-D-0005-opt-3\"",
                "wait 300",
            ],
        );
        assert!(
            shown(&mut session, "dcard-D-0005-opt-1"),
            "nothing is sent yet"
        );
        run(
            &mut session,
            &["click \"#dcard-D-0005-confirm\"", "wait 300"],
        );
        assert_eq!(
            part(&mut session, "D-0005", "dcard-choice"),
            "补充终端的无障碍标签\n清理过期的依赖"
        );
    }
}
