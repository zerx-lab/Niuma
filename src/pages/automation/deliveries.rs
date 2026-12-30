//! The deliveries tab: what GitHub and the hooks sent, how each ended, and
//! replaying one.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    rc::Rc,
};

use brayer::{
    icons::Icon,
    kit::{Button, Segmented, SegmentedAction},
    ui::{Document, EventKind, NodeId, Tag},
};
use niuma_core::{DeliveryState, DeliveryView};

use super::{Env, ProjectTag, attr_text, set_task_link, task_link};
use crate::{
    pages::{Ctx, DELIVERIES_PAGE},
    state::{Changes, Command, Store},
    text::{self, Text},
    ui::{self, Dot, Keyed, Shown, StateView, element, text_element},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Failed,
    Skipped,
}

const FILTERS: [(Filter, &str, Text); 3] = [
    (Filter::All, "all", text::DELIVERY_ALL),
    (Filter::Failed, "failed", text::DELIVERY_FAILED),
    (Filter::Skipped, "skipped", text::DELIVERY_SKIPPED),
];

/// Where the list stands towards the hub's older records.
#[derive(Default)]
struct Paging {
    len: usize,
    /// The oldest delivery held, which the next page starts after.
    oldest: Option<String>,
    /// The cursor of the last page asked for; it is not asked again.
    asked: Option<String>,
    /// A page came back short: there is nothing older.
    ended: bool,
}

impl Paging {
    fn next(&self) -> Option<&str> {
        let full = self.len >= DELIVERIES_PAGE as usize;
        (full && !self.ended && self.oldest != self.asked)
            .then_some(self.oldest.as_deref())
            .flatten()
    }

    fn follow(&mut self, deliveries: &[DeliveryView]) {
        self.len = deliveries.len();
        self.oldest = deliveries.last().map(|d| d.id.clone());
        let after = self.asked.as_ref().and_then(|asked| {
            let at = deliveries.iter().rposition(|d| &d.id == asked)?;
            Some(deliveries.len() - 1 - at)
        });
        self.ended = after.is_some_and(|after| after > 0 && after < DELIVERIES_PAGE as usize);
    }
}

/// Asks for the next page, for the button and for scrolling near the end.
#[derive(Clone)]
pub(super) struct More {
    env: Env,
    paging: Rc<RefCell<Paging>>,
}

impl More {
    pub(super) fn request(&self, doc: &mut Document) {
        let before = {
            let mut paging = self.paging.borrow_mut();
            let Some(before) = paging.next().map(str::to_owned) else {
                return;
            };
            paging.asked = Some(before.clone());
            before
        };
        let command = Command::LoadDeliveries {
            before: Some(before),
            limit: DELIVERIES_PAGE,
        };
        self.env.send(doc, command);
    }
}

pub(super) struct Deliveries {
    state_box: NodeId,
    state: StateView,
    content: NodeId,
    list: NodeId,
    none: NodeId,
    more: NodeId,
    rows: Keyed<Row>,
    filter: Rc<Cell<Filter>>,
    /// The ids replayed from this page, to word their wait.
    replayed: Rc<RefCell<BTreeSet<String>>>,
    paging: Rc<RefCell<Paging>>,
}

struct Row {
    dot: NodeId,
    source: NodeId,
    event: NodeId,
    repo: NodeId,
    project: ProjectTag,
    outcome: NodeId,
    task: NodeId,
    time: NodeId,
    replay: NodeId,
}

/// Hides the rows the filter leaves out and says when it leaves none.
fn apply(doc: &mut Document, list: NodeId, none: NodeId, filter: Filter) {
    let wanted = match filter {
        Filter::All => None,
        Filter::Failed => Some("failed"),
        Filter::Skipped => Some("skipped"),
    };
    let mut shown = 0;
    for row in doc.children(list).to_vec() {
        let keep = wanted.is_none_or(|wanted| {
            attr_text(doc, row, "data-state").is_some_and(|state| state == wanted)
        });
        doc.set_attr(row, "hidden", !keep);
        shown += usize::from(keep);
    }
    doc.set_attr(list, "hidden", shown == 0);
    doc.set_attr(none, "hidden", wanted.is_none() || shown > 0);
    doc.set_text(
        none,
        if filter == Filter::Skipped {
            text::DELIVERY_NONE_SKIPPED.get()
        } else {
            text::DELIVERY_NONE_FAILED.get()
        },
    );
}

