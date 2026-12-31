//! What the panel shows. Each page puts its header into the bar and its
//! content into the view, and patches both when the data changes.

pub mod automation;
pub mod board;
pub mod chat;
pub mod files;
pub mod hosts;
pub mod login;
pub mod overview;
pub mod pick;
pub mod project;
pub mod project_settings;
pub mod reports;
pub mod settings;
pub mod task;
pub mod tasks;

use brayer::{
    kit::{Button, Segmented, SegmentedAction},
    ui::{Document, EventKind, NodeId, Tag},
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::{
    access::Alerts,
    shell::{Intent, Link},
    state::{Changes, Command, Store, TaskQuery},
    text,
    ui::{element, find_within},
};

/// The folder of the data folder the reports page lists.
pub const REPORTS: &str = "reports/";
/// Tasks per page of `LoadTasks`.
pub const TASKS_PAGE: u32 = 50;
/// Deliveries per page of `LoadDeliveries`.
pub const DELIVERIES_PAGE: u32 = 50;

/// How the work of the overview or of a project shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// The overview's inbox, a project's channel.
    #[default]
    Main,
    Board,
    List,
}

impl Mode {
    const ALL: [Self; 3] = [Self::Main, Self::Board, Self::List];

    const fn value(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Board => "board",
            Self::List => "list",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    /// Where a new tile's page is chosen; it stays out of the history.
    Pick,
    Overview(Mode),
    /// By slug.
    Project(String, Mode),
    /// The channel of the whole team, outside any project.
    Chat,
    /// By slug.
    ProjectSettings(String),
    /// By id.
    Task(String),
    /// A file in the workspace a task has on a machine.
    File {
        host: String,
        task: String,
        path: String,
    },
    Automation,
    Reports,
    Hosts,
    Settings(settings::Section),
    Login,
}

impl Page {
    /// What to ask the backend for when the page opens; the rest arrives with
    /// the status.
    pub fn load(&self) -> Vec<Command> {
        match self {
            Self::Task(id) => vec![Command::LoadTask { id: id.clone() }],
            Self::File { host, task, path } => files::looks(host, task, path),
            Self::Overview(Mode::List) => vec![load_tasks(None)],
            Self::Project(slug, Mode::List) => vec![load_tasks(Some(slug.clone()))],
            Self::Automation => vec![
                Command::LoadHooks,
                Command::LoadDeliveries {
                    before: None,
                    limit: DELIVERIES_PAGE,
                },
            ],
            Self::Reports => vec![Command::ListFiles {
                prefix: REPORTS.to_owned(),
            }],
            Self::Settings(settings::Section::Accounts) => vec![Command::LoadSecrets],
            Self::Hosts | Self::Settings(settings::Section::General) => vec![Command::LoadRelease],
            _ => Vec::new(),
        }
    }
}

fn load_tasks(project: Option<String>) -> Command {
    Command::LoadTasks(TaskQuery {
        project,
        limit: TASKS_PAGE,
        ..TaskQuery::default()
    })
}

/// What a page draws from.
pub struct Ctx<'a> {
    pub store: &'a Store,
    pub now: Timestamp,
    /// How the owner left the columns of the overview's board.
    pub grouping: board::Grouping,
    /// The notifications of this machine.
    pub alerts: Alerts,
}

pub trait View {
    /// Patches what `changes` touched; called once right after the mount.
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes);

    /// Someone asked for this page, maybe for a `card` on it: brings what he
    /// came for in sight.
    fn reveal(&mut self, _doc: &mut Document, _card: Option<&str>) {}
}

