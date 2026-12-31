//! A task's page: where it stands and what can be done about it, its facts,
//! what happened on it so far, the card it waits on, and the composer, which
//! stays at the bottom. All but the facts and the composer scroll in one
//! column, which opens at what is to be answered or happened last.

mod timeline;
mod workspace;

use std::{cell::RefCell, rc::Rc};

use brayer::{
    icons::Icon,
    kit::{
        Button, Composer, ComposerAction, IconButton, Select, SelectAction, SelectOption,
        ToastLevel, toast_action, toast_level,
    },
    ui::{Document, EventKind, NodeId, Tag},
};
use jiff::{Timestamp, tz::TimeZone};
use niuma_core::{
    DecisionView, EventKind as Said, Hold, NewMessage, Op, Priority, Source, TaskState, TaskView,
    rest,
};

use self::{
    timeline::{Happened, Jump, Run, Timeline, split_body},
    workspace::Workspace,
};
use super::{
    Ctx, Page, View,
    tasks::{TaskRow, member_name, runtime_name},
};
use crate::{
    agent::{Agent, AgentLine},
    card::Card,
    compose::ComposeBox,
    follow::Follow,
    github::{Reference, references},
    markdown::Markdown,
    panels::{self, Panel},
    shell::{Intent, Link},
    state::{Changes, Command, Store},
    text,
    ui::{
        Dot, Header, Keyed, Shown, StateView, element, hold_text, page_header, project_dot,
        seconds_since, set_project_color, set_state_dot, state_dot, state_word, text_element,
    },
};

/// Under this width the facts stand in the column instead of beside it.
const NARROW: f32 = 742.0;

fn act(doc: &mut Document, link: &Link, op: Op) {
    link.send(doc, Intent::Ask(Box::new(Command::Act(op))));
}

/// `MM-DD HH:MM` in the owner's time zone.
fn stamp(time: Timestamp, zone: &TimeZone) -> String {
    let local = time.to_zoned_datetime(zone.clone());
    format!(
        "{:02}-{:02} {:02}:{:02}",
        local.month(),
        local.day(),
        local.hour(),
        local.minute()
    )
}

/// A part of the page with a heading, hidden until there is something in it.
fn section(doc: &mut Document, parent: NodeId, id: &'static str, heading: &str) -> NodeId {
    let node = element(doc, parent, Tag::Section, "task-section");
    doc.set_attr(node, "id", id);
    doc.set_attr(node, "hidden", true);
    text_element(doc, node, Tag::H2, "task-heading", heading);
    node
}

/// A button in a wrapper of its own, which is what hides it.
fn button(doc: &mut Document, parent: NodeId, id: &'static str, button: Button) -> [NodeId; 2] {
    let wrapper = element(doc, parent, Tag::Div, "task-slot");
    let node = doc.mount_component::<Button>(wrapper, button);
    doc.set_attr(node, "id", id);
    [wrapper, node]
}

fn select(doc: &mut Document, parent: NodeId, id: &'static str, select: Select) -> [NodeId; 2] {
    let wrapper = element(doc, parent, Tag::Div, "task-slot");
    let node = doc.mount_component::<Select>(wrapper, select);
    doc.set_attr(node, "id", id);
    [wrapper, node]
}

/// Gives the select at `node` these values and labels, when they changed.
fn set_options(
    doc: &mut Document,
    node: NodeId,
    held: &mut Vec<(String, String)>,
    options: Vec<(String, String)>,
) {
    if *held == options {
        return;
    }
    Select::set_options(
        doc,
        node,
        options
            .iter()
            .map(|(value, label)| SelectOption::new(value.clone(), label.clone()))
            .collect(),
    );
    *held = options;
}

fn choose(doc: &mut Document, node: NodeId, value: &str) {
    if Select::current(doc, node).as_deref() != Some(value) {
        Select::set_value(doc, node, Some(value.to_owned()));
    }
}

/// Whether `title` is too long for one line of the header, a wide character
/// counting as two.
fn cut_by_header(title: &str) -> bool {
    title
        .chars()
        .map(|c| if c.is_ascii() { 1 } else { 2 })
        .sum::<usize>()
        > 48
}

/// The state, in words why it is in it, and the way to start it during a rest.
struct Standing {
    dot: NodeId,
    word: NodeId,
    detail: NodeId,
    start: NodeId,
}

impl Standing {
    fn mount(doc: &mut Document, parent: NodeId, link: &Link, id: &str) -> Self {
        let row = element(doc, parent, Tag::Div, "task-standing");
        let dot = state_dot(doc, row, Dot::Queued);
        let word = element(doc, row, Tag::Span, "task-word");
        doc.set_attr(word, "id", "task-state");
        let detail = element(doc, row, Tag::Span, "task-why");
        doc.set_attr(detail, "id", "task-why");
        let [start, node] = button(
            doc,
            row,
            "task-start",
            Button::default().label(text::TASK_START_NOW.get()).sm(true),
        );
        doc.set_attr(node, "title", text::TASK_START_NOW_HINT.get());
        let (link, id) = (link.clone(), id.to_owned());
        doc.on(node, EventKind::Click, move |doc, _| {
            let id = id.clone();
            act(
                doc,
                &link,
                Op::SetPriority {
                    id,
                    priority: Priority::Urgent,
                },
            );
        });
        Self {
            dot,
            word,
            detail,
            start,
        }
    }

    fn draw(&self, doc: &mut Document, ctx: &Ctx, task: &TaskView) {
        let store = ctx.store;
        let zone = store.time_zone();
        set_state_dot(doc, self.dot, Dot::from(task.state));
        doc.set_text(self.word, state_word(task));
        let why = match task.state {
            TaskState::Active => task.activity.as_ref().map_or_else(String::new, |activity| {
                format!("{} · {}", text::task_step(activity.steps), activity.step)
            }),
            TaskState::Inbox => task.hold.as_ref().map_or_else(
                || text::TASK_STARTS_SOON.get().to_owned(),
                |hold| hold_text(hold, &zone),
            ),
            TaskState::Waiting => task.wait.as_ref().map_or_else(String::new, |wait| {
                let on = text::waiting_on(&wait.on);
                match wait.until {
                    Some(until) => {
                        format!("{on} · {}", text::task_look_again(&stamp(until, &zone)))
                    }
                    None => on,
                }
            }),
            TaskState::Proposed => text::TASK_WAITING_APPROVAL.get().to_owned(),
            TaskState::Blocked => text::TASK_WAITING_ANSWER.get().to_owned(),
            TaskState::Done | TaskState::Failed | TaskState::Rejected => {
                task.summary.clone().unwrap_or_default()
            }
        };
        doc.set_text(self.detail, &why);
        // Urgent work starts in a rest only where the settings except it.
        let startable = matches!(task.hold, Some(Hold::Rest { .. }))
            && task.priority != Priority::Urgent
            && rest::may_start(
                &store.settings,
                task.project.as_deref().and_then(|slug| store.project(slug)),
                &task.source,
                Priority::Urgent,
                ctx.now,
            )
            .is_ok();
        doc.set_attr(self.start, "hidden", !startable);
    }
}

