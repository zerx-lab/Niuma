//! The overview: its header with the switch between the views of the work, and
//! the inbox, which is only what needs the owner: what waits for him, project
//! by project, then what runs now and what just ended.

use std::cmp::Reverse;

use brayer::ui::{Document, NodeId, Tag};
use niuma_core::{TaskState, TaskView};

use super::{Ctx, Mode, Page, View, board, content, new_task_button, tasks::TaskRow, view_switch};
use crate::{
    card::Card,
    shell::Link,
    state::{self, Changes, Group, Store},
    text,
    ui::{
        Header, Keyed, Shown, StateView, element, page_header, project_dot, seconds_since,
        set_project_color, text_element,
    },
};

/// What ended longer ago than this is no news any more.
const RECENT_SECS: i64 = 24 * 3600;
/// The ended tasks the inbox shows at most.
const RECENT_SHOWN: usize = 8;

pub struct Overview {
    header: Header,
    content: Box<dyn View>,
}

impl Overview {
    pub fn mount(doc: &mut Document, bar: NodeId, view: NodeId, link: &Link, mode: Mode) -> Self {
        let header = page_header(doc, bar, text::OVERVIEW.get());
        view_switch(
            doc,
            bar,
            header.actions,
            link,
            text::VIEW_INBOX.get(),
            mode,
            Page::Overview,
        );
        new_task_button(doc, header.actions, link, None);
        let (_, content) = content(doc, view, link, None, mode);
        Self { header, content }
    }
}

impl View for Overview {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        let store = ctx.store;
        if store.loaded(Changes::STATUS) {
            let groups = state::sidebar(&store.status, &store.projects);
            let projects = groups.iter().filter(|g| g.project.is_some()).count();
            let open: usize = groups.iter().map(|g| g.open).sum();
            doc.set_text(
                self.header.meta,
                &format!(
                    "{} · {}",
                    text::project_count(projects),
                    text::open_tasks(open)
                ),
            );
        }
        self.content.update(doc, ctx, changes);
    }
}

pub struct Inbox {
    link: Link,
    loading: NodeId,
    state: StateView,
    sections: NodeId,
    waiting_title: NodeId,
    quiet: NodeId,
    groups_host: NodeId,
    groups: Keyed<Waiting>,
    /// The proposals that are on no card yet: the daemon batches them.
    proposed: Rows,
    running: Rows,
    recent: Rows,
}

/// A section of task rows, hidden while it has none.
struct Rows {
    section: NodeId,
    host: NodeId,
    rows: Keyed<TaskRow>,
}

impl Rows {
    fn mount(doc: &mut Document, parent: NodeId, id: &'static str, title: &str) -> Self {
        let section = element(doc, parent, Tag::Section, "ov-section");
        doc.set_attr(section, "id", id);
        text_element(doc, section, Tag::H2, "ov-title", title);
        let host = element(doc, section, Tag::Div, "task-rows");
        Self {
            section,
            host,
            rows: Keyed::default(),
        }
    }

    fn show(&mut self, doc: &mut Document, ctx: &Ctx, link: &Link, tasks: &[&TaskView]) {
        doc.set_attr(self.section, "hidden", tasks.is_empty());
        self.rows.sync(
            doc,
            self.host,
            tasks,
            |task| task.id.as_str(),
            |doc, task| TaskRow::build(doc, link, &task.id),
            |doc, _, row, task| row.update(doc, ctx, task, true),
        );
    }
}

/// Whether the task waits for approval and no open card asks for it.
fn is_loose(store: &Store, task: &TaskView) -> bool {
    task.state == TaskState::Proposed
        && !store
            .status
            .decisions
            .iter()
            .any(|card| task.decision.as_ref() == Some(&card.id))
}

/// The cards that wait in one project.
struct Waiting {
    dot: NodeId,
    name: NodeId,
    list: NodeId,
    cards: Keyed<Card>,
}

impl Inbox {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link) -> Self {
        let page = element(doc, parent, Tag::Div, "inbox");
        doc.set_attr(page, "id", "inbox");
        let loading = element(doc, page, Tag::Div, "ov-loading");
        let state = StateView::mount(doc, loading);
        let sections = element(doc, page, Tag::Div, "ov-sections");
        doc.set_attr(sections, "hidden", true);

        let waiting = element(doc, sections, Tag::Section, "ov-section");
        doc.set_attr(waiting, "id", "overview-waiting");
        let waiting_title = text_element(
            doc,
            waiting,
            Tag::H2,
            "ov-title",
            text::WAITING_FOR_YOU.get(),
        );
        let quiet = element(doc, waiting, Tag::P, "ov-quiet");
        doc.set_attr(quiet, "id", "overview-quiet");
        let groups_host = element(doc, waiting, Tag::Div, "ov-groups");

