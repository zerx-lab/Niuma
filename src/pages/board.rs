//! The board: tasks in columns by where they stand, or on the overview by
//! project, where a card can be dragged to another project's column.

use std::{
    cell::RefCell,
    cmp::{Ordering, Reverse},
    rc::Rc,
};

use brayer::{
    kit::{Button, Segmented, SegmentedAction, ToastLevel, toast_action},
    ui::{
        Document, DragData, DragOps, DropOp, EventKind, Key, NodeId, PointerButton, PointerType,
        ScrollBlock, Tag,
    },
};
use jiff::{Timestamp, tz::TimeZone};
use niuma_core::{Op, Project, TaskState, TaskView};
use serde::{Deserialize, Serialize};

use super::{
    Ctx, Mode, Page, View,
    tasks::{member_name, runtime_name, when},
};
use crate::{
    shell::{Intent, Link},
    state::{self, Changes, Command, Store},
    text::{self, Text},
    ui::{
        Dot, Keyed, Shown, StateView, element, project_dot, seconds_since, set_project_color,
        set_state_dot, state_dot, state_word, text_element,
    },
};

/// How the overview's board makes its columns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grouping {
    #[default]
    Status,
    Project,
}

/// Tasks that ended longer ago than this are left to the list.
const ENDED_SECS: i64 = 7 * 24 * 3600;
/// The closed tasks a status holds at most (`CLOSED_SHOWN` in niumad): with
/// this many, older ones may be left out.
const CLOSED_IN_STATUS: usize = 30;
/// A pressed mouse moves this far before the card under it is dragged.
const DRAG_START: f32 = 6.0;

/// Where a task stands on the board, in the order a project's column lists
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    /// It waits for the owner.
    You,
    Active,
    Waiting,
    Queued,
    Ended,
}

impl From<TaskState> for Stage {
    fn from(state: TaskState) -> Self {
        match state {
            TaskState::Blocked | TaskState::Proposed => Self::You,
            TaskState::Active => Self::Active,
            TaskState::Waiting => Self::Waiting,
            TaskState::Inbox => Self::Queued,
            TaskState::Done | TaskState::Failed | TaskState::Rejected => Self::Ended,
        }
    }
}

/// The columns by status, left to right.
const STATUS_COLUMNS: [(Stage, &str, Text); 5] = [
    (Stage::You, "you", text::WAITING_FOR_YOU),
    (Stage::Queued, "queued", text::BOARD_QUEUED),
    (Stage::Active, "active", text::TASK_FILTER_ACTIVE),
    (Stage::Waiting, "waiting", text::TASK_FILTER_WAITING),
    (Stage::Ended, "ended", text::BOARD_ENDED),
];

/// Whether a task shows: the work of archived projects is hidden.
pub(super) fn visible(store: &Store, task: &TaskView) -> bool {
    task.project
        .as_deref()
        .and_then(|slug| store.project(slug))
        .is_none_or(|project| !project.archived)
}

/// When a closed task ended.
pub(super) fn ended(task: &TaskView) -> Timestamp {
    task.finished.unwrap_or(task.updated)
}

/// The order of the tasks of one column.
fn order(a: &TaskView, b: &TaskView) -> Ordering {
    let stage = Stage::from(a.state);
    stage.cmp(&b.state.into()).then_with(|| match stage {
        Stage::You => a.created.cmp(&b.created),
        Stage::Active => (a.started, a.created).cmp(&(b.started, b.created)),
        Stage::Waiting | Stage::Queued => (a.priority, a.created).cmp(&(b.priority, b.created)),
        Stage::Ended => Reverse(ended(a)).cmp(&Reverse(ended(b))),
    })
}

/// One column as the data has it.
struct Spec<'a> {
    /// Unique among the columns of both groupings.
    key: String,
    title: &'a str,
    /// The project of a column by project; `Some(None)` is the work without one.
    project: Option<Option<&'a Project>>,
    tasks: Vec<&'a TaskView>,
    /// Whether ended tasks are left to the list.
    more: bool,
}