/// What the cancel button says about the task it cancels.
#[derive(Default)]
struct Cancelling {
    title: String,
    /// Retrying brings back what cancelling took.
    undo: bool,
    /// It has subtasks that end with it.
    subtasks: bool,
}

struct Actions {
    approve: NodeId,
    cancel: NodeId,
    retry: NodeId,
    retry_button: NodeId,
    retry_label: &'static str,
    priority: [NodeId; 2],
    project: NodeId,
    member: [NodeId; 2],
    projects: Vec<(String, String)>,
    members: Vec<(String, String)>,
    cancelling: Rc<RefCell<Cancelling>>,
}

impl Actions {
    fn mount(doc: &mut Document, parent: NodeId, link: &Link, id: &str) -> Self {
        let row = element(doc, parent, Tag::Div, "task-actions");
        doc.set_attr(row, "id", "task-actions");
        let [approve, approve_button] = button(
            doc,
            row,
            "task-approve",
            Button::default()
                .label(text::TASK_APPROVE.get())
                .accent(true)
                .sm(true),
        );
        let (handle_link, handle_id) = (link.clone(), id.to_owned());
        doc.on(approve_button, EventKind::Click, move |doc, _| {
            let id = handle_id.clone();
            act(doc, &handle_link, Op::ApproveTask { id });
        });
        let [cancel, cancel_button] = button(
            doc,
            row,
            "task-cancel",
            Button::default().label(text::TASK_CANCEL.get()).sm(true),
        );
        let [retry, retry_button] = button(
            doc,
            row,
            "task-retry",
            Button::default().label(text::TASK_RETRY.get()).sm(true),
        );
        let priority = select(
            doc,
            row,
            "task-priority",
            Select::default()
                .label(text::PRIORITY.get())
                .options(
                    [
                        (Priority::Urgent, text::URGENT.get()),
                        (Priority::High, text::HIGH.get()),
                        (Priority::Normal, text::NORMAL.get()),
                        (Priority::Low, text::LOW.get()),
                    ]
                    .into_iter()
                    .map(|(priority, label)| {
                        SelectOption::new(priority.as_str().to_owned(), text::task_priority(label))
                    })
                    .collect(),
                )
                .sm(true),
        );
        let [_, project] = select(
            doc,
            row,
            "task-move",
            Select::default().label(text::PROJECT.get()).sm(true),
        );
        let member = select(
            doc,
            row,
            "task-member",
            Select::default().label(text::TASK_MEMBER.get()).sm(true),
        );

        let cancelling = Rc::new(RefCell::new(Cancelling::default()));
        let (handle_link, handle_id, info) = (link.clone(), id.to_owned(), cancelling.clone());
        doc.on(cancel_button, EventKind::Click, move |doc, _| {
            let (title, undo, subtasks) = {
                let info = info.borrow();
                (info.title.clone(), info.undo, info.subtasks)
            };
            let id = handle_id.clone();
            act(doc, &handle_link, Op::CancelTask { id, done: false });
            if undo {
                let (link, id) = (handle_link.clone(), handle_id.clone());
                toast_action(
                    doc,
                    ToastLevel::Info,
                    text::TASK_CANCELLED.get(),
                    &title,
                    text::TASK_UNDO.get(),
                    "",
                    move |doc| act(doc, &link, Op::RetryTask { id: id.clone() }),
                );
            } else {
                let note = if subtasks {
                    text::TASK_SUBTASKS_CANCELLED.get()
                } else {
                    &title
                };
                toast_level(doc, ToastLevel::Info, text::TASK_CANCELLED.get(), note);
            }
        });
        let (handle_link, handle_id) = (link.clone(), id.to_owned());
        doc.on(retry_button, EventKind::Click, move |doc, _| {
            let id = handle_id.clone();
            act(doc, &handle_link, Op::RetryTask { id });
        });
        let (handle_link, handle_id) = (link.clone(), id.to_owned());
        doc.on_action::<SelectAction>(priority[1], move |doc, action| {
            let SelectAction::Change(value) = action;
            if let Ok(priority) = value.parse() {
                let id = handle_id.clone();
                act(doc, &handle_link, Op::SetPriority { id, priority });
            }
            true
        });
        let (handle_link, handle_id) = (link.clone(), id.to_owned());
        doc.on_action::<SelectAction>(project, move |doc, action| {
            let SelectAction::Change(value) = action;
            let op = Op::MoveTask {
                id: handle_id.clone(),
                project: (!value.is_empty()).then(|| value.clone()),
            };
            act(doc, &handle_link, op);
            true
        });
        let (handle_link, handle_id) = (link.clone(), id.to_owned());
        doc.on_action::<SelectAction>(member[1], move |doc, action| {
            let SelectAction::Change(value) = action;
            let op = Op::Reassign {
                id: handle_id.clone(),
                member: Some(value.clone()),
                host: None,
                runtime: None,
                model: None,
                effort: None,
            };
            act(doc, &handle_link, op);
            true
        });

        Self {
            approve,
            cancel,
            retry,
            retry_button,
            retry_label: text::TASK_RETRY.get(),
            priority,
            project,
            member,
            projects: Vec::new(),
            members: Vec::new(),
            cancelling,
        }
    }

