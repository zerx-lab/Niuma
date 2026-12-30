//! The list view of the overview and of a project, every task or one project's,
//! and [`TaskRow`], a task as lists show it.

use std::{cell::RefCell, rc::Rc};

use brayer::{
    icons::Icon,
    kit::{
        Button, FieldAction, Segmented, SegmentedAction, Select, SelectAction, SelectOption,
        TextField,
    },
    ui::{Document, EventKind, Key, NodeId, ScrollBlock, Tag},
};
use jiff::{Timestamp, tz::TimeZone};
use niuma_core::{TaskState, TaskView};

use super::{Ctx, Page, TASKS_PAGE, View};
use crate::{
    shell::{Intent, Link},
    state::{Changes, Command, Store, TaskQuery},
    text::{self, Text},
    ui::{
        Dot, Keyed, Shown, StateView, element, hold_text, project_dot, relative_time,
        seconds_since, set_project_color, set_state_dot, state_dot, state_word,
    },
};

/// The segments of the state filter after `全部`.
const STATES: [(TaskState, Text); 8] = [
    (TaskState::Active, text::TASK_FILTER_ACTIVE),
    (TaskState::Inbox, text::QUEUED),
    (TaskState::Waiting, text::TASK_FILTER_WAITING),
    (TaskState::Blocked, text::TASK_FILTER_BLOCKED),
    (TaskState::Proposed, text::TASK_FILTER_PROPOSED),
    (TaskState::Done, text::DONE),
    (TaskState::Failed, text::FAILED_TASK),
    (TaskState::Rejected, text::REJECTED),
];
/// The value of the project filter that takes every project; no slug has `*`.
const ANY_PROJECT: &str = "*";
/// How long the search field is quiet before it asks.
const SEARCH_MS: f64 = 250.0;
/// How close to its end the list is scrolled when the next page is asked for.
const NEAR_END: f32 = 200.0;
/// The window width under which `shell.css` makes the sidebar a drawer.
const NARROW: f32 = 760.0;

/// A member's name, or its id when the status does not have it.
pub(super) fn member_name<'a>(store: &'a Store, id: &'a str) -> &'a str {
    store
        .status
        .members
        .iter()
        .find(|member| member.id == id)
        .map_or(id, |member| member.name.as_str())
}

/// A runtime's name, or its id when the status does not have it.
pub(super) fn runtime_name<'a>(store: &'a Store, id: &'a str) -> &'a str {
    store
        .status
        .runtimes
        .iter()
        .find(|runtime| runtime.id == id)
        .map_or(id, |runtime| runtime.name.as_str())
}

/// A task as lists show it: a button that opens it.
pub struct TaskRow {
    dot: NodeId,
    project: NodeId,
    title: NodeId,
    who: NodeId,
    when: NodeId,
}

impl TaskRow {
    /// A detached row of the task `id`.
    pub fn build(doc: &mut Document, link: &Link, id: &str) -> (NodeId, Self) {
        let node = doc.create(Tag::Button);
        doc.add_class(node, "task-row");
        doc.set_attr(node, "id", format!("task-{id}"));
        doc.set_attr(node, "type", "button");
        let dot = state_dot(doc, node, Dot::Queued);
        let main = element(doc, node, Tag::Span, "task-row-main");
        let project = project_dot(doc, main, None);
        let title = element(doc, main, Tag::Span, "task-row-title");
        let who = element(doc, node, Tag::Span, "task-row-who");
        let when = element(doc, node, Tag::Span, "task-row-when");
        let link = link.clone();
        let id = id.to_owned();
        doc.on(node, EventKind::Click, move |doc, _| {
            link.send(doc, Intent::Open(Page::Task(id.clone())));
        });
        let row = Self {
            dot,
            project,
            title,
            who,
            when,
        };
        (node, row)
    }

