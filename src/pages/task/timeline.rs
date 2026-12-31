//! What happened on a task in the order it happened: the messages of its
//! thread, its finished runs, and the session's transcript as it is written.

use std::{cell::RefCell, mem::discriminant, rc::Rc};

use brayer::{
    icons::{AnyIcon, Icon},
    kit::{Button, IconButton},
    ui::{Document, EventKind, NodeId, Tag},
};
use jiff::{SignedDuration, Timestamp, civil::DateTime, tz::TimeZone};
use niuma_core::{HubEvent, LiveBlock, LiveEntry, PlanItem, PlanState, ToolStatus};

use super::{button, stamp};
use crate::{
    agent::{logo, show_logo},
    markdown::{Markdown, fenced},
    output::{self, Form},
    pages::tasks::{member_name, runtime_name},
    shell::{Intent, Link},
    state::Store,
    text,
    ui::{Dot, Keyed, element, set_state_dot, state_dot, text_element},
};

/// Items drawn at once; asking for earlier ones adds as many.
const WINDOW: usize = 200;
/// How far from its end the page still counts as following it.
const AT_END: f32 = 24.0;
/// The lines of a running tool's output shown under it.
const TAIL: usize = 6;

/// What opens under a head.
enum Detail {
    Nothing,
    /// Markdown, and whether more of it comes.
    Words(String, bool),
    /// A tool call of the transcript.
    Tool(Rc<LiveBlock>),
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
        Detail::Words(words, more) => markdown
            .get_or_insert_with(|| Markdown::mount(doc, body))
            .show(doc, words, *more),
        Detail::Tool(block) => {
            for child in doc.children(body).to_vec() {
                doc.remove(child);
            }
            tool_detail(doc, body, block);
        }
        Detail::Nothing => {}
    }
}