    fn draw(&mut self, doc: &mut Document, store: &Store, task: &TaskView, children: &[TaskView]) {
        let closed = task.state.closed();
        doc.set_attr(self.approve, "hidden", task.state != TaskState::Proposed);
        doc.set_attr(self.cancel, "hidden", closed);
        let subtasks = children
            .iter()
            .any(|child| !store.task(&child.id).unwrap_or(child).state.closed());
        {
            let mut info = self.cancelling.borrow_mut();
            info.title.clone_from(&task.title);
            info.subtasks = subtasks;
            // A retry would queue a proposal nobody approved, and leaves
            // cancelled subtasks as they are.
            info.undo = task.state != TaskState::Proposed && !subtasks;
        }
        let retry = match task.state {
            TaskState::Failed | TaskState::Rejected | TaskState::Waiting => {
                Some(text::TASK_RETRY.get())
            }
            TaskState::Inbox if matches!(task.hold, Some(Hold::Retry { .. })) => {
                Some(text::TASK_RETRY.get())
            }
            TaskState::Done => Some(text::TASK_REDO.get()),
            _ => None,
        };
        doc.set_attr(self.retry, "hidden", retry.is_none());
        if let Some(label) = retry
            && label != self.retry_label
        {
            self.retry_label = label;
            doc.patch_component::<Button>(
                self.retry_button,
                Button::default().label(label).sm(true),
            );
        }
        doc.set_attr(self.priority[0], "hidden", closed);
        choose(doc, self.priority[1], task.priority.as_str());

        let mut projects: Vec<_> = store
            .projects
            .iter()
            .filter(|p| !p.archived || task.project.as_deref() == Some(&p.slug))
            .collect();
        projects.sort_by(|a, b| (a.order, &a.name, &a.slug).cmp(&(b.order, &b.name, &b.slug)));
        let mut options: Vec<(String, String)> = projects
            .iter()
            .map(|p| (p.slug.clone(), p.name.clone()))
            .collect();
        options.push((String::new(), text::UNGROUPED.get().to_owned()));
        set_options(doc, self.project, &mut self.projects, options);
        choose(
            doc,
            self.project,
            task.project.as_deref().unwrap_or_default(),
        );

        doc.set_attr(self.member[0], "hidden", closed);
        let mut members: Vec<(String, String)> = store
            .status
            .members
            .iter()
            .map(|m| (m.id.clone(), m.name.clone()))
            .collect();
        if !members.iter().any(|(id, _)| *id == task.member) {
            members.push((task.member.clone(), task.member.clone()));
        }
        set_options(doc, self.member[1], &mut self.members, members);
        choose(doc, self.member[1], &task.member);
    }
}

/// Where a fact leads.
enum Go {
    Page(Page),
    /// A project, by slug, in the view it was left in.
    Project(String),
    Url(String),
}

/// One line of the facts: words, or a button when they lead somewhere.
struct Fact {
    row: NodeId,
    plain: NodeId,
    button: NodeId,
    go: Rc<RefCell<Option<Go>>>,
}

impl Fact {
    fn mount(
        doc: &mut Document,
        list: NodeId,
        link: &Link,
        id: &'static str,
        name: &str,
    ) -> (Self, NodeId) {
        let row = element(doc, list, Tag::Div, "task-fact");
        doc.set_attr(row, "id", id);
        doc.set_attr(row, "hidden", true);
        text_element(doc, row, Tag::Dt, "task-fact-name", name);
        let value = element(doc, row, Tag::Dd, "task-fact-value");
        let plain = element(doc, value, Tag::Span, "task-fact-plain");
        let button = element(doc, value, Tag::Button, "task-link");
        doc.set_attr(button, "type", "button");
        let go = Rc::new(RefCell::new(None));
        let (link, target) = (link.clone(), go.clone());
        doc.on(button, EventKind::Click, move |doc, ev| {
            let intent = match &*target.borrow() {
                Some(Go::Page(page)) => Intent::Open(page.clone()),
                Some(Go::Project(slug)) => Intent::Visit(Some(slug.clone())),
                Some(Go::Url(url)) if ev.mods.alt => Intent::Browse(url.clone()),
                Some(Go::Url(url)) => Intent::OpenUrl(url.clone()),
                None => return,
            };
            link.send(doc, intent);
        });
        let fact = Self {
            row,
            plain,
            button,
            go,
        };
        (fact, value)
    }

    fn set(&self, doc: &mut Document, value: Option<&str>, go: Option<Go>) {
        doc.set_attr(self.row, "hidden", value.is_none());
        doc.set_attr(self.plain, "hidden", go.is_some());
        doc.set_attr(self.button, "hidden", go.is_none());
        let shown = if go.is_some() {
            self.button
        } else {
            self.plain
        };
        doc.set_text(shown, value.unwrap_or_default());
        *self.go.borrow_mut() = go;
    }
}

/// The pages of GitHub the task is about, each a button that opens it.
struct Named {
    fact: Fact,
    list: NodeId,
    rows: Keyed<()>,
}

impl Named {
    fn mount(doc: &mut Document, (fact, value): (Fact, NodeId)) -> Self {
        let list = element(doc, value, Tag::Div, "task-links");
        Self {
            fact,
            list,
            rows: Keyed::default(),
        }
    }

    /// Without a page to open, the `key` stands as it is. While the `pages`
    /// are not known the value is empty, so that no key flashes up before its
    /// link.
    fn set(
        &mut self,
        doc: &mut Document,
        link: &Link,
        key: Option<&str>,
        pages: Option<&[Reference]>,
    ) {
        let plain = match pages {
            Some([]) => key,
            Some(_) => Some(""),
            None => key.map(|_| ""),
        };
        let pages = pages.unwrap_or_default();
        self.fact.set(doc, plain, None);
        self.rows.sync(
            doc,
            self.list,
            pages,
            |page| &page.url,
            |doc, page| {
                let node = doc.create(Tag::Button);
                doc.add_class(node, "task-link");
                doc.set_attr(node, "type", "button");
                doc.set_text(node, &page.label);
                let (link, url) = (link.clone(), page.url.clone());
                doc.on(node, EventKind::Click, move |doc, ev| {
                    let intent = if ev.mods.alt {
                        Intent::Browse(url.clone())
                    } else {
                        Intent::OpenUrl(url.clone())
                    };
                    link.send(doc, intent);
                });
                (node, ())
            },
            |_, _, (), _| {},
        );
    }
}

struct Facts {
    side: NodeId,
    project: Fact,
    dot: NodeId,
    member: Fact,
    runtime: Fact,
    host: Fact,
    branch: Fact,
    issue: Named,
    source: Fact,
    created: Fact,
    used: Fact,
    workspace: Workspace,
}

