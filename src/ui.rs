//! Pieces the shell and the pages share: dots, times, the page header, keyed
//! lists and the loading and empty states.

use brayer::{
    icons::Icon,
    kit::{Empty, PlaceholderShape},
    ui::{Document, NodeId, Tag},
};
use jiff::{Timestamp, tz::TimeZone};
use niuma_core::{Hold, TaskState, TaskView};

use crate::text;

/// Appends a `tag` of class `class` to `parent`; an empty class is none.
pub fn element(doc: &mut Document, parent: NodeId, tag: Tag, class: &str) -> NodeId {
    let node = doc.create(tag);
    if !class.is_empty() {
        doc.add_class(node, class);
    }
    doc.append(parent, node);
    node
}

/// Appends `<tag class="…">text</tag>` and returns the element.
pub fn text_element(
    doc: &mut Document,
    parent: NodeId,
    tag: Tag,
    class: &str,
    text: &str,
) -> NodeId {
    let node = element(doc, parent, tag, class);
    doc.append_text(node, text);
    node
}

/// The element with this id under `root`: the same page may be in two tiles.
pub fn find_within(doc: &Document, root: NodeId, id: &str) -> Option<NodeId> {
    let named = doc
        .attr(root, "id")
        .and_then(|held| held.text())
        .is_some_and(|held| held == id);
    if named {
        return Some(root);
    }
    doc.children(root)
        .iter()
        .find_map(|&child| find_within(doc, child, id))
}

/// What a state dot says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dot {
    /// A card waits for the owner.
    Card,
    Running,
    Queued,
    Waiting,
    Done,
    Failed,
    Rejected,
}

impl Dot {
    const ALL: [Self; 7] = [
        Self::Card,
        Self::Running,
        Self::Queued,
        Self::Waiting,
        Self::Done,
        Self::Failed,
        Self::Rejected,
    ];

    const fn class(self) -> &'static str {
        match self {
            Self::Card => "s-card",
            Self::Running => "live",
            Self::Queued => "s-queued",
            Self::Waiting => "s-waiting",
            Self::Done => "done",
            Self::Failed => "s-failed",
            Self::Rejected => "s-rejected",
        }
    }
}

impl From<TaskState> for Dot {
    fn from(state: TaskState) -> Self {
        match state {
            TaskState::Proposed | TaskState::Blocked => Self::Card,
            TaskState::Active => Self::Running,
            TaskState::Inbox => Self::Queued,
            TaskState::Waiting => Self::Waiting,
            TaskState::Done => Self::Done,
            TaskState::Failed => Self::Failed,
            TaskState::Rejected => Self::Rejected,
        }
    }
}

pub fn state_dot(doc: &mut Document, parent: NodeId, dot: Dot) -> NodeId {
    let node = element(doc, parent, Tag::Span, "sdot");
    doc.add_class(node, dot.class());
    node
}

pub fn set_state_dot(doc: &mut Document, node: NodeId, dot: Dot) {
    for other in Dot::ALL {
        doc.toggle_class(node, other.class(), other == dot);
    }
}

/// The classes of the series colors a project picks from.
const COLORS: [&str; 6] = ["pc-0", "pc-1", "pc-2", "pc-3", "pc-4", "pc-5"];

/// A project's color dot; none draws the ring of the work without a project.
pub fn project_dot(doc: &mut Document, parent: NodeId, color: Option<u8>) -> NodeId {
    let node = element(doc, parent, Tag::Span, "pdot");
    set_project_color(doc, node, color);
    node
}

pub fn set_project_color(doc: &mut Document, node: NodeId, color: Option<u8>) {
    let color = color.map(|c| usize::from(c) % COLORS.len());
    for (at, class) in COLORS.into_iter().enumerate() {
        doc.toggle_class(node, class, color == Some(at));
    }
}

/// `HH:MM` in `zone`.
pub fn clock(time: Timestamp, zone: &TimeZone) -> String {
    let local = time.to_zoned_datetime(zone.clone());
    format!("{:02}:{:02}", local.hour(), local.minute())
}

/// Whole seconds from `then` to `now`, never negative.
pub fn seconds_since(now: Timestamp, then: Timestamp) -> i64 {
    now.duration_since(then).as_secs().max(0)
}

/// How long ago `then` was, in words.
pub fn relative_time(now: Timestamp, then: Timestamp) -> String {
    text::ago(seconds_since(now, then))
}

/// Why a queued task has not started.
pub fn hold_text(hold: &Hold, zone: &TimeZone) -> String {
    let at = |time: &Timestamp| clock(*time, zone);
    match hold {
        Hold::Rest { until } if *until == Timestamp::MAX => text::RESTING.get().to_owned(),
        Hold::Rest { until } => text::hold_rest(&at(until)),
        Hold::NoHost { needs } => text::hold_no_host(needs),
        Hold::NoAccount { until } => text::hold_no_account(until.as_ref().map(at).as_deref()),
        Hold::Retry { until } => text::hold_retry(&at(until)),
        Hold::Archived => text::HOLD_ARCHIVED.get().to_owned(),
        Hold::Planning => text::HOLD_PLANNING.get().to_owned(),
    }
}