        let proposed = Rows::mount(doc, sections, "overview-proposed", text::PROPOSED.get());
        let running = Rows::mount(doc, sections, "overview-running", text::RUNNING_NOW.get());
        let recent = Rows::mount(doc, sections, "overview-recent", text::JUST_ENDED.get());

        Self {
            link: link.clone(),
            loading,
            state,
            sections,
            waiting_title,
            quiet,
            groups_host,
            groups: Keyed::default(),
            proposed,
            running,
            recent,
        }
    }
}

impl View for Inbox {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        let store = ctx.store;
        let loaded = store.loaded(Changes::STATUS);
        doc.set_attr(self.loading, "hidden", loaded);
        doc.set_attr(self.sections, "hidden", !loaded);
        if !loaded {
            self.state.show(doc, Shown::Loading);
            return;
        }

        let groups = state::sidebar(&store.status, &store.projects);
        let waiting: Vec<&Group> = groups.iter().filter(|g| !g.cards.is_empty()).collect();
        let proposed: Vec<&TaskView> = store
            .status
            .tasks
            .iter()
            .filter(|task| is_loose(store, task))
            .collect();
        doc.set_attr(self.waiting_title, "hidden", waiting.is_empty());
        doc.set_attr(
            self.quiet,
            "hidden",
            !waiting.is_empty() || !proposed.is_empty(),
        );
        doc.set_text(
            self.quiet,
            if store.status.tasks.is_empty() {
                text::NOTHING_YET.get()
            } else {
                text::NOTHING_WAITING.get()
            },
        );
        let link = &self.link;
        let failed = changes.any(Changes::FAILURE);
        self.groups.sync(
            doc,
            self.groups_host,
            &waiting,
            |group| group.key(),
            |doc, group| {
                let node = doc.create(Tag::Div);
                doc.add_class(node, "ov-group");
                doc.set_attr(node, "id", format!("waiting-{}", group.key()));
                let head = element(doc, node, Tag::H3, "ov-project");
                let dot = project_dot(doc, head, None);
                let name = element(doc, head, Tag::Span, "ov-name");
                let list = element(doc, node, Tag::Div, "ov-cards");
                let handle = Waiting {
                    dot,
                    name,
                    list,
                    cards: Keyed::default(),
                };
                (node, handle)
            },
            |doc, _, held, group| {
                set_project_color(doc, held.dot, group.project.map(|p| p.color));
                doc.set_text(
                    held.name,
                    group
                        .project
                        .map_or(text::UNGROUPED.get(), |p| p.name.as_str()),
                );
                held.cards.sync(
                    doc,
                    held.list,
                    &group.cards,
                    |card| card.id.as_str(),
                    |doc, card| {
                        let node = doc.create(Tag::Div);
                        let card = Card::mount(doc, node, link, &card.id);
                        (node, card)
                    },
                    |doc, _, card, view| {
                        if failed {
                            card.failed(doc);
                        }
                        card.update(doc, ctx, view);
                    },
                );
            },
        );

        self.proposed.show(doc, ctx, link, &proposed);
        let running: Vec<&TaskView> = groups
            .iter()
            .flat_map(|g| g.running.iter().copied())
            .collect();
        self.running.show(doc, ctx, link, &running);

        let mut recent: Vec<&TaskView> = store
            .status
            .tasks
            .iter()
            .filter(|task| {
                task.state.closed()
                    && board::visible(store, task)
                    && seconds_since(ctx.now, board::ended(task)) < RECENT_SECS
            })
            .collect();
        recent.sort_by_key(|task| Reverse(board::ended(task)));
        recent.truncate(RECENT_SHOWN);
        self.recent.show(doc, ctx, link, &recent);
    }
}

#[cfg(test)]
mod tests {
    use brayer::prelude::*;

    use crate::feed::testing::{node, open};

    #[test]
    fn waiting_cards_stand_under_their_project() {
        let mut session = open(1400.0);
        let groups = [
            ("waiting-tern", ["dcard-D-0003", "dcard-D-0005"]),
            ("waiting-shop", ["dcard-D-0004", "dcard-P-0001"]),
        ];
        for (group, cards) in groups {
            let group = node(&mut session, group);
            for card in cards {
                let card = node(&mut session, card);
                let doc = session.app().ui();
                assert!(doc.ancestors(card).any(|node| node == group));
            }
        }
    }
}