impl<'a> Spec<'a> {
    fn new(key: String, title: &'a str, project: Option<Option<&'a Project>>) -> Self {
        Self {
            key,
            title,
            project,
            tasks: Vec::new(),
            more: false,
        }
    }

    /// Takes `task` in, or notes that the list has one more.
    fn take(&mut self, task: &'a TaskView, now: Timestamp) {
        if task.state.closed() && seconds_since(now, ended(task)) >= ENDED_SECS {
            self.more = true;
        } else {
            self.tasks.push(task);
        }
    }
}

/// The columns of the board of `project`, or of the overview's in `grouping`.
fn columns<'a>(ctx: &Ctx<'a>, project: Option<&str>, grouping: Grouping) -> Vec<Spec<'a>> {
    let store = ctx.store;
    let tasks = store.status.tasks.iter().filter(|task| match project {
        Some(slug) => task.project.as_deref() == Some(slug),
        None => visible(store, task),
    });
    let capped = store
        .status
        .tasks
        .iter()
        .filter(|task| task.state.closed())
        .count()
        >= CLOSED_IN_STATUS;
    let mut columns: Vec<Spec> = match grouping {
        Grouping::Status => STATUS_COLUMNS
            .iter()
            .map(|&(_, key, title)| Spec::new(key.to_owned(), title.get(), None))
            .collect(),
        Grouping::Project => {
            let groups = state::sidebar(&store.status, &store.projects);
            groups
                .iter()
                .filter_map(|group| group.project)
                .map(Some)
                .chain([None])
                .map(|project| {
                    Spec::new(
                        format!(
                            "p-{}",
                            project.map_or(state::UNGROUPED, |p| p.slug.as_str())
                        ),
                        project.map_or(text::UNGROUPED.get(), |p| p.name.as_str()),
                        Some(project),
                    )
                })
                .collect()
        }
    };
    for task in tasks {
        let at = match grouping {
            Grouping::Status => STATUS_COLUMNS
                .iter()
                .position(|&(stage, ..)| stage == task.state.into()),
            Grouping::Project => {
                let slug = task.project.as_deref();
                // The last column takes what belongs to no project.
                columns
                    .iter()
                    .position(|column| column.project.flatten().map(|p| p.slug.as_str()) == slug)
                    .or_else(|| columns.len().checked_sub(1))
            }
        };
        if let Some(column) = at.and_then(|at| columns.get_mut(at)) {
            column.take(task, ctx.now);
        }
    }
    for column in &mut columns {
        column.tasks.sort_by(|a, b| order(a, b));
        let holds_ended = match column.project {
            Some(_) => column.tasks.iter().any(|task| task.state.closed()),
            None => column.key == "ended",
        };
        column.more |= capped && holds_ended;
    }
    columns
}

/// The mouse on a card of a board by project.
#[derive(Default)]
struct Hand {
    /// The task under the pressed button, and where it was pressed.
    pressed: Option<(String, f32, f32)>,
    /// The task being dragged, and the slug of the column it is from.
    held: Option<(String, Option<String>)>,
}

struct Column {
    name: NodeId,
    dot: Option<NodeId>,
    count: NodeId,
    list: NodeId,
    cards: Keyed<TaskCard>,
    empty: NodeId,
    more: NodeId,
}

struct TaskCard {
    /// The state's dot, in a column that mixes states.
    state: Option<NodeId>,
    /// The project's dot and name, in a column that mixes projects.
    project: Option<(NodeId, NodeId)>,
    title: NodeId,
    who: NodeId,
    when: NodeId,
    step: NodeId,
}