impl Deliveries {
    pub(super) fn mount(doc: &mut Document, panel: NodeId, env: &Env) -> Self {
        let state_box = element(doc, panel, Tag::Div, "auto-state");
        let state = StateView::mount(doc, state_box);
        let content = element(doc, panel, Tag::Div, "auto-stack");

        let mut segmented = Segmented::default().class("mode-seg").value("all");
        for (_, value, label) in FILTERS {
            segmented = segmented.option(value, label.get());
        }
        let bar = element(doc, content, Tag::Div, "auto-filter");
        let filter_node = doc.mount_component::<Segmented>(bar, segmented);
        doc.patch_attr(filter_node, "id", "delivery-filter");

        let list = element(doc, content, Tag::Div, "auto-list");
        doc.set_attr(list, "id", "delivery-list");
        let none = element(doc, content, Tag::P, "auto-empty");
        doc.set_attr(none, "id", "delivery-none");
        doc.set_attr(none, "hidden", true);
        let foot = element(doc, content, Tag::Div, "auto-foot");
        let more = doc.mount_component::<Button>(
            foot,
            Button::default()
                .label(text::DELIVERY_MORE.get())
                .quiet(true)
                .sm(true),
        );
        doc.patch_attr(more, "id", "delivery-more");
        doc.set_attr(more, "hidden", true);

        let filter = Rc::new(Cell::new(Filter::All));
        let held = Rc::clone(&filter);
        doc.on_action::<SegmentedAction>(filter_node, move |doc, action| {
            let SegmentedAction::Select(value) = action;
            if let Some(&(filter, ..)) = FILTERS.iter().find(|(_, name, _)| name == value) {
                held.set(filter);
                apply(doc, list, none, filter);
            }
            true
        });
        let paging: Rc<RefCell<Paging>> = Rc::default();
        let older = More {
            env: env.clone(),
            paging: Rc::clone(&paging),
        };
        doc.on(more, EventKind::Click, move |doc, _| older.request(doc));

        Self {
            state_box,
            state,
            content,
            list,
            none,
            more,
            rows: Keyed::default(),
            filter,
            replayed: Rc::default(),
            paging,
        }
    }

    /// What asks for older records when the page is scrolled to the end.
    pub(super) fn more(&self, env: &Env) -> More {
        More {
            env: env.clone(),
            paging: Rc::clone(&self.paging),
        }
    }

    pub(super) fn update(&mut self, doc: &mut Document, ctx: &Ctx, env: &Env) {
        let store = ctx.store;
        let loaded = store.loaded(Changes::DELIVERIES);
        let empty = !loaded || store.deliveries.is_empty();
        doc.set_attr(self.state_box, "hidden", !empty);
        doc.set_attr(self.content, "hidden", empty);
        if !loaded {
            self.state.show(doc, Shown::Loading);
            return;
        }
        if empty {
            self.state.show(
                doc,
                Shown::Message {
                    icon: Icon::Inbox,
                    title: text::DELIVERY_NONE.get().to_owned(),
                    body: text::DELIVERY_NONE_HINT.get().to_owned(),
                },
            );
        }
        let replayed = &self.replayed;
        self.rows.sync(
            doc,
            self.list,
            &store.deliveries,
            |delivery| &delivery.id,
            |doc, delivery| build(doc, env, replayed, &delivery.id),
            |doc, node, row, delivery| {
                fill(doc, node, row, ctx, delivery, &replayed.borrow());
            },
        );
        apply(doc, self.list, self.none, self.filter.get());
        let mut paging = self.paging.borrow_mut();
        paging.follow(&store.deliveries);
        doc.set_attr(self.more, "hidden", paging.next().is_none());
    }
}