impl Facts {
    fn mount(doc: &mut Document, parent: NodeId, link: &Link, id: &str) -> Self {
        // It closes by its width, while what is in it keeps its own.
        let side = element(doc, parent, Tag::Div, "task-side");
        doc.set_attr(side, "id", "task-side");
        let aside = element(doc, side, Tag::Aside, "task-facts");
        doc.set_attr(aside, "id", "task-facts");
        doc.set_attr(aside, "aria-label", text::TASK_FACTS.get());
        panels::mount_grip(doc, side, link, Panel::Facts);
        let list = element(doc, aside, Tag::Dl, "task-fact-list");
        let mut fact = |id, name| Fact::mount(doc, list, link, id, name);
        let (project, project_value) = fact("fact-project", text::PROJECT.get());
        let member = fact("fact-member", text::TASK_MEMBER.get()).0;
        let runtime = fact("fact-runtime", text::TASK_RUNTIME.get()).0;
        let host = fact("fact-host", text::TASK_MACHINE.get()).0;
        let branch = fact("fact-branch", text::TASK_BRANCH.get()).0;
        let issue = fact("fact-issue", text::TASK_ISSUE.get());
        let source = fact("fact-source", text::TASK_SOURCE.get()).0;
        let created = fact("fact-created", text::TASK_CREATED.get()).0;
        let used = fact("fact-used", text::TASK_TIME_USED.get()).0;
        let dot = project_dot(doc, project_value, None);
        doc.insert_before(project_value, dot, Some(project.plain));
        let issue = Named::mount(doc, issue);
        let workspace = Workspace::mount(doc, aside, link, id);
        Self {
            side,
            project,
            dot,
            member,
            runtime,
            host,
            branch,
            issue,
            source,
            created,
            used,
            workspace,
        }
    }

    /// `pages` are those of GitHub it is about, none while they are not known;
    /// `used` the seconds of every run so far.
    fn draw(
        &mut self,
        doc: &mut Document,
        ctx: &Ctx,
        link: &Link,
        task: &TaskView,
        pages: Option<&[Reference]>,
        used: Option<i64>,
    ) {
        let store = ctx.store;
        let project = task.project.as_deref().and_then(|slug| store.project(slug));
        set_project_color(doc, self.dot, project.map(|p| p.color));
        self.project.set(
            doc,
            Some(project.map_or(text::UNGROUPED.get(), |p| p.name.as_str())),
            project.map(|p| Go::Project(p.slug.clone())),
        );
        self.member
            .set(doc, Some(member_name(store, &task.member)), None);
        let runtime = task.runtime.as_deref().map(|id| {
            let mut line = runtime_name(store, id).to_owned();
            if let Some(view) = store.status.runtimes.iter().find(|r| r.id == id) {
                if let Some(protocol) = view.protocol {
                    line.push_str(&format!(" · ACP v{protocol}"));
                }
                if let Some(version) = &view.version {
                    line.push_str(" · ");
                    line.push_str(version);
                }
            }
            line
        });
        self.runtime.set(doc, runtime.as_deref(), None);
        self.host.set(doc, task.host.as_deref(), None);
        self.branch.set(doc, task.branch.as_deref(), None);
        let key = task.thread_key.as_deref();
        self.issue.set(doc, link, key, pages);
        let url = key.and_then(Reference::of_key).map(|page| page.url);
        let (source, go) = match &task.source {
            Source::Owner => (text::TASK_FROM_OWNER.get().to_owned(), None),
            Source::Idle => (text::TASK_FROM_IDLE.get().to_owned(), None),
            Source::System => (text::TASK_FROM_SYSTEM.get().to_owned(), None),
            Source::Routine(name) => (
                text::task_from_routine(name),
                Some(Go::Page(Page::Automation)),
            ),
            Source::Followup(id) => (
                text::task_from_followup(id),
                Some(Go::Page(Page::Task(id.clone()))),
            ),
            Source::Guest(name) => (text::task_from_guest(name), None),
            // GitHub's delivery led to an issue or pull request; another
            // hook is set up on the automation page.
            Source::Webhook(kind) if kind == "github" => (
                text::task_from_webhook("GitHub"),
                Some(url.map_or(Go::Page(Page::Automation), Go::Url)),
            ),
            Source::Webhook(kind) => {
                let name = store
                    .hooks
                    .iter()
                    .find(|hook| hook.id == *kind)
                    .map_or(kind.as_str(), |hook| hook.name.as_str());
                (
                    text::task_from_webhook(name),
                    Some(Go::Page(Page::Automation)),
                )
            }
        };
        self.source.set(doc, Some(&source), go);
        let created = stamp(task.created, &store.time_zone());
        self.created.set(doc, Some(&created), None);
        let used = used.map(text::duration);
        self.used.set(doc, used.as_deref(), None);
        self.workspace.draw(doc, ctx, task);
    }
}

/// The composer, with what works on the task and what a message does.
struct Dock {
    agent: AgentLine,
    hint: NodeId,
    /// The project a message is filed under.
    project: Rc<RefCell<Option<String>>>,
}

/// Sends what was written into the task's thread.
fn post(
    doc: &mut Document,
    link: &Link,
    words: &str,
    id: &str,
    project: &RefCell<Option<String>>,
) -> bool {
    let words = words.trim();
    if words.is_empty() {
        return false;
    }
    let message = NewMessage {
        text: words.to_owned(),
        reply_to: Some(id.to_owned()),
        project: project.borrow().clone(),
        thread: true,
        ..NewMessage::default()
    };
    link.send(doc, Intent::Ask(Box::new(Command::Send(message))));
    true
}

impl Dock {
    fn mount(doc: &mut Document, parent: NodeId, jump: Jump, link: &Link, id: &str) -> Self {
        let compose = ComposeBox::mount(
            doc,
            parent,
            Composer::default()
                .label(text::TASK_MESSAGE.get())
                .placeholder(text::TASK_MESSAGE.get())
                .min_rows(1)
                .max_rows(8),
            text::TASK_SEND.get(),
        );
        let area = compose.area;
        doc.set_attr(area.input, "id", "task-composer");
        doc.set_attr(compose.send, "id", "task-send");
        compose.set_sendable(doc, false);
        let (handle_link, handle_id) = (link.clone(), id.to_owned());
        let agent = AgentLine::mount(doc, compose.lead, move |doc, pick| {
            let op = Op::Reassign {
                id: handle_id.clone(),
                member: None,
                host: None,
                runtime: Some(pick.runtime),
                model: pick.model,
                effort: pick.effort,
            };
            act(doc, &handle_link, op);
        });
        let hint = element(doc, compose.lead, Tag::Div, "compose-note");
        doc.set_attr(hint, "id", "task-hint");

        let project = Rc::new(RefCell::new(None));
        let (handle_link, handle_id, held) = (link.clone(), id.to_owned(), project.clone());
        let to_end = jump.clone();
        doc.on_action::<ComposerAction>(compose.field, move |doc, action| {
            match action {
                ComposerAction::Input(words) => {
                    compose.set_sendable(doc, !words.trim().is_empty());
                }
                ComposerAction::Submit(words)
                    if post(doc, &handle_link, words, &handle_id, &held) =>
                {
                    to_end.to_end(doc);
                    area.set_value(doc, "");
                    compose.set_sendable(doc, false);
                }
                _ => {}
            }
            true
        });
        let (handle_link, handle_id, held) = (link.clone(), id.to_owned(), project.clone());
        doc.on(compose.send, EventKind::Click, move |doc, _| {
            let words = area.value(doc);
            if post(doc, &handle_link, &words, &handle_id, &held) {
                jump.to_end(doc);
                area.set_value(doc, "");
                compose.set_sendable(doc, false);
            }
        });

        Self {
            agent,
            hint,
            project,
        }
    }