impl TaskCard {
    fn update(&self, doc: &mut Document, ctx: &Ctx, zone: &TimeZone, task: &TaskView) {
        let store = ctx.store;
        if let Some(dot) = self.state {
            set_state_dot(doc, dot, Dot::from(task.state));
            doc.set_attr(dot, "aria-label", state_word(task));
        }
        if let Some((dot, name)) = self.project {
            let project = task.project.as_deref().and_then(|slug| store.project(slug));
            set_project_color(doc, dot, project.map(|p| p.color));
            doc.set_text(
                name,
                project.map_or(text::UNGROUPED.get(), |p| p.name.as_str()),
            );
        }
        doc.set_text(self.title, &task.title);
        let member = member_name(store, &task.member);
        match &task.runtime {
            Some(runtime) => doc.set_text(
                self.who,
                &format!("{member} · {}", runtime_name(store, runtime)),
            ),
            None => doc.set_text(self.who, member),
        }
        doc.set_text(self.when, &when(ctx.now, task, zone));
        let step = task
            .activity
            .as_ref()
            .filter(|_| task.state == TaskState::Active)
            .map(|activity| activity.step.as_str());
        doc.set_attr(self.step, "hidden", step.is_none());
        doc.set_text(self.step, step.unwrap_or_default());
    }
}

/// A card of the task `id`: a button that opens it.
fn build_card(
    doc: &mut Document,
    link: &Link,
    id: &str,
    by_project: bool,
    mixed: bool,
) -> (NodeId, TaskCard) {
    let node = doc.create(Tag::Button);
    doc.add_class(node, "board-card");
    doc.set_attr(node, "id", format!("board-{id}"));
    doc.set_attr(node, "type", "button");
    let title = element(doc, node, Tag::Span, "board-title");
    let line = element(doc, node, Tag::Span, "board-line");
    let state = by_project.then(|| state_dot(doc, line, Dot::Queued));
    let project = (!by_project && mixed).then(|| {
        let dot = project_dot(doc, line, None);
        (dot, element(doc, line, Tag::Span, "board-project"))
    });
    let who = element(doc, line, Tag::Span, "board-who");
    let foot = element(doc, node, Tag::Span, "board-line");
    let when = element(doc, foot, Tag::Span, "board-when");
    let step = element(doc, foot, Tag::Span, "board-step");
    let (link, page) = (link.clone(), Page::Task(id.to_owned()));
    doc.on(node, EventKind::Click, move |doc, ev| {
        link.go(doc, ev, Intent::Open(page.clone()));
    });
    let card = TaskCard {
        state,
        project,
        title,
        who,
        when,
        step,
    };
    (node, card)
}

/// Lets the mouse drag the card `node` of the task `id` out of the column of
/// the project `from`. A finger scrolls the board instead.
fn draggable(
    doc: &mut Document,
    node: NodeId,
    id: &str,
    from: Option<&str>,
    hand: &Rc<RefCell<Hand>>,
) {
    let (held, task) = (hand.clone(), id.to_owned());
    doc.on(node, EventKind::PointerDown, move |doc, ev| {
        if ev.button == PointerButton::Primary && ev.pointer.kind == PointerType::Mouse {
            held.borrow_mut().pressed = Some((task.clone(), ev.x, ev.y));
            doc.set_pointer_capture(node);
        }
    });
    let (held, from) = (hand.clone(), from.map(str::to_owned));
    doc.on(node, EventKind::PointerMove, move |doc, ev| {
        let task = {
            let mut hand = held.borrow_mut();
            let moved = hand
                .pressed
                .as_ref()
                .is_some_and(|&(_, x, y)| (ev.x - x).hypot(ev.y - y) > DRAG_START);
            if !moved {
                return;
            }
            let Some((task, ..)) = hand.pressed.take() else {
                return;
            };
            hand.held = Some((task.clone(), from.clone()));
            task
        };
        ev.prevent();
        doc.add_class(node, "dragging");
        let data = DragData {
            text: Some(task),
            ..DragData::default()
        };
        // A card has nothing to give other programs: the drag stays inside.
        doc.start_drag(data, None, DragOps::MOVE);
        doc.drag_inside();
    });
    for kind in [EventKind::PointerUp, EventKind::PointerCancel] {
        let held = hand.clone();
        doc.on(node, kind, move |_, _| {
            held.borrow_mut().pressed = None;
        });
    }
    let held = hand.clone();
    doc.on(node, EventKind::DragEnd, move |doc, _| {
        held.borrow_mut().held = None;
        doc.remove_class(node, "dragging");
    });
}