    /// Shows `task`; `mixed` is a list of several projects, whose rows carry
    /// their project's dot.
    pub fn update(&mut self, doc: &mut Document, ctx: &Ctx, task: &TaskView, mixed: bool) {
        let store = ctx.store;
        set_state_dot(doc, self.dot, Dot::from(task.state));
        doc.set_attr(self.dot, "aria-label", state_word(task));
        let project = task.project.as_deref().and_then(|slug| store.project(slug));
        set_project_color(doc, self.project, project.map(|p| p.color));
        doc.set_attr(self.project, "hidden", !mixed);
        if mixed {
            let name = project.map_or_else(|| text::UNGROUPED.get().to_owned(), |p| p.name.clone());
            doc.set_attr(self.project, "title", name);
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
        doc.set_text(self.when, &when(ctx.now, task, &store.time_zone()));
    }
}

/// How long a task has run, when it ended, or why it waits.
pub(super) fn when(now: Timestamp, task: &TaskView, zone: &TimeZone) -> String {
    let ended = || relative_time(now, task.finished.unwrap_or(task.updated));
    match task.state {
        TaskState::Active => {
            text::duration(seconds_since(now, task.started.unwrap_or(task.updated)))
        }
        TaskState::Inbox => task.hold.as_ref().map_or_else(
            || text::QUEUED.get().to_owned(),
            |hold| hold_text(hold, zone),
        ),
        TaskState::Waiting => task.wait.as_ref().map_or_else(
            || text::WAITING.get().to_owned(),
            |wait| text::waiting_on(&wait.on),
        ),
        TaskState::Proposed => text::PROPOSED.get().to_owned(),
        TaskState::Blocked => text::BLOCKED.get().to_owned(),
        TaskState::Done => ended(),
        TaskState::Failed | TaskState::Rejected => format!("{} · {}", state_word(task), ended()),
    }
}

/// What the page asks for and what of it is on screen; the handlers change it.
#[derive(Default)]
struct Asked {
    query: TaskQuery,
    /// Where the page after the ones on screen starts.
    cursor: Option<String>,
    /// The cursor already asked for.
    requested: Option<String>,
    /// The ids of the rows, in order.
    shown: Vec<String>,
    selected: Option<String>,
}

fn load(doc: &mut Document, link: &Link, asked: &RefCell<Asked>) {
    let query = {
        let mut asked = asked.borrow_mut();
        asked.cursor = None;
        asked.requested = None;
        asked.query.clone()
    };
    link.send(doc, Intent::Ask(Box::new(Command::LoadTasks(query))));
}

/// Asks for the next page once.
fn load_more(doc: &mut Document, link: &Link, asked: &RefCell<Asked>) {
    let query = {
        let mut asked = asked.borrow_mut();
        let asked = &mut *asked;
        if asked.cursor.is_none() || asked.cursor == asked.requested {
            return;
        }
        asked.requested.clone_from(&asked.cursor);
        TaskQuery {
            before: asked.cursor.clone(),
            ..asked.query.clone()
        }
    };
    link.send(doc, Intent::Ask(Box::new(Command::LoadTasks(query))));
}

/// Marks the selected row among the rows of `list`.
fn paint_selection(doc: &mut Document, list: NodeId, asked: &Asked) {
    for (at, id) in asked.shown.iter().enumerate() {
        let Some(&row) = doc.children(list).get(at) else {
            break;
        };
        let on = asked.selected.as_deref() == Some(id.as_str());
        doc.toggle_class(row, "sel", on);
        if on {
            doc.set_attr(row, "aria-current", "true");
        } else {
            doc.remove_attr(row, "aria-current");
        }
    }
}

fn open(doc: &mut Document, link: &Link, asked: &RefCell<Asked>) {
    let id = {
        let asked = asked.borrow();
        asked
            .selected
            .clone()
            .or_else(|| asked.shown.first().cloned())
    };
    if let Some(id) = id {
        link.send(doc, Intent::Open(Page::Task(id)));
    }
}

/// Whether a task the status brought belongs to what `query` asks for.
fn matches(query: &TaskQuery, task: &TaskView) -> bool {
    query
        .project
        .as_deref()
        .is_none_or(|p| task.project.as_deref().unwrap_or("") == p)
        && query.state.is_none_or(|state| task.state == state)
        && (task.title.contains(&query.q) || task.id.contains(&query.q))
}

fn task_key<'a>(task: &'a &TaskView) -> &'a str {
    &task.id
}

pub struct Tasks {
    link: Link,
    /// The project of the page; none lists every task and offers a filter.
    project: Option<String>,
    asked: Rc<RefCell<Asked>>,
    filter: Option<NodeId>,
    options: Vec<(String, String)>,
    list: NodeId,
    rows: Keyed<TaskRow>,
    empty: NodeId,
    state: StateView,
    more: NodeId,
    /// When the first answer showed: tasks created since are listed on top.
    since: Option<Timestamp>,
}