    fn draw(&self, doc: &mut Document, store: &Store, task: &TaskView) {
        self.project.borrow_mut().clone_from(&task.project);
        let hint = match task.state {
            TaskState::Active => text::TASK_HINT_RUNNING.get(),
            TaskState::Blocked => text::TASK_HINT_BLOCKED.get(),
            TaskState::Done | TaskState::Failed | TaskState::Rejected => {
                text::TASK_HINT_CLOSED.get()
            }
            TaskState::Inbox | TaskState::Proposed | TaskState::Waiting => {
                text::TASK_HINT_QUEUED.get()
            }
        };
        doc.set_text(self.hint, hint);
        let agent = Agent::of_task(store, task);
        let project = task.project.as_deref().and_then(|slug| store.project(slug));
        self.agent.draw(doc, store, agent, project);
    }
}

struct HeldCard {
    node: NodeId,
    card: Card,
    view: DecisionView,
}

/// The parent and the subtasks, as rows.
struct Family {
    parent: NodeId,
    parent_list: NodeId,
    parent_rows: Keyed<TaskRow>,
    children: NodeId,
    children_list: NodeId,
    children_rows: Keyed<TaskRow>,
    /// The parent's own page was asked for, to learn its row.
    asked: bool,
}

impl Family {
    fn mount(doc: &mut Document, parent: NodeId) -> Self {
        let of = section(doc, parent, "task-parent", text::TASK_PARENT.get());
        let parent_list = element(doc, of, Tag::Div, "task-rows");
        let subtasks = section(doc, parent, "task-children", text::TASK_SUBTASKS.get());
        let children_list = element(doc, subtasks, Tag::Div, "task-rows");
        Self {
            parent: of,
            parent_list,
            parent_rows: Keyed::default(),
            children: subtasks,
            children_list,
            children_rows: Keyed::default(),
            asked: false,
        }
    }

    fn draw(
        &mut self,
        doc: &mut Document,
        ctx: &Ctx,
        link: &Link,
        task: &TaskView,
        children: &[TaskView],
    ) {
        let parent = task.parent.as_deref().and_then(|id| ctx.store.task(id));
        if let Some(id) = &task.parent
            && parent.is_none()
            && !self.asked
        {
            self.asked = true;
            link.send(
                doc,
                Intent::Ask(Box::new(Command::LoadTask { id: id.clone() })),
            );
        }
        doc.set_attr(self.parent, "hidden", parent.is_none());
        self.parent_rows.sync(
            doc,
            self.parent_list,
            parent.as_slice(),
            |task| &task.id,
            |doc, task| TaskRow::build(doc, link, &task.id),
            |doc, _, row, task| row.update(doc, ctx, task, false),
        );
        let subtasks: Vec<&TaskView> = children
            .iter()
            .map(|child| ctx.store.task(&child.id).unwrap_or(child))
            .collect();
        doc.set_attr(self.children, "hidden", subtasks.is_empty());
        self.children_rows.sync(
            doc,
            self.children_list,
            &subtasks,
            |task| &task.id,
            |doc, task| TaskRow::build(doc, link, &task.id),
            |doc, _, row, task| row.update(doc, ctx, task, false),
        );
    }
}

pub struct TaskPage {
    id: String,
    link: Link,
    header: Header,
    missing: NodeId,
    state: StateView,
    page: NodeId,
    title: NodeId,
    standing: Standing,
    actions: Actions,
    card_slot: NodeId,
    card: Option<HeldCard>,
    facts: Facts,
    request: NodeId,
    request_text: Markdown,
    family: Family,
    follow: Follow,
    /// Where the page opens was decided.
    placed: bool,
    /// Nothing happened on the task and nothing is to be answered: there is
    /// no end to go to.
    quiet: bool,
    timeline: Timeline,
    runs: Vec<Run>,
    /// The body the request and the runs were read from.
    body: String,
    /// The pages of GitHub the body and the messages name, and how many
    /// messages there were.
    pages: Vec<Reference>,
    heard: usize,
    dock: Dock,
    /// The change of the task a new `LoadTask` was last sent for.
    reloaded: Option<Timestamp>,
    /// A command failed before the task arrived.
    failed: bool,
}