fn move_task(doc: &mut Document, link: &Link, id: String, project: Option<String>) {
    let op = Op::MoveTask { id, project };
    link.send(doc, Intent::Ask(Box::new(Command::Act(op))));
}

/// Lets the column `node` of the project `to`, named `name`, take a dragged
/// card: the task moves there.
fn droppable(
    doc: &mut Document,
    node: NodeId,
    to: Option<&str>,
    name: &str,
    link: &Link,
    hand: &Rc<RefCell<Hand>>,
) {
    let to = to.map(str::to_owned);
    for kind in [EventKind::DragEnter, EventKind::DragOver] {
        let (held, to) = (hand.clone(), to.clone());
        doc.on(node, kind, move |doc, ev| {
            if held
                .borrow()
                .held
                .as_ref()
                .is_some_and(|(_, from)| *from != to)
            {
                ev.set_drop_operation(Some(DropOp::Move));
                doc.add_class(node, "drop");
            }
        });
    }
    doc.on(node, EventKind::DragLeave, move |doc, _| {
        doc.remove_class(node, "drop");
    });
    let (held, link, name) = (hand.clone(), link.clone(), name.to_owned());
    doc.on(node, EventKind::Drop, move |doc, _| {
        doc.remove_class(node, "drop");
        let Some((id, from)) = held.borrow_mut().held.take() else {
            return;
        };
        move_task(doc, &link, id.clone(), to.clone());
        let link = link.clone();
        toast_action(
            doc,
            ToastLevel::Info,
            &text::moved_to(&name),
            "",
            text::TASK_UNDO.get(),
            "",
            move |doc| move_task(doc, &link, id.clone(), from.clone()),
        );
    });
}

/// The cards of the board, column by column, as they stand.
fn grid(doc: &Document, columns: NodeId) -> Vec<Vec<NodeId>> {
    doc.children(columns)
        .iter()
        .filter_map(|&column| {
            let &scroll = doc.children(column).get(1)?;
            let &list = doc.children(scroll).first()?;
            Some(doc.children(list).to_vec())
        })
        .collect()
}

/// Arrows move between cards and columns; from the board itself they take the
/// first card.
fn arrows(doc: &mut Document, columns: NodeId) {
    doc.on(columns, EventKind::KeyDown, move |doc, ev| {
        if ev.mods.primary || ev.mods.secondary || ev.mods.alt {
            return;
        }
        let (across, down) = match ev.key {
            Some(Key::Left) => (true, false),
            Some(Key::Right) => (true, true),
            Some(Key::Up) => (false, false),
            Some(Key::Down) => (false, true),
            _ => return,
        };
        let grid = grid(doc, columns);
        let at = grid.iter().enumerate().find_map(|(column, cards)| {
            let row = cards.iter().position(|&card| card == ev.target)?;
            Some((column, row))
        });
        let next = match at {
            None if ev.target == columns => grid.iter().find_map(|cards| cards.first()),
            None => return,
            Some((column, row)) if across => {
                let beside = |cards: &&Vec<NodeId>| !cards.is_empty();
                let cards = if down {
                    grid[column + 1..].iter().find(beside)
                } else {
                    grid[..column].iter().rev().find(beside)
                };
                cards.and_then(|cards| cards.get(row).or_else(|| cards.last()))
            }
            Some((column, row)) => {
                let row = if down {
                    Some(row + 1)
                } else {
                    row.checked_sub(1)
                };
                row.and_then(|row| grid[column].get(row))
            }
        };
        ev.prevent();
        if let Some(&next) = next {
            doc.focus(next);
            doc.scroll_into_view(next, ScrollBlock::Nearest);
        }
    });
}