/// Builds `page` into the empty `bar` and `view`.
pub fn mount(
    doc: &mut Document,
    page: &Page,
    bar: NodeId,
    view: NodeId,
    link: &Link,
) -> Box<dyn View> {
    match page {
        Page::Pick => Box::new(pick::Pick::mount(doc, bar, view, link)),
        Page::Overview(mode) => Box::new(overview::Overview::mount(doc, bar, view, link, *mode)),
        Page::Project(slug, mode) => Box::new(project::ProjectPage::mount(
            doc, bar, view, link, slug, *mode,
        )),
        Page::Chat => Box::new(chat::Channel::team(doc, bar, view, link)),
        Page::ProjectSettings(slug) => Box::new(project_settings::ProjectSettings::mount(
            doc, bar, view, link, slug,
        )),
        Page::Task(id) => Box::new(task::TaskPage::mount(doc, bar, view, link, id)),
        Page::File { host, task, path } => Box::new(files::Files::mount(
            doc,
            bar,
            view,
            link,
            (host, task, path),
        )),
        Page::Automation => Box::new(automation::Automation::mount(doc, bar, view, link)),
        Page::Reports => Box::new(reports::Reports::mount(doc, bar, view, link)),
        Page::Hosts => Box::new(hosts::Hosts::mount(doc, bar, view, link)),
        Page::Settings(section) => Box::new(settings::SettingsPage::mount(
            doc, bar, view, link, *section,
        )),
        Page::Login => Box::new(login::Login::mount(doc, bar, view, link)),
    }
}

/// The content of the overview (`project` none) or of a project, in `mode`.
fn content(
    doc: &mut Document,
    view: NodeId,
    link: &Link,
    project: Option<&str>,
    mode: Mode,
) -> (NodeId, Box<dyn View>) {
    let body = element(doc, view, Tag::Div, "page-body");
    let content: Box<dyn View> = match (mode, project) {
        (Mode::Main, None) => Box::new(overview::Inbox::mount(doc, body, link)),
        (Mode::Main, Some(_)) => Box::new(chat::Channel::mount(doc, body, link, project)),
        (Mode::Board, _) => Box::new(board::Board::mount(doc, body, link, project)),
        (Mode::List, _) => Box::new(tasks::Tasks::mount(doc, body, link, project)),
    };
    (body, content)
}

/// The switch in a header between the views of the page's work, before `before`
/// in the bar. `main` names the view of [`Mode::Main`]; `page` is the same
/// page in another view.
fn view_switch(
    doc: &mut Document,
    bar: NodeId,
    before: NodeId,
    link: &Link,
    main: &str,
    mode: Mode,
    page: impl Fn(Mode) -> Page + 'static,
) -> NodeId {
    let segmented = Segmented::default()
        .class("mode-seg sm view-switch")
        .option(Mode::Main.value(), main)
        .option(Mode::Board.value(), text::VIEW_BOARD.get())
        .option(Mode::List.value(), text::VIEW_LIST.get())
        .value(mode.value());
    let node = doc.mount_component::<Segmented>(bar, segmented);
    doc.insert_before(bar, node, Some(before));
    doc.set_attr(node, "id", "view-switch");
    let link = link.clone();
    doc.on_action::<SegmentedAction>(node, move |doc, action| {
        let SegmentedAction::Select(value) = action;
        if let Some(mode) = Mode::ALL.into_iter().find(|mode| mode.value() == value) {
            link.send(doc, Intent::Open(page(mode)));
            focus_chosen_view(doc, bar);
        }
        true
    });
    node
}

/// The new page replaced the switch under the focus; its own takes it over, so
/// that the arrows go on.
fn focus_chosen_view(doc: &mut Document, bar: NodeId) {
    let Some(switch) = find_within(doc, bar, "view-switch") else {
        return;
    };
    let chosen = doc.children(switch).iter().copied().find(|&segment| {
        doc.attr(segment, "aria-checked")
            .and_then(|value| value.text())
            .is_some_and(|value| value == "true")
    });
    if let Some(chosen) = chosen {
        doc.focus(chosen);
    }
}

/// The one accent action a page has in its header.
fn new_task_button(doc: &mut Document, parent: NodeId, link: &Link, project: Option<String>) {
    let button = doc.mount_component::<Button>(
        parent,
        Button::default()
            .label(text::NEW_TASK.get())
            .accent(true)
            .sm(true),
    );
    doc.set_attr(button, "id", "page-new-task");
    let link = link.clone();
    doc.on(button, EventKind::Click, move |doc, _| {
        link.send(doc, Intent::NewTask(project.clone()));
    });
}