impl TaskPage {
    pub fn mount(doc: &mut Document, bar: NodeId, view: NodeId, link: &Link, id: &str) -> Self {
        let header = page_header(doc, bar, id);
        let toggle = doc.mount_component::<IconButton>(
            header.actions,
            IconButton::default()
                .icon(Icon::Sidebar)
                .label(text::TOGGLE_FACTS.get())
                .title(text::TOGGLE_FACTS.get()),
        );
        doc.add_class(toggle, "facts-toggle");
        doc.set_attr(toggle, "id", "toggle-facts");
        let sender = link.clone();
        doc.on(toggle, EventKind::Click, move |doc, _| {
            sender.send(doc, Intent::ToggleFacts);
        });
        let missing = element(doc, view, Tag::Div, "task-missing");
        let state = StateView::mount(doc, missing);
        let page = element(doc, view, Tag::Div, "task-page");
        doc.set_attr(page, "id", "task-page");
        doc.set_attr(page, "hidden", true);
        let body = element(doc, page, Tag::Div, "task-body");
        let scroller = element(doc, body, Tag::Div, "task-scroll");
        doc.set_attr(scroller, "id", "task-scroll");
        doc.set_attr(scroller, "tabindex", "0");
        let column = element(doc, scroller, Tag::Div, "task-column");
        let follow = Follow::mount(doc, body, scroller, &[column], false);
        let head = element(doc, column, Tag::Div, "task-head");
        // A narrow bar cuts the title short, so it stands here in full.
        let title = element(doc, head, Tag::H2, "task-title");
        let standing = Standing::mount(doc, head, link, id);
        let actions = Actions::mount(doc, head, link, id);
        let facts = Facts::mount(doc, page, link, id);
        let main = element(doc, column, Tag::Div, "task-main");
        let side = facts.side;
        doc.observe_size(page, move |doc, page, size| {
            let narrow = size.w < NARROW;
            // A hidden page has no width.
            if size.w == 0.0 || doc.has_class(page, "narrow") == narrow {
                return;
            }
            doc.toggle_class(page, "narrow", narrow);
            if narrow {
                doc.insert_before(column, side, Some(main));
            } else {
                doc.append(page, side);
            }
        });
        let request = section(doc, main, "task-request", text::TASK_REQUEST.get());
        let request_text = Markdown::mount(doc, request);
        let family = Family::mount(doc, main);
        let history = element(doc, main, Tag::Div, "task-history");
        let card_slot = element(doc, main, Tag::Div, "task-card");
        doc.set_attr(card_slot, "id", "task-card");
        doc.set_attr(card_slot, "hidden", true);
        let bottom = element(doc, body, Tag::Div, "task-dock");
        let timeline = Timeline::mount(doc, history, follow.clone(), bottom, link);
        let dock = Dock::mount(doc, bottom, timeline.jump(), link, id);
        Self {
            id: id.to_owned(),
            link: link.clone(),
            header,
            missing,
            state,
            page,
            title,
            standing,
            actions,
            card_slot,
            card: None,
            facts,
            request,
            request_text,
            family,
            follow,
            placed: false,
            quiet: true,
            timeline,
            runs: Vec::new(),
            body: String::new(),
            pages: Vec::new(),
            heard: 0,
            dock,
            reloaded: None,
            failed: false,
        }
    }

    /// Shows the card the task waits on; once answered it stays, as answered,
    /// until the work goes on under it.
    fn draw_card(&mut self, doc: &mut Document, ctx: &Ctx, task: &TaskView) {
        let wanted = task
            .decision
            .as_deref()
            .filter(|_| matches!(task.state, TaskState::Blocked | TaskState::Proposed));
        let open = |id: &str| ctx.store.status.decisions.iter().find(|c| c.id == id);
        match &mut self.card {
            Some(held) if wanted.is_none_or(|id| id == held.view.id) => {
                if let Some(view) = open(&held.view.id)
                    && *view != held.view
                {
                    held.view = view.clone();
                }
                held.card.update(doc, ctx, &held.view);
            }
            _ => {
                let Some(view) = wanted.and_then(open) else {
                    return;
                };
                if let Some(held) = self.card.take() {
                    doc.remove(held.node);
                }
                let node = element(doc, self.card_slot, Tag::Div, "task-card-held");
                let mut card = Card::mount(doc, node, &self.link, &view.id);
                card.update(doc, ctx, view);
                self.card = Some(HeldCard {
                    node,
                    card,
                    view: view.clone(),
                });
            }
        }
        doc.set_attr(
            self.card_slot,
            "hidden",
            self.card.is_none() || task.state == TaskState::Active,
        );
    }

    /// Everything of the page but the timeline.
    fn draw_task(&mut self, doc: &mut Document, ctx: &Ctx, task: &TaskView) {
        let store = ctx.store;
        let detail = store.details.get(&self.id);
        // The status is newer than the history: read the history again.
        if let Some(detail) = detail
            && task.updated > detail.task.updated
            && self.reloaded != Some(task.updated)
        {
            self.reloaded = Some(task.updated);
            let id = self.id.clone();
            self.link
                .send(doc, Intent::Ask(Box::new(Command::LoadTask { id })));
        }
        let key = task.thread_key.as_deref();
        // The summary is here before the history, and mostly has the link.
        let summary = task.summary.as_deref();
        if detail.is_none() && self.pages.is_empty() {
            self.pages = references(key, summary);
        }
        if let Some(detail) = detail
            && (detail.body != self.body || detail.events.len() != self.heard)
        {
            self.heard = detail.events.len();
            let said = detail.events.iter().map(|event| event.text.as_str());
            let body = std::iter::once(detail.body.as_str());
            self.pages = references(key, body.chain(said).chain(summary));
        }
        if let Some(detail) = detail
            && detail.body != self.body
        {
            self.body.clone_from(&detail.body);
            let (request, runs) = split_body(&self.body);
            doc.set_attr(
                self.request,
                "hidden",
                request.is_empty() || request == task.title,
            );
            self.request_text.set(doc, &request);
            self.runs = runs;
        }

        doc.set_text(self.header.title, &task.title);
        let project = task
            .project
            .as_deref()
            .and_then(|slug| store.project(slug))
            .map_or(text::UNGROUPED.get(), |p| p.name.as_str());
        doc.set_text(self.header.meta, &format!("{project} · {}", task.id));
        doc.set_text(self.title, &task.title);
        // The header cuts a long title off: the page then says it in full.
        doc.toggle_class(self.title, "long", cut_by_header(&task.title));

        let children = detail.map_or(&[][..], |detail| detail.children.as_slice());
        self.standing.draw(doc, ctx, task);
        self.actions.draw(doc, store, task, children);
        self.draw_card(doc, ctx, task);

        let recorded = self
            .runs
            .iter()
            .filter_map(|run| run.seconds)
            .fold(None, |sum, seconds| Some(sum.unwrap_or(0) + seconds));
        let used = match task.state {
            TaskState::Active => task
                .started
                .map(|started| recorded.unwrap_or(0) + seconds_since(ctx.now, started)),
            _ => recorded.or_else(|| {
                task.started
                    .zip(task.finished)
                    .map(|(started, finished)| seconds_since(finished, started))
            }),
        };
        let known = detail.is_some() || self.failed || !self.pages.is_empty();
        let pages = known.then_some(self.pages.as_slice());
        self.facts.draw(doc, ctx, &self.link, task, pages, used);
        self.family.draw(doc, ctx, &self.link, task, children);
        self.dock.draw(doc, store, task);
    }
}