/// The switch of the overview's board between its groupings.
fn grouping_switch(doc: &mut Document, parent: NodeId, link: &Link, grouping: Grouping) {
    let segmented = Segmented::default()
        .class("mode-seg sm board-group")
        .option("status", text::BOARD_BY_STATUS.get())
        .option("project", text::BOARD_BY_PROJECT.get())
        .value(match grouping {
            Grouping::Status => "status",
            Grouping::Project => "project",
        });
    let node = doc.mount_component::<Segmented>(parent, segmented);
    doc.set_attr(node, "id", "board-group");
    let link = link.clone();
    doc.on_action::<SegmentedAction>(node, move |doc, action| {
        let SegmentedAction::Select(value) = action;
        let grouping = if value == "project" {
            Grouping::Project
        } else {
            Grouping::Status
        };
        link.send(doc, Intent::Group(grouping));
        true
    });
}

pub struct Board {
    link: Link,
    /// The project of the board; none is the overview's.
    project: Option<String>,
    /// Holds the grouping switch of the overview's board.
    tools: NodeId,
    switched: bool,
    loading: NodeId,
    state: StateView,
    columns_node: NodeId,
    columns: Keyed<Column>,
    hand: Rc<RefCell<Hand>>,
}

impl Board {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, project: Option<&str>) -> Self {
        let root = element(doc, parent, Tag::Div, "board");
        doc.set_attr(root, "id", "board");
        let tools = element(doc, root, Tag::Div, "board-tools");
        doc.set_attr(tools, "hidden", project.is_some());
        let loading = element(doc, root, Tag::Div, "board-loading");
        let state = StateView::mount(doc, loading);
        let columns_node = element(doc, root, Tag::Div, "board-columns");
        doc.set_attr(columns_node, "id", "board-columns");
        // Focusable, so that the arrows reach the cards right away.
        doc.set_attr(columns_node, "tabindex", "-1");
        arrows(doc, columns_node);
        if doc.focused().is_none() {
            doc.focus(columns_node);
        }
        Self {
            link: link.clone(),
            project: project.map(str::to_owned),
            tools,
            switched: false,
            loading,
            state,
            columns_node,
            columns: Keyed::default(),
            hand: Rc::default(),
        }
    }
}

impl View for Board {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, _changes: Changes) {
        let loaded = ctx.store.loaded(Changes::STATUS);
        doc.set_attr(self.loading, "hidden", loaded);
        doc.set_attr(self.columns_node, "hidden", !loaded);
        if !loaded {
            self.state.show(doc, Shown::Loading);
            return;
        }
        let grouping = match self.project {
            Some(_) => Grouping::Status,
            None => ctx.grouping,
        };
        // Only the switch changes the grouping, so it is built once.
        if self.project.is_none() && !self.switched {
            grouping_switch(doc, self.tools, &self.link, grouping);
            self.switched = true;
        }

        let columns = columns(ctx, self.project.as_deref(), grouping);
        let zone = ctx.store.time_zone();
        let (link, hand, project) = (&self.link, &self.hand, self.project.as_deref());
        self.columns.sync(
            doc,
            self.columns_node,
            &columns,
            |column| column.key.as_str(),
            |doc, column| build_column(doc, link, hand, project, column),
            |doc, _, held, column| {
                if let (Some(dot), Some(owner)) = (held.dot, column.project) {
                    set_project_color(doc, dot, owner.map(|p| p.color));
                }
                doc.set_text(held.name, column.title);
                doc.set_text(held.count, &column.tasks.len().to_string());
                doc.set_attr(held.empty, "hidden", !column.tasks.is_empty());
                doc.set_attr(held.more, "hidden", !column.more);
                held.cards.sync(
                    doc,
                    held.list,
                    &column.tasks,
                    |task| task.id.as_str(),
                    |doc, task| {
                        let by_project = column.project.is_some();
                        let (node, card) =
                            build_card(doc, link, &task.id, by_project, project.is_none());
                        if let Some(owner) = column.project {
                            draggable(doc, node, &task.id, owner.map(|p| p.slug.as_str()), hand);
                        }
                        (node, card)
                    },
                    |doc, _, card, task| card.update(doc, ctx, &zone, task),
                );
            },
        );
    }
}