impl Tasks {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, project: Option<&str>) -> Self {
        let asked = Rc::new(RefCell::new(Asked {
            query: TaskQuery {
                project: project.map(str::to_owned),
                limit: TASKS_PAGE,
                ..TaskQuery::default()
            },
            ..Asked::default()
        }));
        let root = element(doc, parent, Tag::Div, "tasks-page");
        let tools = element(doc, root, Tag::Div, "tasks-tools");

        let search = doc.mount_component::<TextField>(
            tools,
            TextField::default()
                .label(text::TASK_SEARCH.get())
                .placeholder(text::TASK_SEARCH.get())
                .icon(Icon::Search)
                .clearable(true)
                .sm(true),
        );
        doc.add_class(search, "tasks-search");
        let input = doc
            .component_state::<TextField>(search)
            .expect("the field was just mounted")
            .field()
            .input;
        doc.set_attr(input, "id", "task-search");

        let filter = project.is_none().then(|| {
            let select = doc.mount_component::<Select>(
                tools,
                Select::default().label(text::PROJECT.get()).sm(true),
            );
            doc.set_attr(select, "id", "task-filter-project");
            select
        });

        let states = element(doc, tools, Tag::Div, "tasks-states");
        let all: Segmented = Segmented::default()
            .class("mode-seg sm")
            .option("all", text::TASK_ALL.get())
            .value("all");
        let segmented = STATES.iter().fold(all, |segmented, &(state, label)| {
            segmented.option(state.as_str(), label.get())
        });
        let segmented = doc.mount_component::<Segmented>(states, segmented);
        doc.set_attr(segmented, "id", "task-states");

        let scroller = element(doc, root, Tag::Div, "tasks-scroll");
        let list = element(doc, scroller, Tag::Div, "task-rows");
        doc.set_attr(list, "id", "task-list");
        let empty = element(doc, scroller, Tag::Div, "tasks-empty");
        doc.set_attr(empty, "id", "tasks-empty");
        let state = StateView::mount(doc, empty);
        let more = element(doc, scroller, Tag::Div, "tasks-more");
        doc.set_attr(more, "hidden", true);
        let button = doc.mount_component::<Button>(
            more,
            Button::default()
                .label(text::TASK_LOAD_MORE.get())
                .quiet(true)
                .sm(true),
        );
        doc.set_attr(button, "id", "tasks-more");