impl View for TaskPage {
    fn reveal(&mut self, doc: &mut Document, _card: Option<&str>) {
        if !self.quiet {
            self.timeline.jump().to_end(doc);
        }
    }

    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        let store = ctx.store;
        if changes.any(Changes::FAILURE) {
            self.failed |= !store.details.contains_key(&self.id);
            if let Some(held) = &mut self.card {
                held.card.failed(doc);
            }
        }
        let task = store.task(&self.id);
        doc.set_attr(self.missing, "hidden", task.is_some());
        doc.set_attr(self.page, "hidden", task.is_none());
        let Some(task) = task else {
            let shown = if self.failed {
                Shown::Message {
                    icon: Icon::Search,
                    title: text::TASK_MISSING.get().to_owned(),
                    body: self.id.clone(),
                }
            } else {
                Shown::Loading
            };
            self.state.show(doc, shown);
            return;
        };
        // A streamed entry changes nothing but the timeline.
        if changes != Changes::LIVE {
            self.draw_task(doc, ctx, task);
        }
        let events = store
            .details
            .get(&self.id)
            .map_or(&[][..], |detail| detail.events.as_slice());
        // The card shows what was asked.
        let messages = events
            .iter()
            .filter(|event| !matches!(event.kind, Said::Decision | Said::Menu | Said::Proposals))
            .collect();
        let all = Happened {
            runs: &self.runs,
            messages,
            entries: store.live.get(&self.id).map_or(&[][..], Vec::as_slice),
            running: task.state == TaskState::Active,
            started: task.started,
        };
        self.quiet = !all.any() && self.card.is_none();
        if !self.placed {
            if !self.quiet {
                self.placed = true;
                self.follow.pin(doc);
            } else if store.details.contains_key(&self.id) {
                // It is read from its top.
                self.placed = true;
                self.follow.let_go(doc);
            }
        }
        self.timeline.draw(doc, store, &all);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use brayer::{
        harness::{Session, Viewport},
        prelude::Doc as _,
    };

    use super::*;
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

    fn node(session: &mut Session<Niuma>, id: &str) -> Option<NodeId> {
        session.app().ui().get_element_by_id(id)
    }

    fn text(session: &mut Session<Niuma>, id: &str) -> String {
        let at = node(session, id).expect(id);
        session.app().ui().text_content(at)
    }

    /// The label of the state dot under `id`.
    fn dot(session: &mut Session<Niuma>, id: &str) -> String {
        let root = node(session, id).expect(id);
        let doc = session.app().ui();
        let mut queue = vec![root];
        while let Some(at) = queue.pop() {
            if doc.has_class(at, "sdot") {
                return doc
                    .attr(at, "aria-label")
                    .and_then(|label| label.text())
                    .map(|label| label.into_owned())
                    .unwrap_or_default();
            }
            queue.extend_from_slice(doc.children(at));
        }
        String::new()
    }

    #[test]
    fn the_key_of_a_flow_stands_only_once_no_link_is_known_to_come() {
        let mut session = open();
        let doc = session.app().ui();
        let (body, link) = (doc.body(), Link::nowhere());
        let row = Fact::mount(doc, body, &link, "a-fact", text::TASK_ISSUE.get());
        let row_node = doc.get_element_by_id("a-fact").expect("the row");
        let mut named = Named::mount(doc, row);
        let key = "flow:fluxdown-pr/undraft:1539@dc381ae";
        let words = |doc: &Document| doc.text_content(row_node);

        named.set(doc, &link, Some(key), None);
        assert!(!words(doc).contains(key), "the history may name a page");
        let summary = "已转为可审查：https://github.com/zerx-lab/fluxdown/pull/1539";
        let pages = references(Some(key), Some(summary));
        named.set(doc, &link, Some(key), Some(&pages));
        assert!(words(doc).contains("zerx-lab/fluxdown#1539"));
        assert!(!words(doc).contains(key));
        named.set(doc, &link, Some(key), Some(&[]));
        assert!(words(doc).contains(key), "nothing names a page");
    }

    #[test]
    fn a_streamed_entry_of_a_running_task_changes_in_place() {
        let mut session = open();
        run(&mut session, &["click \"#row-T-0012\"", "wait 1600"]);
        let before = node(&mut session, "live-test").expect("the call is streamed");
        assert_eq!(dot(&mut session, "live-test"), text::TOOL_RUNNING.get());
        run(
            &mut session,
            &["click \"#live-test .task-fold\"", "wait 100"],
        );
        assert!(text(&mut session, "live-test").contains(text::TOOL_NO_OUTPUT.get()));

        run(&mut session, &["wait 1500"]);
        assert_eq!(node(&mut session, "live-test"), Some(before));
        assert_eq!(dot(&mut session, "live-test"), text::DONE.get());
        // What was open stays open and shows the output.
        assert!(text(&mut session, "live-test").contains("128 tests run: 128 passed"));
    }

    #[test]
    fn cancelling_a_task_can_be_undone() {
        let mut session = open();
        run(
            &mut session,
            &[
                "click \"#row-T-0012\"",
                "wait 100",
                "click \"#task-cancel\"",
                "wait 300",
            ],
        );
        assert_eq!(text(&mut session, "task-state"), text::REJECTED.get());
        run(&mut session, &["click \".toast-act\"", "wait 300"]);
        assert_eq!(text(&mut session, "task-state"), text::QUEUED.get());
    }

    #[test]
    fn a_proposed_task_is_approved_on_its_page() {
        let mut session = open();
        run(
            &mut session,
            &[
                "key cmd+k",
                "type \"微信支付回调\"",
                "key Enter",
                "wait 300",
            ],
        );
        assert_eq!(text(&mut session, "task-state"), text::PROPOSED.get());
        run(&mut session, &["click \"#task-approve\"", "wait 300"]);
        assert_eq!(text(&mut session, "task-state"), text::QUEUED.get());
    }

    #[test]
    fn answering_the_card_of_a_blocked_task_moves_it_on() {
        let mut session = open();
        run(
            &mut session,
            &["key cmd+k", "type \"启动时缓存\"", "key Enter", "wait 300"],
        );
        assert_eq!(text(&mut session, "task-state"), text::BLOCKED.get());
        assert!(node(&mut session, "dcard-D-0003").is_some());
        run(&mut session, &["click \"#dcard-D-0003-opt-1\"", "wait 300"]);
        assert_eq!(text(&mut session, "task-state"), text::QUEUED.get());
        // The answered card stays on the page.
        assert!(node(&mut session, "dcard-D-0003").is_some());
    }