fn build_column(
    doc: &mut Document,
    link: &Link,
    hand: &Rc<RefCell<Hand>>,
    project: Option<&str>,
    column: &Spec,
) -> (NodeId, Column) {
    let node = doc.create(Tag::Section);
    doc.add_class(node, "board-col");
    doc.set_attr(node, "id", format!("col-{}", column.key));
    let head = element(doc, node, Tag::Header, "board-head");
    let dot = column.project.map(|_| project_dot(doc, head, None));
    let name = element(doc, head, Tag::H2, "board-name");
    let count = element(doc, head, Tag::Span, "board-count");
    let scroll = element(doc, node, Tag::Div, "board-scroll");
    let list = element(doc, scroll, Tag::Div, "board-cards");
    let empty = text_element(doc, scroll, Tag::P, "board-empty", text::BOARD_EMPTY.get());
    let more = doc.mount_component::<Button>(
        scroll,
        Button::default()
            .label(text::BOARD_SEE_ALL.get())
            .quiet(true)
            .sm(true),
    );
    doc.add_class(more, "board-more");

    let of = match column.project {
        Some(owner) => owner.map(|p| p.slug.as_str()),
        None => project,
    };
    let page = of.map_or(Page::Overview(Mode::List), |slug| {
        Page::Project(slug.to_owned(), Mode::List)
    });
    let handle = link.clone();
    doc.on(more, EventKind::Click, move |doc, _| {
        handle.send(doc, Intent::Open(page.clone()));
    });
    if column.project.is_some() {
        droppable(doc, node, of, column.title, link, hand);
    }

    let held = Column {
        name,
        dot,
        count,
        list,
        cards: Keyed::default(),
        empty,
        more,
    };
    (node, held)
}

#[cfg(test)]
mod tests {
    use brayer::{harness::Session, prelude::*};

    use crate::{
        Niuma,
        feed::testing::{node, open, run, shown, text_of},
        text,
    };

    /// Whether the card of task `id` stands in the column `column`.
    fn stands_in(session: &mut Session<Niuma>, id: &str, column: &str) -> bool {
        let card = node(session, &format!("board-{id}"));
        let column = node(session, &format!("col-{column}"));
        session
            .app()
            .ui()
            .ancestors(card)
            .any(|node| node == column)
    }

    fn exists(session: &mut Session<Niuma>, id: &str) -> bool {
        session.app().ui().get_element_by_id(id).is_some()
    }

    fn unread(session: &mut Session<Niuma>, id: &str) -> bool {
        let row = node(session, id);
        session.app().ui().has_class(row, "unread")
    }

    #[test]
    fn switching_views_keeps_the_project_and_back_returns_to_the_former_view() {
        let mut session = open(900.0);
        run(&mut session, &["click \"#project-tern\"", "wait 300"]);
        let project = text_of(&mut session, "page-title");

        run(&mut session, &["click \"#view-switch [data-m=board]\""]);
        assert_eq!(text_of(&mut session, "page-title"), project);
        assert!(stands_in(&mut session, "T-0012", "active"));
        assert!(
            !exists(&mut session, "board-T-0022"),
            "another project's task stays out"
        );
        run(
            &mut session,
            &["click \"#view-switch [data-m=list]\"", "wait 300"],
        );
        assert_eq!(text_of(&mut session, "page-title"), project);
        assert!(shown(&mut session, "task-T-0012"));
        assert!(!exists(&mut session, "task-T-0022"));

        run(&mut session, &["click \"#nav-back\""]);
        assert!(exists(&mut session, "board-T-0012"));
        assert!(!exists(&mut session, "task-list"));
        run(&mut session, &["click \"#nav-back\""]);
        assert!(shown(&mut session, "composer-input"));
        assert!(!exists(&mut session, "board-columns"));

        // The arrows go on in the switch of the page each of them opened.
        run(
            &mut session,
            &[
                "click \"#view-switch [data-m=main]\"",
                "key Right",
                "key Right",
                "wait 300",
            ],
        );
        assert!(shown(&mut session, "task-T-0012"));
    }

