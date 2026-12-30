//! A task's page: where it stands and what can be done about it, the card it
//! waits on, its facts, the running session, the runs so far and its thread.

use std::{cell::RefCell, mem::discriminant, rc::Rc};

use brayer::{
    icons::{AnyIcon, Icon},
    kit::{
        Button, Composer, ComposerAction, IconButton, Select, SelectAction, SelectOption,
        ToastLevel, toast_action, toast_level,
    },
    ui::{Document, EventKind, NodeId, Tag},
};
use jiff::{Timestamp, tz::TimeZone};
use niuma_core::{
    DecisionView, EventKind as Happened, Hold, HubEvent, LiveBlock, LiveEntry, NewMessage, Op,
    PlanItem, PlanState, Priority, Source, TaskState, TaskView, ToolStatus, rest,
};

use super::{
    Ctx, Page, View,
    tasks::{TaskRow, member_name, runtime_name},
};
use crate::{
    card::Card,
    markdown::Markdown,
    shell::{Intent, Link},
    state::{Changes, Command, Store},
    text,
    ui::{
        Dot, Header, Keyed, Shown, StateView, element, hold_text, page_header, project_dot,
        seconds_since, set_project_color, set_state_dot, state_dot, state_word, text_element,
    },
};

/// Entries of the transcript drawn at once; asking for earlier ones adds as
/// many.
const WINDOW: usize = 200;
/// How far from the end of the transcript still counts as following it.
const AT_END: f32 = 24.0;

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
        doc.on(button, EventKind::Click, move |doc, _| {
            let intent = match &*target.borrow() {
                Some(Go::Page(page)) => Intent::Open(page.clone()),
                Some(Go::Project(slug)) => Intent::Visit(Some(slug.clone())),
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

struct Facts {
    project: Fact,
    dot: NodeId,
    member: Fact,
    runtime: Fact,
    host: Fact,
    branch: Fact,
    issue: Fact,
    source: Fact,
    created: Fact,
    used: Fact,
}

/// The web address of the issue or pull request `owner/name#12`.
fn issue_url(key: &str) -> Option<String> {
    let (repo, number) = key.split_once('#')?;
    Some(format!("https://github.com/{repo}/issues/{number}"))
}

impl Facts {
    fn mount(doc: &mut Document, parent: NodeId, link: &Link) -> Self {
        let aside = element(doc, parent, Tag::Aside, "task-facts");
        doc.set_attr(aside, "id", "task-facts");
        doc.set_attr(aside, "aria-label", text::TASK_FACTS.get());
        let list = element(doc, aside, Tag::Dl, "task-fact-list");
        let mut fact = |id, name| Fact::mount(doc, list, link, id, name);
        let (project, project_value) = fact("fact-project", text::PROJECT.get());
        let member = fact("fact-member", text::TASK_MEMBER.get()).0;
        let runtime = fact("fact-runtime", text::TASK_RUNTIME.get()).0;
        let host = fact("fact-host", text::TASK_MACHINE.get()).0;
        let branch = fact("fact-branch", text::TASK_BRANCH.get()).0;
        let issue = fact("fact-issue", text::TASK_ISSUE.get()).0;
        let source = fact("fact-source", text::TASK_SOURCE.get()).0;
        let created = fact("fact-created", text::TASK_CREATED.get()).0;
        let used = fact("fact-used", text::TASK_TIME_USED.get()).0;
        let dot = project_dot(doc, project_value, None);
        doc.insert_before(project_value, dot, Some(project.plain));
        Self {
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
        }
    }

    /// `used` is the seconds of every run so far.
    fn draw(&self, doc: &mut Document, ctx: &Ctx, task: &TaskView, used: Option<i64>) {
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
        let url = task.thread_key.as_deref().and_then(issue_url);
        self.issue
            .set(doc, task.thread_key.as_deref(), url.clone().map(Go::Url));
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
    }
}

/// What opens under a head.
enum Detail {
    Nothing,
    /// A thought or a tool call of the transcript.
    Block(Rc<LiveBlock>),
    /// A run's summary, in Markdown.
    Report(String),
}

struct Inner {
    open: bool,
    detail: Detail,
    markdown: Option<Markdown>,
}

/// A head that opens to its details, which are built when first looked at.
struct Fold {
    head: NodeId,
    body: NodeId,
    inner: Rc<RefCell<Inner>>,
}

impl Fold {
    fn mount(doc: &mut Document, parent: NodeId) -> Self {
        let head = element(doc, parent, Tag::Button, "task-fold");
        doc.set_attr(head, "type", "button");
        doc.set_attr(head, "aria-expanded", "false");
        let chevron = element(doc, head, Tag::Span, "task-chevron");
        doc.mount_component::<AnyIcon>(chevron, Icon::Chev.to_any());
        let body = element(doc, parent, Tag::Div, "task-fold-body");
        doc.set_attr(body, "hidden", true);
        let inner = Rc::new(RefCell::new(Inner {
            open: false,
            detail: Detail::Nothing,
            markdown: None,
        }));
        let held = inner.clone();
        doc.on(head, EventKind::Click, move |doc, _| {
            let mut inner = held.borrow_mut();
            inner.open = !inner.open;
            doc.set_attr(
                head,
                "aria-expanded",
                if inner.open { "true" } else { "false" },
            );
            doc.set_attr(body, "hidden", !inner.open);
            if inner.open {
                draw_detail(doc, body, &mut inner);
            }
        });
        Self { head, body, inner }
    }

    fn set(&self, doc: &mut Document, detail: Detail) {
        let mut inner = self.inner.borrow_mut();
        inner.detail = detail;
        if inner.open {
            draw_detail(doc, self.body, &mut inner);
        }
    }
}

fn draw_detail(doc: &mut Document, body: NodeId, inner: &mut Inner) {
    let Inner {
        detail, markdown, ..
    } = inner;
    match detail {
        Detail::Report(report) => markdown
            .get_or_insert_with(|| Markdown::mount(doc, body))
            .set(doc, report),
        Detail::Block(block) => {
            for child in doc.children(body).to_vec() {
                doc.remove(child);
            }
            match &**block {
                LiveBlock::Thought { text } => {
                    text_element(doc, body, Tag::Div, "task-thought", text);
                }
                LiveBlock::Tool {
                    title,
                    kind,
                    output,
                    locations,
                    ..
                } => tool_detail(doc, body, title, kind, output, locations),
                _ => {}
            }
        }
        Detail::Nothing => {}
    }
}

/// Whether a tool's output reads as a diff.
fn is_diff(kind: &str, output: &str) -> bool {
    output.starts_with("@@ ")
        || output.contains("\n@@ ")
        || (kind == "edit" && output.lines().any(|line| line.starts_with(['+', '-'])))
}

/// What a tool was asked and what it gave.
fn tool_detail(
    doc: &mut Document,
    body: NodeId,
    title: &str,
    kind: &str,
    output: &str,
    locations: &[String],
) {
    text_element(doc, body, Tag::Div, "task-label", text::TOOL_INPUT.get());
    let input = element(doc, body, Tag::Pre, "task-pre");
    doc.append_text(input, title);
    for location in locations {
        doc.append_text(input, "\n");
        doc.append_text(input, location);
    }
    if output.is_empty() {
        text_element(
            doc,
            body,
            Tag::Div,
            "task-label",
            text::TOOL_NO_OUTPUT.get(),
        );
        return;
    }
    let diff = is_diff(kind, output);
    let label = if diff {
        text::TOOL_DIFF.get()
    } else {
        text::TOOL_OUTPUT.get()
    };
    text_element(doc, body, Tag::Div, "task-label", label);
    let pre = element(doc, body, Tag::Pre, "task-pre");
    if !diff {
        doc.append_text(pre, output);
        return;
    }
    for line in output.lines() {
        let class = if line.starts_with("@@") || line.starts_with("+++") || line.starts_with("---")
        {
            "hunk"
        } else if line.starts_with('+') {
            "add"
        } else if line.starts_with('-') {
            "del"
        } else {
            "same"
        };
        // An empty line keeps its height.
        let line = if line.is_empty() { " " } else { line };
        text_element(doc, pre, Tag::Div, class, line);
    }
}

fn tool_icon(kind: &str) -> (Icon, &'static str) {
    match kind {
        "read" => (Icon::File, text::TOOL_READ.get()),
        "edit" => (Icon::Pen, text::TOOL_EDIT.get()),
        "delete" => (Icon::Trash, text::TOOL_DELETE.get()),
        "move" => (Icon::ArrowRight, text::TOOL_MOVE.get()),
        "search" => (Icon::Search, text::TOOL_SEARCH.get()),
        "execute" => (Icon::Terminal, text::TOOL_EXECUTE.get()),
        "think" => (Icon::Lightbulb, text::TOOL_THINK.get()),
        "fetch" => (Icon::Globe, text::TOOL_FETCH.get()),
        _ => (Icon::Wrench, text::TOOL_OTHER.get()),
    }
}

/// The nodes of one entry of the transcript.
enum Part {
    Empty,
    /// The text of a prompt or a notice.
    Text(NodeId),
    Message(Markdown),
    Thought {
        fold: Fold,
        first: NodeId,
    },
    Tool {
        fold: Fold,
        status: NodeId,
        icon: NodeId,
        kind: String,
        title: NodeId,
    },
    Plan(NodeId),
}

impl Part {
    fn mount(doc: &mut Document, node: NodeId, block: &LiveBlock) -> Self {
        match block {
            LiveBlock::Prompt { .. } => {
                let prompt = element(doc, node, Tag::Div, "task-prompt");
                text_element(doc, prompt, Tag::Div, "task-label", text::TASK_PROMPT.get());
                Self::Text(element(doc, prompt, Tag::Div, "task-prompt-text"))
            }
            LiveBlock::Notice { .. } => Self::Text(element(doc, node, Tag::Div, "task-notice")),
            LiveBlock::Message { .. } => Self::Message(Markdown::mount(doc, node)),
            LiveBlock::Thought { .. } => {
                let fold = Fold::mount(doc, node);
                doc.add_class(fold.head, "quiet");
                text_element(
                    doc,
                    fold.head,
                    Tag::Span,
                    "task-kind",
                    text::TASK_THOUGHT.get(),
                );
                let first = element(doc, fold.head, Tag::Span, "task-target");
                Self::Thought { fold, first }
            }
            LiveBlock::Tool { .. } => {
                let fold = Fold::mount(doc, node);
                let status = state_dot(doc, fold.head, Dot::Queued);
                let icon = element(doc, fold.head, Tag::Span, "task-tool-icon");
                let title = element(doc, fold.head, Tag::Span, "task-target");
                Self::Tool {
                    fold,
                    status,
                    icon,
                    kind: String::new(),
                    title,
                }
            }
            LiveBlock::Plan { .. } => {
                let plan = element(doc, node, Tag::Div, "task-plan");
                text_element(doc, plan, Tag::Div, "task-label", text::TASK_PLAN.get());
                Self::Plan(element(doc, plan, Tag::Ul, "task-plan-items"))
            }
        }
    }

    fn draw(&mut self, doc: &mut Document, block: &Rc<LiveBlock>) {
        match (self, &**block) {
            (Self::Text(node), LiveBlock::Prompt { text } | LiveBlock::Notice { text }) => {
                doc.set_text(*node, text);
            }
            (Self::Message(markdown), LiveBlock::Message { text }) => markdown.set(doc, text),
            (Self::Thought { fold, first }, LiveBlock::Thought { text }) => {
                doc.set_text(*first, text.lines().next().unwrap_or_default());
                fold.set(doc, Detail::Block(block.clone()));
            }
            (
                Self::Tool {
                    fold,
                    status,
                    icon,
                    kind: held,
                    title,
                },
                LiveBlock::Tool {
                    title: name,
                    kind,
                    status: at,
                    ..
                },
            ) => {
                let (dot, word) = match at {
                    ToolStatus::Pending => (Dot::Queued, text::TOOL_PENDING.get()),
                    ToolStatus::Running => (Dot::Running, text::TOOL_RUNNING.get()),
                    ToolStatus::Done => (Dot::Done, text::DONE.get()),
                    ToolStatus::Failed => (Dot::Failed, text::FAILED_TASK.get()),
                    ToolStatus::Cancelled => (Dot::Rejected, text::REJECTED.get()),
                };
                set_state_dot(doc, *status, dot);
                doc.set_attr(*status, "aria-label", word);
                if *held != *kind {
                    for child in doc.children(*icon).to_vec() {
                        doc.remove(child);
                    }
                    let (picture, label) = tool_icon(kind);
                    doc.mount_component::<AnyIcon>(*icon, picture.to_any());
                    doc.set_attr(*icon, "aria-label", label);
                    doc.set_attr(*icon, "title", label);
                    held.clone_from(kind);
                }
                doc.set_text(*title, name);
                fold.set(doc, Detail::Block(block.clone()));
            }
            (Self::Plan(list), LiveBlock::Plan { items }) => draw_plan(doc, *list, items),
            _ => {}
        }
    }
}

fn draw_plan(doc: &mut Document, list: NodeId, items: &[PlanItem]) {
    for child in doc.children(list).to_vec() {
        doc.remove(child);
    }
    for item in items {
        let (class, word) = match item.state {
            PlanState::Todo => ("todo", text::TASK_PLAN_TODO.get()),
            PlanState::Active => ("active", text::TASK_PLAN_ACTIVE.get()),
            PlanState::Done => ("done", text::DONE.get()),
        };
        let row = element(doc, list, Tag::Li, class);
        let mark = element(doc, row, Tag::Span, "task-check");
        doc.set_attr(mark, "role", "img");
        doc.set_attr(mark, "aria-label", word);
        if item.state == PlanState::Done {
            doc.mount_component::<AnyIcon>(mark, Icon::Check.to_any());
        }
        text_element(doc, row, Tag::Span, "task-plan-text", &item.text);
    }
}

struct EntryView {
    /// What the nodes show.
    held: Option<Rc<LiveBlock>>,
    part: Part,
}

impl EntryView {
    fn build(doc: &mut Document, entry: &LiveEntry) -> (NodeId, Self) {
        let node = doc.create(Tag::Div);
        doc.add_class(node, "task-entry");
        doc.set_attr(node, "id", format!("live-{}", entry.id));
        let view = Self {
            held: None,
            part: Part::Empty,
        };
        (node, view)
    }

    fn update(&mut self, doc: &mut Document, node: NodeId, entry: &LiveEntry) {
        if self.held.as_deref() == Some(&entry.block) {
            return;
        }
        if self
            .held
            .as_deref()
            .is_none_or(|held| discriminant(held) != discriminant(&entry.block))
        {
            for child in doc.children(node).to_vec() {
                doc.remove(child);
            }
            self.part = Part::mount(doc, node, &entry.block);
        }
        let block = Rc::new(entry.block.clone());
        self.part.draw(doc, &block);
        self.held = Some(block);
    }
}

/// Which entries of the transcript are drawn.
struct Window {
    limit: usize,
    /// The id of the first entry drawn, which stays while the reader is up.
    first: Option<String>,
    /// The reader asked for the newest entries.
    jump: bool,
}

struct Transcript {
    section: NodeId,
    pane: NodeId,
    earlier: NodeId,
    list: NodeId,
    waiting: NodeId,
    latest: NodeId,
    rows: Keyed<EntryView>,
    window: Rc<RefCell<Window>>,
    /// The task ran while the page was open.
    ran: bool,
}

/// Whether the transcript is scrolled to its end.
fn at_end(doc: &Document, pane: NodeId) -> bool {
    doc.node(pane).scroll.y >= doc.max_scroll(pane).y - AT_END
}

impl Transcript {
    fn mount(doc: &mut Document, parent: NodeId, link: &Link) -> Self {
        let section = section(doc, parent, "task-live", text::TASK_TRANSCRIPT.get());
        let pane = element(doc, section, Tag::Div, "task-transcript");
        doc.set_attr(pane, "id", "task-transcript");
        let [earlier, more] = button(
            doc,
            pane,
            "task-earlier",
            Button::default()
                .label(text::TASK_EARLIER.get())
                .quiet(true)
                .sm(true),
        );
        let list = element(doc, pane, Tag::Div, "task-entries");
        doc.set_attr(list, "id", "task-entries");
        let waiting = text_element(
            doc,
            pane,
            Tag::Div,
            "task-note",
            text::TASK_TRANSCRIPT_WAITING.get(),
        );
        let [latest, jump] = button(
            doc,
            section,
            "task-latest",
            Button::default()
                .label(text::TASK_LATEST.get())
                .quiet(true)
                .sm(true),
        );
        doc.set_attr(latest, "hidden", true);

        let window = Rc::new(RefCell::new(Window {
            limit: WINDOW,
            first: None,
            jump: false,
        }));
        let (held, redraw) = (window.clone(), link.clone());
        doc.on(more, EventKind::Click, move |doc, _| {
            {
                let mut window = held.borrow_mut();
                window.limit += WINDOW;
                window.first = None;
            }
            redraw.send(doc, Intent::Redraw);
        });
        let (held, redraw) = (window.clone(), link.clone());
        doc.on(jump, EventKind::Click, move |doc, _| {
            {
                let mut window = held.borrow_mut();
                window.limit = WINDOW;
                window.jump = true;
            }
            redraw.send(doc, Intent::Redraw);
        });
        doc.on(pane, EventKind::Scroll, move |doc, _| {
            let following = at_end(doc, pane);
            doc.set_attr(latest, "hidden", following);
        });

        Self {
            section,
            pane,
            earlier,
            list,
            waiting,
            latest,
            rows: Keyed::default(),
            window,
            ran: false,
        }
    }

    /// Patches the entries that changed, and stays at the end unless the
    /// reader scrolled up.
    fn draw(&mut self, doc: &mut Document, entries: &[LiveEntry], running: bool) {
        self.ran |= running;
        let shown = running || (self.ran && !entries.is_empty());
        let mut window = self.window.borrow_mut();
        let follow = std::mem::take(&mut window.jump) || at_end(doc, self.pane);
        doc.set_attr(self.section, "hidden", !shown);
        if !shown {
            return;
        }
        let len = entries.len();
        let newest = len.saturating_sub(window.limit);
        let start = match &window.first {
            Some(first) if !follow => entries
                .iter()
                .position(|entry| entry.id == *first)
                .unwrap_or(newest),
            _ => newest,
        };
        let end = if follow {
            len
        } else {
            len.min(start + window.limit + WINDOW)
        };
        let first = entries.get(start).map(|entry| entry.id.as_str());
        if window.first.as_deref() != first {
            window.first = first.map(str::to_owned);
        }
        drop(window);

        self.rows.sync(
            doc,
            self.list,
            &entries[start..end],
            |entry| &entry.id,
            EntryView::build,
            |doc, node, view, entry| view.update(doc, node, entry),
        );
        doc.set_attr(self.earlier, "hidden", start == 0);
        doc.set_attr(self.waiting, "hidden", len != 0);
        doc.set_attr(self.latest, "hidden", follow);
        if follow {
            let pane = self.pane;
            doc.after_layout(pane, move |doc| {
                let end = doc.max_scroll(pane).y;
                doc.set_scroll(pane, 0.0, end);
            });
        }
    }
}

/// One run, from its `## Run` section.
#[derive(Debug, PartialEq, Eq)]
struct Run {
    key: String,
    ended: String,
    host: String,
    runtime: String,
    seconds: Option<i64>,
    status: String,
    report: String,
}

/// Splits a task's body into the request with its decisions, and its runs.
/// A run's heading is `Run <time> · <host> · <runtime> · <seconds>s`, the last
/// part not always there, and its text starts with `**<status>** — `.
fn split_body(body: &str) -> (String, Vec<Run>) {
    let mut starts = vec![0];
    let mut at = 0;
    for line in body.split_inclusive('\n') {
        if at > 0 && (line.starts_with("## Run ") || line.starts_with("## Decision ")) {
            starts.push(at);
        }
        at += line.len();
    }
    starts.push(body.len());
    let mut request = String::new();
    let mut runs = Vec::new();
    for bounds in starts.windows(2) {
        let part = &body[bounds[0]..bounds[1]];
        let Some(part_of_run) = part.strip_prefix("## Run ") else {
            request.push_str(part);
            continue;
        };
        let (heading, text) = part_of_run.split_once('\n').unwrap_or((part_of_run, ""));
        let mut parts = heading.trim_end().split(" · ");
        let mut next = || parts.next().unwrap_or_default().to_owned();
        let (ended, host, runtime) = (next(), next(), next());
        let seconds = next().strip_suffix('s').and_then(|s| s.parse().ok());
        let text = text.trim();
        let (status, report) = text
            .strip_prefix("**")
            .and_then(|rest| rest.split_once("**"))
            .map_or(("", text), |(status, report)| {
                (status, report.trim_start_matches([' ', '—']))
            });
        runs.push(Run {
            key: runs.len().to_string(),
            ended,
            host,
            runtime,
            seconds,
            status: status.to_owned(),
            report: report.to_owned(),
        });
    }
    (request.trim().to_owned(), runs)
}

struct RunRow {
    fold: Fold,
    dot: NodeId,
    result: NodeId,
    who: NodeId,
    took: NodeId,
    ended: NodeId,
    report: String,
}

impl RunRow {
    fn build(doc: &mut Document, run: &Run) -> (NodeId, Self) {
        let node = doc.create(Tag::Div);
        doc.add_class(node, "task-run");
        doc.set_attr(node, "id", format!("run-{}", run.key));
        let fold = Fold::mount(doc, node);
        let dot = state_dot(doc, fold.head, Dot::Done);
        let result = element(doc, fold.head, Tag::Span, "task-kind");
        let who = element(doc, fold.head, Tag::Span, "task-target");
        let took = element(doc, fold.head, Tag::Span, "task-aside");
        let ended = element(doc, fold.head, Tag::Span, "task-aside");
        let row = Self {
            fold,
            dot,
            result,
            who,
            took,
            ended,
            report: String::new(),
        };
        (node, row)
    }

    fn update(&mut self, doc: &mut Document, store: &Store, run: &Run) {
        let (dot, word) = match run.status.as_str() {
            "done" => (Dot::Done, text::DONE.get()),
            "needs_decision" => (Dot::Card, text::TASK_RUN_NEEDS_DECISION.get()),
            "failed" => (Dot::Failed, text::FAILED_TASK.get()),
            "delegated" => (Dot::Waiting, text::TASK_RUN_DELEGATED.get()),
            "waiting" => (Dot::Waiting, text::WAITING.get()),
            "error" => (Dot::Failed, text::TASK_RUN_ERROR.get()),
            other => (Dot::Queued, other),
        };
        set_state_dot(doc, self.dot, dot);
        doc.set_text(self.result, word);
        let who = format!("{} · {}", runtime_name(store, &run.runtime), run.host);
        doc.set_text(self.who, &who);
        let took = run.seconds.map(text::duration).unwrap_or_default();
        doc.set_text(self.took, &took);
        // The month, day and time of `2026-12-30 09:55`.
        doc.set_text(self.ended, run.ended.get(5..).unwrap_or(&run.ended));
        if self.report != run.report {
            self.report.clone_from(&run.report);
            self.fold.set(doc, Detail::Report(run.report.clone()));
        }
    }
}

struct Thread {
    list: NodeId,
    hint: NodeId,
    rows: Keyed<()>,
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

impl Thread {
    fn mount(doc: &mut Document, parent: NodeId, link: &Link, id: &str) -> Self {
        let section = section(doc, parent, "task-thread", text::TASK_THREAD.get());
        doc.set_attr(section, "hidden", false);
        let list = element(doc, section, Tag::Div, "task-messages");
        doc.set_attr(list, "id", "task-messages");
        let line = element(doc, section, Tag::Div, "task-composer-row");
        let composer = doc.mount_component::<Composer>(
            line,
            Composer::default()
                .label(text::TASK_MESSAGE.get())
                .placeholder(text::TASK_MESSAGE.get())
                .min_rows(1)
                .max_rows(8),
        );
        let area = doc
            .component_state::<Composer>(composer)
            .expect("the composer was just mounted")
            .area();
        doc.set_attr(area.input, "id", "task-composer");
        let send = doc.mount_component::<IconButton>(
            line,
            IconButton::default()
                .icon(Icon::Send)
                .label(text::TASK_SEND.get())
                .title(text::TASK_SEND.get()),
        );
        doc.set_attr(send, "id", "task-send");
        let hint = element(doc, section, Tag::Div, "task-note");
        doc.set_attr(hint, "id", "task-hint");

        let project = Rc::new(RefCell::new(None));
        let (handle_link, handle_id, held) = (link.clone(), id.to_owned(), project.clone());
        doc.on_action::<ComposerAction>(composer, move |doc, action| {
            if let ComposerAction::Submit(words) = action
                && post(doc, &handle_link, words, &handle_id, &held)
            {
                area.set_value(doc, "");
            }
            true
        });
        let (handle_link, handle_id, held) = (link.clone(), id.to_owned(), project.clone());
        doc.on(send, EventKind::Click, move |doc, _| {
            let words = area.value(doc);
            if post(doc, &handle_link, &words, &handle_id, &held) {
                area.set_value(doc, "");
            }
        });

        Self {
            list,
            hint,
            rows: Keyed::default(),
            project,
        }
    }

    fn draw(&mut self, doc: &mut Document, store: &Store, task: &TaskView, events: &[HubEvent]) {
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
        // The card shows what was asked.
        let said: Vec<&HubEvent> = events
            .iter()
            .filter(|event| {
                !matches!(
                    event.kind,
                    Happened::Decision | Happened::Menu | Happened::Proposals
                )
            })
            .collect();
        let zone = store.time_zone();
        self.rows.sync(
            doc,
            self.list,
            &said,
            |event| &event.id,
            |doc, event| {
                let node = doc.create(Tag::Div);
                doc.add_class(node, "task-message");
                doc.set_attr(node, "id", format!("msg-{}", event.id));
                let head = element(doc, node, Tag::Div, "task-message-head");
                let from = match event.from.as_str() {
                    "owner" => text::TASK_FROM_OWNER.get(),
                    "hub" => text::TASK_FROM_SYSTEM.get(),
                    id => member_name(store, id),
                };
                text_element(doc, head, Tag::Span, "task-message-from", from);
                text_element(doc, head, Tag::Span, "task-aside", &stamp(event.ts, &zone));
                Markdown::mount(doc, node).set(doc, &event.text);
                (node, ())
            },
            |_, _, _, _| {},
        );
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
    transcript: Transcript,
    runs_section: NodeId,
    runs_list: NodeId,
    runs_rows: Keyed<RunRow>,
    runs: Vec<Run>,
    /// The body the request and the runs were read from.
    body: String,
    thread: Thread,
    /// The change of the task a new `LoadTask` was last sent for.
    reloaded: Option<Timestamp>,
    /// A command failed before the task arrived.
    failed: bool,
}

impl TaskPage {
    pub fn mount(doc: &mut Document, bar: NodeId, view: NodeId, link: &Link, id: &str) -> Self {
        let header = page_header(doc, bar, id);
        let missing = element(doc, view, Tag::Div, "task-missing");
        let state = StateView::mount(doc, missing);
        let page = element(doc, view, Tag::Div, "task-page");
        doc.set_attr(page, "id", "task-page");
        doc.set_attr(page, "hidden", true);
        let head = element(doc, page, Tag::Div, "task-head");
        // A narrow bar cuts the title short, so it stands here in full.
        let title = element(doc, head, Tag::H2, "task-title");
        let standing = Standing::mount(doc, head, link, id);
        let actions = Actions::mount(doc, head, link, id);
        let card_slot = element(doc, head, Tag::Div, "task-card");
        doc.set_attr(card_slot, "id", "task-card");
        let facts = Facts::mount(doc, page, link);
        let main = element(doc, page, Tag::Div, "task-main");
        let request = section(doc, main, "task-request", text::TASK_REQUEST.get());
        let request_text = Markdown::mount(doc, request);
        let family = Family::mount(doc, main);
        let transcript = Transcript::mount(doc, main, link);
        let runs_section = section(doc, main, "task-runs", text::TASK_RUNS.get());
        let runs_list = element(doc, runs_section, Tag::Div, "task-run-list");
        let thread = Thread::mount(doc, main, link, id);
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
            transcript,
            runs_section,
            runs_list,
            runs_rows: Keyed::default(),
            runs: Vec::new(),
            body: String::new(),
            thread,
            reloaded: None,
            failed: false,
        }
    }

    /// Shows the card the task waits on; once answered it stays, as answered.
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
    }

    /// Everything of the page but the transcript.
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
        self.facts.draw(doc, ctx, task, used);
        self.family.draw(doc, ctx, &self.link, task, children);

        doc.set_attr(self.runs_section, "hidden", self.runs.is_empty());
        self.runs_rows.sync(
            doc,
            self.runs_list,
            &self.runs,
            |run| &run.key,
            RunRow::build,
            |doc, _, row, run| row.update(doc, store, run),
        );
        let events = detail.map_or(&[][..], |detail| detail.events.as_slice());
        self.thread.draw(doc, store, task, events);
    }
}

impl View for TaskPage {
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
        // A streamed entry changes nothing but the transcript.
        if changes != Changes::LIVE {
            self.draw_task(doc, ctx, task);
        }
        let entries = store.live.get(&self.id).map_or(&[][..], Vec::as_slice);
        self.transcript
            .draw(doc, entries, task.state == TaskState::Active);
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
    fn a_body_splits_into_the_request_and_its_runs() {
        let body = "Fix the flicker.\n\n\
                    ## Run 2026-12-30 09:55 · mac · claude · 420s\n\n\
                    **error** — timed out\n\n## Notes\n\nkept with the run\n\n\
                    ## Decision D-1 · owner\n\nA\n\n\
                    ## Run 2026-12-30 11:00 · nuc · omp\n\n**done** — fixed\n";
        let (request, runs) = split_body(body);
        assert_eq!(request, "Fix the flicker.\n\n## Decision D-1 · owner\n\nA");
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].seconds, Some(420));
        assert_eq!(runs[0].status, "error");
        assert_eq!(runs[0].report, "timed out\n\n## Notes\n\nkept with the run");
        assert_eq!(runs[1].seconds, None);
        assert_eq!(
            (runs[1].host.as_str(), runs[1].runtime.as_str()),
            ("nuc", "omp")
        );
    }
}