    #[test]
    fn a_task_held_by_the_rest_says_until_when_and_can_start_now() {
        let mut session = open();
        run(&mut session, &["click \"#row-T-0014\"", "wait 100"]);
        assert_eq!(text(&mut session, "task-why"), text::hold_rest("09:00"));
        run(&mut session, &["click \"#task-start\"", "wait 300"]);
        assert_eq!(text(&mut session, "task-why"), text::TASK_STARTS_SOON.get());
    }

    #[test]
    fn the_composer_says_what_works_on_the_task() {
        let mut session = open();
        run(&mut session, &["click \"#row-T-0012\"", "wait 100"]);
        let agent = text(&mut session, "composer-agent");
        assert!(agent.contains("opus"), "{agent}");
        assert!(agent.contains(text::effort("high")), "{agent}");
        let doc = session.app().ui();
        let project = doc.get_element_by_id("composer-project").expect("a pill");
        assert!(!doc.text_content(project).is_empty());
    }

    #[test]
    fn a_page_of_github_opens_beside_the_task_and_closes_again() {
        let mut session = open();
        run(
            &mut session,
            &[
                "click \"#row-T-0012\"",
                "wait 300",
                "click \"#fact-issue .task-link\"",
                "wait 300",
            ],
        );
        let hidden = |session: &mut Session<Niuma>| {
            let app = node(session, "app").expect("the frame");
            session.app().ui().has_class(app, "github-hidden")
        };
        assert!(!hidden(&mut session));
        // The task stays where it is.
        assert_eq!(text(&mut session, "task-state"), text::TASK_RUNNING.get());
        run(&mut session, &["click \"#github-close\"", "wait 300"]);
        assert!(hidden(&mut session));
    }

    #[test]
    fn links_in_the_request_open_their_page_of_github_beside_the_task() {
        /// Clicks what `selector` finds and waits for the panel to say `title`.
        fn opens(session: &mut Session<Niuma>, selector: &str, title: &str) {
            let link = session.app().ui().query_all(selector).expect("a selector")[0];
            session.app().ui().click(link);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !text(session, "github-title").contains(title) {
                assert!(std::time::Instant::now() < deadline, "no {title:?}");
                std::thread::sleep(std::time::Duration::from_millis(5));
                run(session, &["wait 20"]);
            }
        }
        let mut session = open();
        run(&mut session, &["click \"#row-T-0012\"", "wait 300"]);
        opens(
            &mut session,
            ".task-main a[href='https://github.com/stencil-hq/tern/pull/91']",
            "#91 feat(plugins)",
        );
        // The task's own repository is another one: the link beside it counts.
        opens(
            &mut session,
            ".task-main a.md-commit",
            "5798e26 plugins: read svg icons",
        );
        let doc = session.app().ui();
        let repo = doc.query_all(".gh-repo").expect("a selector")[0];
        assert_eq!(doc.text_content(repo), "stencil-hq/tern");
    }

    #[test]
    fn the_newest_entry_and_the_composer_are_in_sight_when_a_running_task_opens() {
        let mut session = open();
        run(
            &mut session,
            &["size 1200 480", "click \"#row-T-0012\"", "wait 4000"],
        );
        let (top, end) = offsets(&mut session);
        assert!(end > 0.0, "the history is longer than the window");
        assert!(top >= end - 1.0);
    }

    /// Where the page is scrolled to, and its end.
    fn offsets(session: &mut Session<Niuma>) -> (f32, f32) {
        let pane = node(session, "task-scroll").expect("the page scrolls");
        let doc = session.app().ui();
        (doc.node(pane).scroll.y, doc.max_scroll(pane).y)
    }

    fn rect(session: &mut Session<Niuma>, id: &str) -> [f32; 4] {
        let at = node(session, id).expect(id);
        let rect = session.app().ui().rect(at).raw();
        [rect.x, rect.y, rect.x + rect.w, rect.y + rect.h]
    }

    #[test]
    fn a_task_that_waits_for_an_answer_opens_at_its_options_and_again_on_a_click() {
        let mut session = open();
        run(
            &mut session,
            &["size 1200 380", "click \"#card-D-0003\"", "wait 300"],
        );
        let in_sight = |session: &mut Session<Niuma>| {
            let [_, top, _, bottom] = rect(session, "dcard-D-0003-opt-3");
            let [_, from, _, to] = rect(session, "task-scroll");
            top >= from && bottom <= to
        };
        assert!(in_sight(&mut session));
        run(
            &mut session,
            &["hover \"#task-scroll\"", "wheel 0 -2000", "wait 600"],
        );
        assert!(!in_sight(&mut session), "the reader went up");
        run(&mut session, &["click \"#card-D-0003\"", "wait 300"]);
        assert!(in_sight(&mut session));
    }

    #[test]
    fn the_end_is_followed_until_the_reader_scrolls_up_and_again_from_the_end() {
        let mut session = open();
        run(
            &mut session,
            &[
                "size 1200 480",
                "click \"#row-T-0012\"",
                "wait 300",
                "hover \"#task-scroll\"",
                "wheel 0 -60",
                "wait 400",
            ],
        );
        let (top, before) = offsets(&mut session);
        assert!(top < before - 30.0);
        run(&mut session, &["wait 3200"]);
        let (still, end) = offsets(&mut session);
        assert!(end > before, "entries came in");
        assert_eq!(still, top, "the reader stays where he is");
        run(&mut session, &["wheel 0 4000", "wait 400"]);
        let (top, before) = offsets(&mut session);
        assert!(top >= before - 1.0);
        run(&mut session, &["wait 3200"]);
        let (top, end) = offsets(&mut session);
        assert!(end > before, "more came in");
        assert!(top >= end - 1.0);
    }

    #[test]
    fn what_scrolls_is_the_column_and_not_the_facts_or_the_composer() {
        let mut session = open();
        run(
            &mut session,
            &["size 1200 480", "click \"#row-T-0012\"", "wait 300"],
        );
        let [_, _, right, bottom] = rect(&mut session, "task-scroll");
        assert!(right <= rect(&mut session, "task-side")[0] + 0.5);
        assert!(bottom <= rect(&mut session, "task-composer")[1]);
        // Without room beside it the facts scroll with the rest.
        run(&mut session, &["size 800 480", "wait 300"]);
        let [side, pane] = ["task-side", "task-scroll"].map(|id| node(&mut session, id));
        let doc = session.app().ui();
        assert!(
            doc.ancestors(side.expect("the facts"))
                .any(|n| Some(n) == pane)
        );
    }
}