    #[test]
    fn the_overview_and_each_project_open_in_the_view_they_were_left_in() {
        let mut session = open(900.0);
        run(&mut session, &["key cmd+3", "wait 300"]);
        run(&mut session, &["click \"#project-tern\"", "key cmd+2"]);

        run(&mut session, &["click \"#nav-overview\"", "wait 300"]);
        assert!(exists(&mut session, "task-list"));
        run(&mut session, &["click \"#project-tern\""]);
        assert!(exists(&mut session, "board-columns"));
        run(&mut session, &["click \"#project-shop\""]);
        assert!(
            exists(&mut session, "composer-input"),
            "a project not switched yet opens its channel"
        );

        run(&mut session, &["key cmd+1", "click \"#nav-overview\""]);
        run(&mut session, &["key cmd+1"]);
        assert!(exists(&mut session, "overview-waiting"));
    }

    #[test]
    fn each_status_lands_in_its_column() {
        let mut session = open(900.0);
        run(&mut session, &["key cmd+2", "wait 300"]);
        for (column, tasks) in [
            ("you", &["T-0016", "T-0021", "T-0024"][..]),
            ("queued", &["T-0040", "T-0023", "T-0031", "T-0014"]),
            ("active", &["T-0012", "T-0013", "T-0022"]),
            ("waiting", &["T-0015"]),
            ("ended", &["T-0009", "T-0007", "T-0018", "T-0020", "T-0030"]),
        ] {
            for task in tasks {
                assert!(
                    stands_in(&mut session, task, column),
                    "{task} belongs in {column}"
                );
            }
        }
        assert!(
            !exists(&mut session, "board-T-0002"),
            "an archived project's task is hidden"
        );
    }

    #[test]
    fn grouping_by_project_puts_each_task_under_its_project_and_stays() {
        let mut session = open(900.0);
        run(
            &mut session,
            &["key cmd+2", "click \"#board-group [data-m=project]\""],
        );
        for (task, column) in [
            ("T-0012", "p-tern"),
            ("T-0021", "p-shop"),
            ("T-0030", "p-docs"),
            ("T-0040", "p-_none"),
        ] {
            assert!(
                stands_in(&mut session, task, column),
                "{task} belongs in {column}"
            );
        }

        run(
            &mut session,
            &["click \"#nav-chat\"", "click \"#nav-overview\""],
        );
        assert!(stands_in(&mut session, "T-0012", "p-tern"));
    }

    #[test]
    fn a_card_dragged_to_another_project_moves_its_task() {
        let mut session = open(900.0);
        run(
            &mut session,
            &["key cmd+2", "click \"#board-group [data-m=project]\""],
        );
        run(
            &mut session,
            &[
                "hover \"#board-T-0012\"",
                "down",
                "hover \"#col-p-shop .board-head\"",
                "hover \"#col-p-shop .board-count\"",
                "up",
                "wait 300",
            ],
        );
        assert!(stands_in(&mut session, "T-0012", "p-shop"));
        assert_eq!(
            text_of(&mut session, "page-title"),
            text::OVERVIEW.get(),
            "a drag is not a click"
        );
    }

    #[test]
    fn arrows_move_between_cards_and_columns_and_enter_opens_one() {
        let mut session = open(900.0);
        run(&mut session, &["key cmd+2", "wait 300"]);
        run(&mut session, &["key Down", "key Right"]);
        let focused = session.app().ui().focused().expect("a card has the focus");
        let queued = node(&mut session, "col-queued");
        assert!(
            session
                .app()
                .ui()
                .ancestors(focused)
                .any(|node| node == queued)
        );

        run(&mut session, &["key Left", "key Enter", "wait 300"]);
        assert_eq!(text_of(&mut session, "page-title"), "结算页优惠券叠加算错");
    }

    #[test]
    fn an_unread_message_marks_the_team_chat_until_it_is_opened() {
        let mut session = open(900.0);
        assert!(unread(&mut session, "nav-chat"));
        run(&mut session, &["click \"#nav-chat\"", "wait 300"]);
        assert_eq!(text_of(&mut session, "page-title"), text::TEAM_CHAT.get());
        assert!(!unread(&mut session, "nav-chat"));
        run(&mut session, &["click \"#nav-overview\""]);
        assert!(!unread(&mut session, "nav-chat"));
    }
}