/// A task's state in words.
pub fn state_word(task: &TaskView) -> &'static str {
    match task.state {
        TaskState::Inbox => text::QUEUED.get(),
        TaskState::Proposed => text::PROPOSED.get(),
        TaskState::Blocked => text::BLOCKED.get(),
        TaskState::Active => text::TASK_RUNNING.get(),
        TaskState::Waiting => text::WAITING.get(),
        TaskState::Done => text::DONE.get(),
        TaskState::Failed => text::FAILED_TASK.get(),
        TaskState::Rejected => text::REJECTED.get(),
    }
}

/// A page's title row in the bar.
#[derive(Clone, Copy, Debug)]
pub struct Header {
    pub title: NodeId,
    /// A quiet line after the title.
    pub meta: NodeId,
    /// The page's buttons, at the far end.
    pub actions: NodeId,
}

pub fn page_header(doc: &mut Document, bar: NodeId, title: &str) -> Header {
    let heading = text_element(doc, bar, Tag::H1, "page-title", title);
    doc.set_attr(heading, "id", "page-title");
    let meta = element(doc, bar, Tag::Span, "page-meta");
    doc.set_attr(meta, "id", "page-meta");
    let actions = element(doc, bar, Tag::Div, "page-actions");
    Header {
        title: heading,
        meta,
        actions,
    }
}

/// The children of one element, one per key, kept in the order of the data.
/// A node stays for as long as its key does, so it keeps its focus and only
/// what changed in it is written.
pub struct Keyed<H> {
    rows: Vec<(String, NodeId, H)>,
}

impl<H> Default for Keyed<H> {
    fn default() -> Self {
        Self { rows: Vec::new() }
    }
}

impl<H> Keyed<H> {
    /// Makes `parent`, which holds only these rows, show `items`. `build`
    /// makes a detached node for a new key; `update` runs for every item.
    pub fn sync<T>(
        &mut self,
        doc: &mut Document,
        parent: NodeId,
        items: &[T],
        key: impl Fn(&T) -> &str,
        mut build: impl FnMut(&mut Document, &T) -> (NodeId, H),
        mut update: impl FnMut(&mut Document, NodeId, &mut H, &T),
    ) {
        self.rows.retain(|(held, node, _)| {
            let keep = items.iter().any(|item| key(item) == held);
            if !keep {
                doc.remove(*node);
            }
            keep
        });
        for (at, item) in items.iter().enumerate() {
            let wanted = key(item);
            let found = match self.rows.iter().position(|(held, ..)| held == wanted) {
                Some(found) => found,
                None => {
                    let (node, handle) = build(doc, item);
                    self.rows.push((wanted.to_owned(), node, handle));
                    self.rows.len() - 1
                }
            };
            self.rows.swap(at, found);
            let (_, node, handle) = &mut self.rows[at];
            let before = doc.children(parent).get(at).copied();
            if before != Some(*node) {
                doc.insert_before(parent, *node, before);
            }
            update(doc, *node, handle, item);
        }
    }
}

/// What a page shows in place of its content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    Loading,
    Message {
        icon: Icon,
        title: String,
        body: String,
    },
}

/// The loading or empty state of a page, patched when what it says changes.
pub struct StateView {
    host: NodeId,
    node: NodeId,
    shown: Option<Shown>,
}

impl StateView {
    pub fn mount(doc: &mut Document, parent: NodeId) -> Self {
        let host = element(doc, parent, Tag::Div, "state");
        Self {
            host,
            node: host,
            shown: None,
        }
    }

    pub fn show(&mut self, doc: &mut Document, shown: Shown) {
        if self.shown.as_ref() == Some(&shown) {
            return;
        }
        match &shown {
            Shown::Loading => {
                self.clear(doc);
                self.node = element(doc, self.host, Tag::Div, "skeleton");
                Empty::placeholder(doc, self.node, PlaceholderShape::Rows(4), 7);
            }
            Shown::Message { icon, title, body } => {
                let empty = Empty::default()
                    .icon(*icon)
                    .title(title.as_str())
                    .body(body.as_str());
                if matches!(self.shown, Some(Shown::Message { .. })) {
                    doc.patch_component::<Empty>(self.node, empty);
                } else {
                    self.clear(doc);
                    self.node = doc.mount_component::<Empty>(self.host, empty);
                }
            }
        }
        self.shown = Some(shown);
    }

    fn clear(&mut self, doc: &mut Document) {
        if self.shown.is_some() {
            doc.remove(self.node);
        }
    }
}