/// What a tool was asked and what it gave.
fn tool_detail(doc: &mut Document, body: NodeId, block: &LiveBlock) {
    let LiveBlock::Tool {
        title,
        kind,
        output,
        locations,
        ..
    } = block
    else {
        return;
    };
    text_element(doc, body, Tag::Div, "task-label", text::TOOL_INPUT.get());
    if kind == "execute" {
        Markdown::mount(doc, body).set(doc, &fenced("sh", title));
    } else {
        let input = element(doc, body, Tag::Pre, "task-pre");
        doc.append_text(input, title);
        for location in locations {
            doc.append_text(input, "\n");
            doc.append_text(input, location);
        }
    }
    if output.is_empty() {
        let none = text::TOOL_NO_OUTPUT.get();
        text_element(doc, body, Tag::Div, "task-label", none);
        return;
    }
    let drawn = output::read(kind, output, locations);
    let label = match drawn.0 {
        Form::Diff => text::TOOL_DIFF.get(),
        Form::Document | Form::Terminal => text::TOOL_OUTPUT.get(),
    };
    text_element(doc, body, Tag::Div, "task-label", label);
    output::draw(doc, body, &drawn);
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

/// A tool call: its state, what it does, the lines it changed, and the end of
/// its output while it runs.
struct ToolPart {
    fold: Fold,
    status: NodeId,
    icon: NodeId,
    kind: String,
    title: NodeId,
    added: NodeId,
    removed: NodeId,
    tail: NodeId,
}

impl ToolPart {
    fn mount(doc: &mut Document, node: NodeId) -> Self {
        let fold = Fold::mount(doc, node);
        let status = state_dot(doc, fold.head, Dot::Queued);
        let icon = element(doc, fold.head, Tag::Span, "task-tool-icon");
        let title = element(doc, fold.head, Tag::Span, "task-target");
        let added = element(doc, fold.head, Tag::Span, "task-added");
        let removed = element(doc, fold.head, Tag::Span, "task-removed");
        let tail = element(doc, node, Tag::Pre, "task-tail");
        Self {
            fold,
            status,
            icon,
            kind: String::new(),
            title,
            added,
            removed,
            tail,
        }
    }

    fn draw(&mut self, doc: &mut Document, block: &Rc<LiveBlock>) {
        let LiveBlock::Tool {
            title,
            kind,
            status,
            output,
            ..
        } = &**block
        else {
            return;
        };
        let (dot, word) = match status {
            ToolStatus::Pending => (Dot::Queued, text::TOOL_PENDING.get()),
            ToolStatus::Running => (Dot::Running, text::TOOL_RUNNING.get()),
            ToolStatus::Done => (Dot::Done, text::DONE.get()),
            ToolStatus::Failed => (Dot::Failed, text::FAILED_TASK.get()),
            ToolStatus::Cancelled => (Dot::Rejected, text::REJECTED.get()),
        };
        set_state_dot(doc, self.status, dot);
        doc.set_attr(self.status, "aria-label", word);
        if self.kind != *kind {
            for child in doc.children(self.icon).to_vec() {
                doc.remove(child);
            }
            let (picture, label) = tool_icon(kind);
            doc.mount_component::<AnyIcon>(self.icon, picture.to_any());
            doc.set_attr(self.icon, "aria-label", label);
            doc.set_attr(self.icon, "title", label);
            self.kind.clone_from(kind);
        }
        doc.set_text(self.title, title);
        let (added, removed) = output::changed_lines(kind, output);
        for (node, sign, count) in [(self.added, '+', added), (self.removed, '−', removed)] {
            doc.set_attr(node, "hidden", count == 0);
            doc.set_text(node, &format!("{sign}{count}"));
        }
        let tail = match status {
            ToolStatus::Running => output::tail(output, TAIL),
            _ => String::new(),
        };
        doc.set_attr(self.tail, "hidden", tail.is_empty());
        doc.set_text(self.tail, &tail);
        self.fold.set(doc, Detail::Tool(block.clone()));
    }
}

/// The nodes of one entry of the transcript.
enum Part {
    Empty,
    Notice(NodeId),
    Message(Box<Markdown>),
    /// Instructions or a thought: a line that opens to all of it.
    Words {
        fold: Fold,
        line: NodeId,
    },
    Tool(Box<ToolPart>),
    Plan(NodeId),
}

/// The line that stands for `text`: its first, or its last while it grows.
fn gist(text: &str, last: bool) -> &str {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let line = if last {
        lines.next_back()
    } else {
        lines.next()
    };
    line.unwrap_or_default().trim_matches(['*', '#', ' '])
}

impl Part {
    fn words(doc: &mut Document, node: NodeId, kind: &str) -> Self {
        let fold = Fold::mount(doc, node);
        doc.add_class(fold.head, "quiet");
        doc.add_class(fold.body, "quiet");
        text_element(doc, fold.head, Tag::Span, "task-kind", kind);
        let line = element(doc, fold.head, Tag::Span, "task-target");
        Self::Words { fold, line }
    }

    fn mount(doc: &mut Document, node: NodeId, block: &LiveBlock) -> Self {
        match block {
            LiveBlock::Prompt { .. } => Self::words(doc, node, text::TASK_PROMPT.get()),
            LiveBlock::Thought { .. } => Self::words(doc, node, text::TASK_THOUGHT.get()),
            LiveBlock::Notice { .. } => Self::Notice(element(doc, node, Tag::Div, "task-notice")),
            LiveBlock::Message { .. } => Self::Message(Box::new(Markdown::mount(doc, node))),
            LiveBlock::Tool { .. } => Self::Tool(Box::new(ToolPart::mount(doc, node))),
            LiveBlock::Plan { .. } => {
                let plan = element(doc, node, Tag::Div, "task-plan");
                text_element(doc, plan, Tag::Div, "task-label", text::TASK_PLAN.get());
                Self::Plan(element(doc, plan, Tag::Ul, "task-plan-items"))
            }
        }
    }

    /// `live` while the agent is still at this entry.
    fn draw(&mut self, doc: &mut Document, block: &Rc<LiveBlock>, live: bool) {
        match (self, &**block) {
            (Self::Notice(node), LiveBlock::Notice { text }) => doc.set_text(*node, text),
            (Self::Message(markdown), LiveBlock::Message { text }) => {
                markdown.show(doc, text, live);
            }
            (Self::Words { fold, line }, LiveBlock::Prompt { text }) => {
                doc.set_text(*line, gist(text, false));
                fold.set(doc, Detail::Words(text.clone(), false));
            }
            (Self::Words { fold, line }, LiveBlock::Thought { text }) => {
                doc.set_text(*line, gist(text, live));
                fold.set(doc, Detail::Words(text.clone(), live));
            }
            (Self::Tool(tool), LiveBlock::Tool { .. }) => tool.draw(doc, block),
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
    live: bool,
    part: Part,
}

impl EntryView {
    fn build(doc: &mut Document, entry: &LiveEntry) -> (NodeId, Self) {
        let node = doc.create(Tag::Div);
        doc.add_class(node, "task-entry");
        doc.set_attr(node, "id", format!("live-{}", entry.id));
        let view = Self {
            held: None,
            live: false,
            part: Part::Empty,
        };
        (node, view)
    }

    fn update(&mut self, doc: &mut Document, node: NodeId, entry: &LiveEntry, live: bool) {
        let same = self.held.as_deref() == Some(&entry.block);
        if same && self.live == live {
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
        let block = match self.held.take() {
            Some(held) if same => held,
            _ => Rc::new(entry.block.clone()),
        };
        doc.toggle_class(node, "now", live);
        self.part.draw(doc, &block, live);
        self.held = Some(block);
        self.live = live;
    }
}

/// One run, from its `## Run` section.
#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    pub key: String,
    pub ended: String,
    pub host: String,
    pub runtime: String,
    pub seconds: Option<i64>,
    pub status: String,
    pub report: String,
}

impl Run {
    /// When it ended. Its section names the minute, so it stands after all of
    /// that minute, but before the run that is under way since `started`.
    fn at(&self, zone: &TimeZone, started: Option<Timestamp>) -> Timestamp {
        let minute = DateTime::strptime("%Y-%m-%d %H:%M", &self.ended)
            .and_then(|time| zone.to_timestamp(time));
        let Ok(minute) = minute else {
            return Timestamp::MIN;
        };
        let end = minute + SignedDuration::from_secs(59);
        match started {
            Some(started) if started >= minute => end.min(started),
            _ => end,
        }
    }
}

/// Splits a task's body into the request with its decisions, and its runs.
/// A run's heading is `Run <time> · <host> · <runtime> · <seconds>s`, the last
/// part not always there, and its text starts with `**<status>** — `.
pub fn split_body(body: &str) -> (String, Vec<Run>) {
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
            key: format!("run-{}", runs.len()),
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

/// A finished run: how it ended, who worked, and its report.
struct RunRow {
    dot: NodeId,
    result: NodeId,
    logo: NodeId,
    who: NodeId,
    took: NodeId,
    ended: NodeId,
    report: Markdown,
}

impl RunRow {
    fn build(doc: &mut Document, run: &Run) -> (NodeId, Self) {
        let node = doc.create(Tag::Div);
        doc.add_class(node, "task-run");
        doc.set_attr(node, "id", run.key.clone());
        let head = element(doc, node, Tag::Div, "task-run-head");
        let dot = state_dot(doc, head, Dot::Done);
        let result = element(doc, head, Tag::Span, "task-kind");
        let logo = element(doc, head, Tag::Span, "agent-logo");
        let who = element(doc, head, Tag::Span, "task-target");
        let took = element(doc, head, Tag::Span, "task-aside");
        let ended = element(doc, head, Tag::Span, "task-aside");
        let row = Self {
            dot,
            result,
            logo,
            who,
            took,
            ended,
            report: Markdown::mount(doc, node),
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
        doc.set_text(self.result, &text::run_ended(word));
        show_logo(doc, self.logo, logo(&run.runtime, None));
        let who = format!("{} · {}", runtime_name(store, &run.runtime), run.host);
        doc.set_text(self.who, &who);
        let took = run.seconds.map(text::duration).unwrap_or_default();
        doc.set_text(self.took, &took);
        // The month, day and time of `2026-12-30 09:55`.
        doc.set_text(self.ended, run.ended.get(5..).unwrap_or(&run.ended));
        self.report.set(doc, &run.report);
    }
}

/// A message of the task's thread.
fn build_message(doc: &mut Document, store: &Store, event: &HubEvent) -> NodeId {
    let node = doc.create(Tag::Div);
    doc.add_class(node, "task-message");
    doc.set_attr(node, "id", format!("msg-{}", event.id));
    let from = match event.from.as_str() {
        "owner" => {
            doc.add_class(node, "own");
            text::TASK_FROM_OWNER.get()
        }
        "hub" => {
            doc.add_class(node, "system");
            text::TASK_FROM_SYSTEM.get()
        }
        id => member_name(store, id),
    };
    let head = element(doc, node, Tag::Div, "task-message-head");
    text_element(doc, head, Tag::Span, "task-message-from", from);
    let time = stamp(event.ts, &store.time_zone());
    text_element(doc, head, Tag::Span, "task-aside", &time);
    Markdown::mount(doc, node).set(doc, &event.text);
    node
}

/// Something that happened.
enum Item<'a> {
    Run(&'a Run),
    Message(&'a HubEvent),
    /// The agent is still at it when true.
    Entry(&'a LiveEntry, bool),
}

impl Item<'_> {
    fn key(&self) -> &str {
        match self {
            Self::Run(run) => &run.key,
            Self::Message(event) => &event.id,
            Self::Entry(entry, _) => &entry.id,
        }
    }
}

enum Row {
    Run(Box<RunRow>),
    Message,
    Entry(Box<EntryView>),
}

/// Everything known of what happened.
pub struct Happened<'a> {
    pub runs: &'a [Run],
    /// The messages of the thread, oldest first.
    pub messages: Vec<&'a HubEvent>,
    pub entries: &'a [LiveEntry],
    /// The task runs now.
    pub running: bool,
    pub started: Option<Timestamp>,
}

impl<'a> Happened<'a> {
    fn items(&self, zone: &TimeZone) -> Vec<Item<'a>> {
        let started = self.started.filter(|_| self.running);
        let last = self.entries.len().saturating_sub(1);
        let mut items: Vec<(Timestamp, Item<'a>)> =
            Vec::with_capacity(self.runs.len() + self.messages.len() + self.entries.len());
        items.extend(
            self.runs
                .iter()
                .map(|run| (run.at(zone, started), Item::Run(run))),
        );
        items.extend(self.messages.iter().map(|&m| (m.ts, Item::Message(m))));
        items.extend(self.entries.iter().enumerate().map(|(at, entry)| {
            let live = self.running && at == last;
            (entry.ts, Item::Entry(entry, live))
        }));
        items.sort_by_key(|(at, _)| *at);
        items.into_iter().map(|(_, item)| item).collect()
    }
}

/// Which items are drawn.
struct Window {
    limit: usize,
    /// The key of the first item drawn, which stays while the reader is up.
    first: Option<String>,
    /// The newest items are wanted wherever the reader is.
    jump: bool,
}

/// Brings the newest items back in sight at the next change.
#[derive(Clone)]
pub struct Jump(Rc<RefCell<Window>>);

impl Jump {
    pub fn to_end(&self) {
        let mut window = self.0.borrow_mut();
        window.limit = WINDOW;
        window.jump = true;
    }
}

pub struct Timeline {
    root: NodeId,
    /// What scrolls: the whole page.
    pane: NodeId,
    earlier: NodeId,
    list: NodeId,
    waiting: NodeId,
    latest: NodeId,
    rows: Keyed<Row>,
    window: Rc<RefCell<Window>>,
}

/// Whether `pane` is scrolled to its end.
fn at_end(doc: &Document, pane: NodeId) -> bool {
    doc.node(pane).scroll.y >= doc.max_scroll(pane).y - AT_END
}

/// Scrolls `pane` to its end once what changed is laid out.
fn scroll_to_end(doc: &mut Document, pane: NodeId) {
    doc.after_layout(pane, move |doc| {
        let end = doc.max_scroll(pane).y;
        doc.set_scroll(pane, 0.0, end);
    });
}

/// Keeps the end of `pane` in sight while something under it grows.
pub fn hold_end(doc: &mut Document, pane: NodeId) {
    if at_end(doc, pane) {
        scroll_to_end(doc, pane);
    }
}

impl Timeline {
    /// `dock` floats over the end of `pane` and holds the way back to it.
    pub fn mount(
        doc: &mut Document,
        parent: NodeId,
        pane: NodeId,
        dock: NodeId,
        link: &Link,
    ) -> Self {
        let root = element(doc, parent, Tag::Section, "task-timeline");
        doc.set_attr(root, "id", "task-timeline");
        doc.set_attr(root, "role", "log");
        doc.set_attr(root, "aria-label", text::TASK_TRANSCRIPT.get());
        let [earlier, more] = button(
            doc,
            root,
            "task-earlier",
            Button::default()
                .label(text::TASK_EARLIER.get())
                .quiet(true)
                .sm(true),
        );
        let list = element(doc, root, Tag::Div, "task-entries");
        doc.set_attr(list, "id", "task-entries");
        let connecting = text::TASK_TRANSCRIPT_WAITING.get();
        let waiting = text_element(doc, root, Tag::Div, "task-note", connecting);
        let float = element(doc, dock, Tag::Div, "task-latest-dock");
        let latest = doc.mount_component::<IconButton>(
            float,
            IconButton::default()
                .icon(Icon::ArrowDown)
                .label(text::TASK_LATEST.get())
                .title(text::TASK_LATEST.get()),
        );
        doc.add_class(latest, "task-latest");
        doc.set_attr(latest, "id", "task-latest");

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
        let (jump, redraw) = (Jump(window.clone()), link.clone());
        doc.on(latest, EventKind::Click, move |doc, _| {
            jump.to_end();
            redraw.send(doc, Intent::Redraw);
        });
        doc.on(pane, EventKind::Scroll, move |doc, _| {
            let away = !at_end(doc, pane);
            doc.toggle_class(latest, "on", away);
        });

        Self {
            root,
            pane,
            earlier,
            list,
            waiting,
            latest,
            rows: Keyed::default(),
            window,
        }
    }

    pub fn jump(&self) -> Jump {
        Jump(self.window.clone())
    }

    /// Whether the end of the page is to stay in sight. Asked before anything
    /// on the page changes.
    pub fn follows(&self, doc: &Document) -> bool {
        std::mem::take(&mut self.window.borrow_mut().jump) || at_end(doc, self.pane)
    }

    /// Patches what changed, and goes to the end when it is to `follow`.
    pub fn draw(&mut self, doc: &mut Document, store: &Store, all: &Happened<'_>, follow: bool) {
        let items = all.items(&store.time_zone());
        let len = items.len();
        // A task nothing happened on yet is read from its top.
        let follow = follow && len > 0;
        doc.set_attr(self.root, "hidden", len == 0 && !all.running);
        doc.set_attr(
            self.waiting,
            "hidden",
            !all.running || !all.entries.is_empty(),
        );
        let mut window = self.window.borrow_mut();
        let newest = len.saturating_sub(window.limit);
        let start = match &window.first {
            Some(first) if !follow => items
                .iter()
                .position(|item| item.key() == first)
                .unwrap_or(newest),
            _ => newest,
        };
        let end = if follow {
            len
        } else {
            len.min(start + window.limit + WINDOW)
        };
        let first = items.get(start).map(Item::key);
        if window.first.as_deref() != first {
            window.first = first.map(str::to_owned);
        }
        drop(window);

        self.rows.sync(
            doc,
            self.list,
            &items[start..end],
            Item::key,
            |doc, item| match item {
                Item::Run(run) => {
                    let (node, row) = RunRow::build(doc, run);
                    (node, Row::Run(Box::new(row)))
                }
                Item::Message(event) => (build_message(doc, store, event), Row::Message),
                Item::Entry(entry, _) => {
                    let (node, view) = EntryView::build(doc, entry);
                    (node, Row::Entry(Box::new(view)))
                }
            },
            |doc, node, row, item| match (row, item) {
                (Row::Run(row), Item::Run(run)) => row.update(doc, store, run),
                (Row::Entry(view), Item::Entry(entry, live)) => {
                    view.update(doc, node, entry, *live);
                }
                _ => {}
            },
        );
        doc.set_attr(self.earlier, "hidden", start == 0);
        if follow {
            doc.remove_class(self.latest, "on");
            scroll_to_end(doc, self.pane);
        } else {
            let (pane, latest) = (self.pane, self.latest);
            doc.after_layout(pane, move |doc| {
                let away = !at_end(doc, pane);
                doc.toggle_class(latest, "on", away);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(time: &str) -> Timestamp {
        format!("2026-12-30T{time}Z").parse().unwrap()
    }

    fn entry(id: &str, time: &str) -> LiveEntry {
        LiveEntry {
            id: id.to_owned(),
            ts: at(time),
            block: LiveBlock::Notice {
                text: String::new(),
            },
        }
    }

    #[test]
    fn a_body_splits_into_the_request_and_its_runs() {
        let body = "Fix the flicker.\n\n\
                    ## Run 2026-12-30 09:55 · mac · claude · 125s\n\n**failed** — no\n\n\
                    ## Decision D-1 · owner\n\nA\n\n\
                    ## Run 2026-12-30 11:00 · nuc · omp\n\n**done** — fixed\n";
        let (request, runs) = split_body(body);
        assert_eq!(request, "Fix the flicker.\n\n## Decision D-1 · owner\n\nA");
        let seen: Vec<_> = runs
            .iter()
            .map(|run| (run.status.as_str(), run.seconds, run.report.as_str()))
            .collect();
        assert_eq!(seen, [("failed", Some(125), "no"), ("done", None, "fixed")]);
    }

    #[test]
    fn a_run_stands_after_what_it_did_and_before_the_next() {
        let (_, runs) = split_body(
            "Do it.\n\n## Run 2026-12-30 09:55 · mac · claude\n\n**error** — a\n\n\
             ## Run 2026-12-30 10:00 · mac · claude\n\n**waiting** — b\n",
        );
        let entries = [
            entry("a", "09:55:40"),
            entry("b", "09:59:10"),
            // The third run began in the minute the second ended.
            entry("c", "10:00:20"),
        ];
        let mut all = Happened {
            runs: &runs,
            messages: Vec::new(),
            entries: &entries,
            running: true,
            started: Some(at("10:00:15")),
        };
        let order = |all: &Happened<'_>| -> Vec<String> {
            all.items(&TimeZone::UTC)
                .iter()
                .map(|item| item.key().to_owned())
                .collect()
        };
        assert_eq!(order(&all), ["a", "run-0", "b", "run-1", "c"]);
        // Once it ended too, its own section is there and the minute decides.
        all.running = false;
        assert_eq!(order(&all), ["a", "run-0", "b", "c", "run-1"]);
    }

    #[test]
    fn a_growing_thought_shows_its_last_line() {
        let text = "**先看日志**\n\n再看代码\n";
        assert_eq!(gist(text, false), "先看日志");
        assert_eq!(gist(text, true), "再看代码");
    }
}