fn build(
    doc: &mut Document,
    env: &Env,
    replayed: &Rc<RefCell<BTreeSet<String>>>,
    id: &str,
) -> (NodeId, Row) {
    let node = doc.create(Tag::Div);
    doc.add_class(node, "auto-item");
    doc.set_attr(node, "id", format!("delivery-{id}"));
    let main = element(doc, node, Tag::Div, "auto-main");
    let head = element(doc, main, Tag::Div, "auto-head");
    let dot = ui::state_dot(doc, head, Dot::Queued);
    let source = element(doc, head, Tag::Span, "auto-name");
    let event = element(doc, head, Tag::Code, "auto-code");
    let repo = element(doc, head, Tag::Span, "auto-tag");
    let project = ProjectTag::mount(doc, head);
    let line = element(doc, main, Tag::Div, "auto-facts");
    let outcome = element(doc, line, Tag::Span, "auto-outcome");
    doc.set_attr(outcome, "id", format!("delivery-{id}-outcome"));
    let task = task_link(doc, line, &env.link);

    let actions = element(doc, node, Tag::Div, "auto-acts");
    let time = text_element(doc, actions, Tag::Span, "auto-time", "");
    let replay = doc.mount_component::<Button>(
        actions,
        Button::default()
            .label(text::DELIVERY_REPLAY.get())
            .icon(Some(Icon::Refresh))
            .quiet(true)
            .sm(true),
    );
    doc.patch_attr(replay, "id", format!("delivery-{id}-replay"));
    let (env, replayed, id) = (env.clone(), Rc::clone(replayed), id.to_owned());
    doc.on(replay, EventKind::Click, move |doc, _| {
        replayed.borrow_mut().insert(id.clone());
        env.send(doc, Command::ReplayDelivery { id: id.clone() });
    });

    let row = Row {
        dot,
        source,
        event,
        repo,
        project,
        outcome,
        task,
        time,
        replay,
    };
    (node, row)
}

fn source_name<'a>(store: &'a Store, source: &'a str) -> &'a str {
    match source {
        "github" => "GitHub",
        "forgejo" => "Forgejo",
        id => store
            .hooks
            .iter()
            .find(|hook| hook.id == id)
            .map_or(id, |hook| hook.name.as_str()),
    }
}

/// The project of its task, else the one its repository or hook names.
fn project_of<'a>(store: &'a Store, delivery: &DeliveryView) -> Option<&'a str> {
    delivery
        .task
        .as_deref()
        .and_then(|id| store.task(id))
        .and_then(|task| task.project.as_deref())
        .or_else(|| {
            let repo = delivery.repo.as_deref()?;
            store
                .projects
                .iter()
                .find(|p| p.repos.iter().any(|r| r.eq_ignore_ascii_case(repo)))
                .map(|p| p.slug.as_str())
        })
        .or_else(|| {
            let hook = store.hooks.iter().find(|h| h.id == delivery.source)?;
            hook.project.as_deref()
        })
}

fn fill(
    doc: &mut Document,
    node: NodeId,
    row: &Row,
    ctx: &Ctx,
    delivery: &DeliveryView,
    replayed: &BTreeSet<String>,
) {
    let store = ctx.store;
    let reason = delivery.reason.as_deref();
    let with_reason = |word: &str| {
        reason.map_or_else(
            || word.to_owned(),
            |reason| text::delivery_reason(word, reason),
        )
    };
    let (dot, state, outcome) = match delivery.state {
        DeliveryState::Queued => {
            let said = if replayed.contains(&delivery.id) {
                text::DELIVERY_REPLAYING.get()
            } else {
                text::QUEUED.get()
            };
            (Dot::Queued, "queued", said.to_owned())
        }
        DeliveryState::Done => (Dot::Done, "done", text::DELIVERY_DONE.get().to_owned()),
        DeliveryState::Skipped => (
            Dot::Rejected,
            "skipped",
            with_reason(text::DELIVERY_WAS_SKIPPED.get()),
        ),
        DeliveryState::Failed => (
            Dot::Failed,
            "failed",
            with_reason(text::DELIVERY_FAILED.get()),
        ),
    };
    doc.set_attr(node, "data-state", state);
    ui::set_state_dot(doc, row.dot, dot);
    doc.set_text(row.source, source_name(store, &delivery.source));
    let event = match delivery.event.as_str() {
        "" => text::DELIVERY_REQUEST.get(),
        event => event,
    };
    doc.set_text(row.event, event);
    doc.set_attr(row.repo, "hidden", delivery.repo.is_none());
    doc.set_text(row.repo, delivery.repo.as_deref().unwrap_or(""));
    row.project.set(doc, store, project_of(store, delivery));
    doc.set_text(row.outcome, &outcome);
    set_task_link(doc, row.task, store, delivery.task.as_deref());
    doc.set_text(row.time, &ui::relative_time(ctx.now, delivery.received));
    // The hub refuses to replay what is still queued.
    doc.set_attr(
        row.replay,
        "hidden",
        delivery.state == DeliveryState::Queued,
    );
}