        // Searching asks once the typing pauses: only the last wait counts.
        let typed = Rc::new(RefCell::new((0_u32, String::new())));
        let (handle_link, handle_asked) = (link.clone(), asked.clone());
        doc.on_action::<FieldAction>(search, move |doc, action| {
            match action {
                FieldAction::Input(value) => {
                    let turn = {
                        let mut typed = typed.borrow_mut();
                        typed.0 = typed.0.wrapping_add(1);
                        value.trim().clone_into(&mut typed.1);
                        typed.0
                    };
                    let (typed, link, asked) =
                        (typed.clone(), handle_link.clone(), handle_asked.clone());
                    doc.after_for(root, SEARCH_MS, move |doc| {
                        let typed = typed.borrow();
                        if typed.0 != turn || asked.borrow().query.q == typed.1 {
                            return;
                        }
                        asked.borrow_mut().query.q.clone_from(&typed.1);
                        doc.set_scroll(scroller, 0.0, 0.0);
                        load(doc, &link, &asked);
                    });
                }
                FieldAction::Submit(_) => open(doc, &handle_link, &handle_asked),
                FieldAction::Escape => {}
            }
            true
        });
        if let Some(filter) = filter {
            let (link, asked) = (link.clone(), asked.clone());
            doc.on_action::<SelectAction>(filter, move |doc, action| {
                let SelectAction::Change(value) = action;
                asked.borrow_mut().query.project = (value != ANY_PROJECT).then(|| value.clone());
                doc.set_scroll(scroller, 0.0, 0.0);
                load(doc, &link, &asked);
                true
            });
        }
        let (handle_link, handle_asked) = (link.clone(), asked.clone());
        doc.on_action::<SegmentedAction>(segmented, move |doc, action| {
            let SegmentedAction::Select(value) = action;
            handle_asked.borrow_mut().query.state = STATES
                .iter()
                .map(|&(state, _)| state)
                .find(|state| state.as_str() == value);
            doc.set_scroll(scroller, 0.0, 0.0);
            load(doc, &handle_link, &handle_asked);
            true
        });
        let (handle_link, handle_asked) = (link.clone(), asked.clone());
        doc.on(button, EventKind::Click, move |doc, _| {
            load_more(doc, &handle_link, &handle_asked);
        });
        let (handle_link, handle_asked) = (link.clone(), asked.clone());
        doc.on(scroller, EventKind::Scroll, move |doc, _| {
            if doc.max_scroll(scroller).y - doc.node(scroller).scroll.y < NEAR_END {
                load_more(doc, &handle_link, &handle_asked);
            }
        });
        // Up and down move through the rows from the search field or a row.
        let (handle_link, handle_asked) = (link.clone(), asked.clone());
        doc.on(root, EventKind::KeyDown, move |doc, ev| {
            let down = match ev.key {
                Some(Key::Down) => true,
                Some(Key::Up) => false,
                _ => return,
            };
            let on_row = doc.has_class(ev.target, "task-row");
            if ev.target != input && !on_row {
                return;
            }
            ev.prevent();
            let focused = on_row
                .then(|| doc.children(list).iter().position(|&row| row == ev.target))
                .flatten();
            let (row, end) = {
                let mut asked = handle_asked.borrow_mut();
                let at = focused.or_else(|| {
                    let selected = asked.selected.as_deref()?;
                    asked.shown.iter().position(|id| id == selected)
                });
                let Some(last) = asked.shown.len().checked_sub(1) else {
                    return;
                };
                let next = match at {
                    Some(at) if down => (at + 1).min(last),
                    Some(at) => at.saturating_sub(1),
                    None if down => 0,
                    None => last,
                };
                asked.selected = Some(asked.shown[next].clone());
                paint_selection(doc, list, &asked);
                (doc.children(list).get(next).copied(), next == last)
            };
            if let Some(row) = row {
                doc.scroll_into_view(row, ScrollBlock::Nearest);
                if on_row {
                    doc.focus(row);
                }
            }
            if down && end {
                load_more(doc, &handle_link, &handle_asked);
            }
        });
        // A keyboard user starts in the search; a phone would raise its keys.
        if doc.viewport.w >= NARROW {
            doc.focus(input);
        }

        Self {
            link: link.clone(),
            project: project.map(str::to_owned),
            asked,
            filter,
            options: Vec::new(),
            list,
            rows: Keyed::default(),
            empty,
            state,
            more,
            since: None,
        }
    }

    fn filter_options(&mut self, doc: &mut Document, store: &Store) {
        let Some(select) = self.filter else { return };
        let mut projects: Vec<_> = store.projects.iter().filter(|p| !p.archived).collect();
        projects.sort_by(|a, b| (a.order, &a.name, &a.slug).cmp(&(b.order, &b.name, &b.slug)));
        let mut options = vec![(
            ANY_PROJECT.to_owned(),
            text::TASK_ALL_PROJECTS.get().to_owned(),
        )];
        options.extend(projects.iter().map(|p| (p.slug.clone(), p.name.clone())));
        options.push((String::new(), text::UNGROUPED.get().to_owned()));
        if options == self.options {
            return;
        }
        Select::set_options(
            doc,
            select,
            options
                .iter()
                .map(|(value, label)| SelectOption::new(value.clone(), label.clone()))
                .collect(),
        );
        let value = self.asked.borrow().query.project.clone();
        Select::set_value(
            doc,
            select,
            Some(value.unwrap_or_else(|| ANY_PROJECT.to_owned())),
        );
        self.options = options;
    }
}

impl View for Tasks {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        let store = ctx.store;
        if changes.any(Changes::PROJECTS) || self.options.is_empty() {
            self.filter_options(doc, store);
        }

        let asked = self.asked.borrow();
        let held = store.tasks.as_ref().filter(|(held, ..)| {
            held.project == asked.query.project
                && held.state == asked.query.state
                && held.q == asked.query.q
        });
        // Until the answer arrives the rows of the last one stay.
        let Some((_, list, cursor)) = held else {
            if asked.shown.is_empty() {
                doc.set_attr(self.empty, "hidden", false);
                self.state.show(doc, Shown::Loading);
            }
            return;
        };
        let since = *self.since.get_or_insert(ctx.now);
        let latest = &store.status.tasks;
        let items: Vec<&TaskView> = latest
            .iter()
            .filter(|task| {
                task.created > since
                    && matches(&asked.query, task)
                    && !list.iter().any(|held| held.id == task.id)
            })
            .chain(list.iter().map(|task| {
                latest
                    .iter()
                    .find(|live| live.id == task.id && live.updated >= task.updated)
                    .unwrap_or(task)
            }))
            .collect();

        if items.is_empty() {
            let filtered = !asked.query.q.is_empty()
                || asked.query.state.is_some()
                || asked.query.project != self.project;
            let (title, body) = if filtered {
                (text::TASK_NO_MATCH.get(), text::TASK_NO_MATCH_HINT.get())
            } else {
                (text::NO_TASKS.get(), text::NO_TASKS_HINT.get())
            };
            self.state.show(
                doc,
                Shown::Message {
                    icon: if filtered { Icon::Search } else { Icon::Plus },
                    title: title.to_owned(),
                    body: body.to_owned(),
                },
            );
        }
        doc.set_attr(self.empty, "hidden", !items.is_empty());

        let mixed = asked.query.project.is_none();
        let link = &self.link;
        self.rows.sync(
            doc,
            self.list,
            &items,
            task_key,
            |doc, task| TaskRow::build(doc, link, &task.id),
            |doc, _, row, task| row.update(doc, ctx, task, mixed),
        );
        doc.set_attr(self.more, "hidden", cursor.is_none());
        drop(asked);

        let mut asked = self.asked.borrow_mut();
        asked.cursor.clone_from(cursor);
        if !asked
            .shown
            .iter()
            .map(String::as_str)
            .eq(items.iter().map(|task| task.id.as_str()))
        {
            asked.shown = items.iter().map(|task| task.id.clone()).collect();
        }
        if asked
            .selected
            .as_ref()
            .is_some_and(|id| !asked.shown.contains(id))
        {
            asked.selected = None;
        }
        paint_selection(doc, self.list, &asked);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use brayer::{
        harness::{Session, Viewport},
        prelude::Doc as _,
    };

    use crate::Niuma;

    fn open() -> Session<Niuma> {
        let mut session = Session::<Niuma>::new(vec!["--demo".to_owned()]).expect("a GPU");
        let viewport = Viewport {
            width: 1200.0,
            height: 760.0,
            scale: 1.0,
        };
        session
            .open("niuma", PathBuf::new(), viewport, false, "")
            .expect("boots");
        session
    }

    fn run(session: &mut Session<Niuma>, commands: &[&str]) {
        for command in commands {
            session.control(command).0.expect(command);
        }
    }

    /// The ids of the listed tasks, as they stand.
    fn listed(session: &mut Session<Niuma>) -> Vec<String> {
        let doc = session.app().ui();
        let list = doc.get_element_by_id("task-list").expect("the list");
        doc.children(list)
            .iter()
            .filter_map(|&row| doc.attr(row, "id").and_then(|id| id.text()))
            .map(|id| id.into_owned())
            .collect()
    }

    fn title(session: &mut Session<Niuma>) -> String {
        let doc = session.app().ui();
        let node = doc.get_element_by_id("page-title").expect("a header");
        doc.text_content(node)
    }

    #[test]
    fn searching_and_filtering_narrow_the_list_and_the_keys_open_a_row() {
        let mut session = open();
        run(&mut session, &["key cmd+3", "wait 300"]);
        assert!(listed(&mut session).len() > 10);

        run(
            &mut session,
            &["click \"#task-search\"", "type \"拖拽\"", "wait 400"],
        );
        assert_eq!(listed(&mut session), ["task-T-0012"]);

        run(
            &mut session,
            &[
                "key cmd+a",
                "key Backspace",
                "wait 400",
                "click \"#task-states [data-m=done]\"",
                "wait 300",
            ],
        );
        assert_eq!(
            listed(&mut session),
            ["task-T-0009", "task-T-0020", "task-T-0030", "task-T-0008"]
        );

        run(
            &mut session,
            &[
                "click \"#task-search\"",
                "key Down",
                "key Down",
                "key Enter",
                "wait 300",
            ],
        );
        assert_eq!(title(&mut session), "修复登录过期后白屏");
    }
}
