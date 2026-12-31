//! The app's data, the flow of changes from a backend, and the pure rules the
//! views draw from. A backend queues [`Message`]s and calls the wake; the
//! shell's refresh applies them to the [`Store`] and tells the views what
//! [`Changes`] touched, so they patch only those nodes.

#![allow(
    dead_code,
    reason = "the commands, messages and data cover every route before every page draws them"
)]

use std::{
    collections::BTreeMap,
    ops::{BitOr, BitOrAssign},
};

use brayer::window::Wake;
use jiff::{Timestamp, tz::TimeZone};
use niuma_core::{
    CommandRequest, DecisionView, DeliveryView, EventKind, Hook, HookCreated, HubEvent, LiveEntry,
    LiveFrame, LookRequest, NewMessage, Op, Project, Seen, Settings, Status, TaskDetail, TaskState,
    TaskView,
};
use niuma_hub::Release;

/// What the app asks of the hub: one variant per client route of the Worker,
/// and the frames a client sends over `/api/stream`. The answers come back as
/// [`Message`]s.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// The hub the login calls that follow go to.
    UseHub { url: String },
    /// `POST /api/auth/start`
    StartLogin { email: String },
    /// `POST /api/auth/verify`
    VerifyLogin { email: String, code: String },
    /// `POST /api/auth/logout`
    Logout,
    /// `POST /api/host/session`: signs in on a machine that has joined.
    HostSession { label: String },
    /// `POST /api/host/join`
    JoinHost { host: String },
    /// `GET /api/feed`. As the route has it, an empty project is the general
    /// channel and none is every channel.
    LoadFeed {
        project: Option<String>,
        before: Option<String>,
        limit: u32,
    },
    /// `POST /api/messages`
    Send(NewMessage),
    /// `POST /api/act`
    Act(Op),
    /// `GET /api/status`
    LoadStatus,
    /// `GET /api/tasks`
    LoadTasks(TaskQuery),
    /// `GET /api/tasks/<id>`
    LoadTask { id: String },
    /// `GET /api/settings`
    LoadSettings,
    /// `PUT /api/settings`
    SaveSettings(Box<Settings>),
    /// `GET /api/projects`
    LoadProjects,
    /// `PUT /api/projects/<slug>`
    SaveProject(Box<Project>),
    /// `DELETE /api/projects/<slug>`
    DeleteProject { slug: String },
    /// `GET /api/files?prefix=`
    ListFiles { prefix: String },
    /// `GET /api/files/read?path=`
    ReadFile { path: String },
    /// `POST /api/look`: reads a task's workspace on its machine.
    Look(LookRequest),
    /// `POST /api/hosts/command`: updates or restarts a machine's `niumad`.
    Tell(CommandRequest),
    /// Asks GitHub, not the hub, for the latest release.
    LoadRelease,
    /// `POST /api/media`
    UploadMedia { name: String, bytes: Vec<u8> },
    /// `GET /media/<id>`
    LoadMedia { url: String },
    /// `GET /api/secrets`
    LoadSecrets,
    /// `PUT /api/secrets`; no value deletes it.
    SetSecret { name: String, value: Option<String> },
    /// `GET /api/hooks`
    LoadHooks,
    /// `POST /api/hooks`
    CreateHook(Box<Hook>),
    /// `PUT /api/hooks/<id>`
    SaveHook(Box<Hook>),
    /// `DELETE /api/hooks/<id>`
    DeleteHook { id: String },
    /// `POST /api/hooks/github/secret`
    NewGithubSecret,
    /// `GET /api/deliveries`
    LoadDeliveries { before: Option<String>, limit: u32 },
    /// `POST /api/deliveries/<id>/replay`
    ReplayDelivery { id: String },
    /// `ClientFrame::Watch`: stream the transcripts of these tasks only.
    Watch { tasks: Vec<String> },
}

/// The filter of `GET /api/tasks`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskQuery {
    pub project: Option<String>,
    pub state: Option<TaskState>,
    pub q: String,
    pub before: Option<String>,
    pub limit: u32,
}

/// What arrives from the hub: answers to [`Command`]s and frames of the
/// stream.
#[derive(Clone, Debug)]
pub enum Message {
    Connection(Connection),
    /// The address of the hub the app signs in to, once known.
    Hub(String),
    LoginStarted(LoginDelivery),
    SignedIn {
        session: String,
    },
    SignedOut,
    HostJoined {
        host: String,
        token: String,
    },
    Feed(Vec<HubEvent>),
    /// A new event, from the stream or the answer to a message.
    Event(HubEvent),
    Status(Box<Status>),
    Tasks {
        query: TaskQuery,
        tasks: Vec<TaskView>,
        next: Option<String>,
    },
    Task(Box<TaskDetail>),
    /// The answer to an act.
    Queued {
        host_online: bool,
    },
    Settings(Box<Settings>),
    /// `settings.json` changed elsewhere; the shell loads it again.
    SettingsChanged,
    Projects(Vec<Project>),
    Project(Box<Project>),
    ProjectDeleted {
        slug: String,
    },
    Files {
        prefix: String,
        files: Vec<FileInfo>,
    },
    File {
        path: String,
        content: String,
    },
    /// What a machine answered, or why it did not.
    Looked {
        request: LookRequest,
        seen: Result<Seen, String>,
    },
    /// The latest release, none before the first, or why it is not known.
    Release(Result<Option<Release>, String>),
    MediaUploaded {
        name: String,
        url: String,
    },
    Media {
        url: String,
        bytes: Vec<u8>,
    },
    /// Names only; values never come back.
    Secrets(Vec<String>),
    Hooks {
        hooks: Vec<Hook>,
        github: GithubHook,
    },
    HookCreated(Box<HookCreated>),
    GithubSecret {
        url: String,
        secret: String,
    },
    Deliveries {
        before: Option<String>,
        deliveries: Vec<DeliveryView>,
    },
    Delivery(DeliveryView),
    Live(LiveFrame),
    /// A command failed; `message` is for the owner.
    Failed(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Connection {
    #[default]
    Connecting,
    Live,
    Offline,
    SignedOut,
}

/// How the login code reaches the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginDelivery {
    Email,
    Cli,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    pub path: String,
    pub size: u64,
    pub updated: Timestamp,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GithubHook {
    pub url: String,
    pub configured: bool,
}

/// Where the app's data comes from: the hub over the network, or the demo.
pub trait Backend {
    /// Hands over the wake that announces queued messages. Called before the
    /// first frame; messages queued earlier must be announced then.
    fn connect(&mut self, wake: Wake);
    /// Queues a command and returns at once.
    fn send(&mut self, command: Command);
    /// Takes the messages that arrived. `now_ms` is the app's clock.
    fn poll(&mut self, now_ms: f64) -> Vec<Message>;
    /// The wall clock at the app's time `now_ms`.
    fn now(&self, _now_ms: f64) -> Timestamp {
        Timestamp::now()
    }
    /// Milliseconds until `poll` has something to give without a wake.
    fn tick_after(&self) -> Option<f64> {
        None
    }
}

/// Which parts of the [`Store`] a batch of messages touched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changes(u32);

impl Changes {
    pub const STATUS: Self = Self(1);
    pub const PROJECTS: Self = Self(1 << 1);
    pub const SETTINGS: Self = Self(1 << 2);
    pub const CONNECTION: Self = Self(1 << 3);
    pub const FEED: Self = Self(1 << 4);
    pub const READ: Self = Self(1 << 5);
    pub const TASKS: Self = Self(1 << 6);
    pub const DETAIL: Self = Self(1 << 7);
    pub const LIVE: Self = Self(1 << 8);
    pub const FILES: Self = Self(1 << 9);
    pub const HOOKS: Self = Self(1 << 10);
    pub const DELIVERIES: Self = Self(1 << 11);
    /// Login, secrets, a joined host, media.
    pub const ACCOUNT: Self = Self(1 << 12);
    pub const FAILURE: Self = Self(1 << 13);
    /// Time passed; relative times are stale.
    pub const CLOCK: Self = Self(1 << 14);
    pub const WORKSPACE: Self = Self(1 << 15);
    pub const RELEASE: Self = Self(1 << 16);

    pub const fn any(self, of: Self) -> bool {
        self.0 & of.0 != 0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl BitOr for Changes {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for Changes {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// Task lists kept at once: more than show side by side.
const LISTS: usize = 8;

/// The tasks a query found so far.
#[derive(Debug)]
pub struct TaskList {
    query: TaskQuery,
    pub tasks: Vec<TaskView>,
    /// The cursor of the next page.
    pub next: Option<String>,
}

impl TaskList {
    /// Whether this is what `query` asks for, on whatever page.
    fn answers(&self, query: &TaskQuery) -> bool {
        self.query.project == query.project
            && self.query.state == query.state
            && self.query.q == query.q
    }
}

/// Everything the app knows. Only [`Store::apply`] and the read marks change
/// it.
#[derive(Debug, Default)]
pub struct Store {
    pub connection: Connection,
    pub status: Status,
    pub projects: Vec<Project>,
    pub settings: Settings,
    /// The channels by project slug; the general one is `""`. Oldest first.
    pub feeds: BTreeMap<String, Vec<HubEvent>>,
    /// The time of the last event read, by the same keys as `feeds`.
    pub read: BTreeMap<String, Timestamp>,
    pub details: BTreeMap<String, TaskDetail>,
    /// Transcripts of watched tasks.
    pub live: BTreeMap<String, Vec<LiveEntry>>,
    /// The last answers of `LoadTasks`, one for each query whatever its page.
    pub lists: Vec<TaskList>,
    pub files: BTreeMap<String, Vec<FileInfo>>,
    pub documents: BTreeMap<String, String>,
    /// The last answers about tasks' workspaces.
    pub looks: BTreeMap<LookRequest, Result<Seen, String>>,
    /// What GitHub last said of the latest release; none until it is asked.
    pub release: Option<Result<Option<Release>, String>>,
    pub media: BTreeMap<String, Vec<u8>>,
    /// Uploaded files: name and URL, in the order they arrived.
    pub uploads: Vec<(String, String)>,
    pub secrets: Vec<String>,
    pub hooks: Vec<Hook>,
    pub github: GithubHook,
    pub hook_created: Option<HookCreated>,
    pub github_secret: Option<(String, String)>,
    pub deliveries: Vec<DeliveryView>,
    pub login: Option<LoginDelivery>,
    /// The hub's address; kept when signed out.
    pub hub: Option<String>,
    pub session: Option<String>,
    /// The last joined host and its machine token.
    pub joined: Option<(String, String)>,
    /// Whether the primary was online at the last act.
    pub host_online: bool,
    /// The last failure, until the shell has shown it.
    pub failure: Option<String>,
    loaded: Changes,
}

impl Store {
    /// Whether the data behind `what` has arrived at least once.
    pub const fn loaded(&self, what: Changes) -> bool {
        self.loaded.any(what)
    }

    pub fn apply(&mut self, message: Message) -> Changes {
        let changes = match message {
            Message::Connection(connection) => {
                self.connection = connection;
                Changes::CONNECTION
            }
            Message::Hub(url) => {
                self.hub = Some(url);
                // What another hub said about a code is void.
                self.login = None;
                Changes::ACCOUNT
            }
            Message::LoginStarted(delivery) => {
                self.login = Some(delivery);
                Changes::ACCOUNT
            }
            Message::SignedIn { session } => {
                self.session = Some(session);
                self.connection = Connection::Live;
                Changes::ACCOUNT | Changes::CONNECTION
            }
            Message::SignedOut => {
                *self = Self {
                    connection: Connection::SignedOut,
                    read: std::mem::take(&mut self.read),
                    hub: self.hub.take(),
                    ..Self::default()
                };
                Changes::ACCOUNT | Changes::CONNECTION | Changes::STATUS | Changes::PROJECTS
            }
            Message::HostJoined { host, token } => {
                self.joined = Some((host, token));
                Changes::ACCOUNT
            }
            Message::Feed(events) => {
                for event in events {
                    self.post(event);
                }
                Changes::FEED
            }
            Message::Event(event) => {
                let changes = if event.thread {
                    Changes::DETAIL
                } else {
                    Changes::FEED
                };
                self.post(event);
                changes
            }
            Message::Status(status) => {
                self.status = *status;
                Changes::STATUS
            }
            Message::Tasks { query, tasks, next } => {
                let held = self.lists.iter().position(|list| list.answers(&query));
                match held {
                    Some(at) if query.before.is_some() => {
                        let list = &mut self.lists[at];
                        list.tasks.extend(tasks);
                        list.next = next;
                    }
                    // More of a list that was dropped meanwhile.
                    None if query.before.is_some() => {}
                    _ => {
                        if let Some(at) = held {
                            self.lists.remove(at);
                        } else if self.lists.len() == LISTS {
                            self.lists.remove(0);
                        }
                        self.lists.push(TaskList { query, tasks, next });
                    }
                }
                Changes::TASKS
            }
            Message::Task(detail) => {
                self.details.insert(detail.task.id.clone(), *detail);
                Changes::DETAIL
            }
            Message::Queued { host_online } => {
                self.host_online = host_online;
                Changes::default()
            }
            Message::Settings(settings) => {
                self.settings = *settings;
                Changes::SETTINGS
            }
            Message::SettingsChanged => Changes::default(),
            Message::Projects(projects) => {
                self.projects = projects;
                Changes::PROJECTS
            }
            Message::Project(project) => {
                match self.projects.iter_mut().find(|p| p.slug == project.slug) {
                    Some(held) => *held = *project,
                    None => self.projects.push(*project),
                }
                Changes::PROJECTS
            }
            Message::ProjectDeleted { slug } => {
                self.projects.retain(|p| p.slug != slug);
                Changes::PROJECTS
            }
            Message::Files { prefix, files } => {
                self.files.insert(prefix, files);
                Changes::FILES
            }
            Message::File { path, content } => {
                self.documents.insert(path, content);
                Changes::FILES
            }
            Message::Looked { request, seen } => {
                self.looks.insert(request, seen);
                Changes::WORKSPACE
            }
            Message::Release(release) => {
                self.release = Some(release);
                Changes::RELEASE
            }
            Message::MediaUploaded { name, url } => {
                self.uploads.push((name, url));
                Changes::ACCOUNT
            }
            Message::Media { url, bytes } => {
                self.media.insert(url, bytes);
                Changes::ACCOUNT
            }
            Message::Secrets(names) => {
                self.secrets = names;
                Changes::ACCOUNT
            }
            Message::Hooks { hooks, github } => {
                self.hooks = hooks;
                self.github = github;
                Changes::HOOKS
            }
            Message::HookCreated(created) => {
                self.hook_created = Some(*created);
                Changes::HOOKS
            }
            Message::GithubSecret { url, secret } => {
                self.github_secret = Some((url, secret));
                Changes::HOOKS
            }
            Message::Deliveries { before, deliveries } => {
                if before.is_some() {
                    self.deliveries.extend(deliveries);
                } else {
                    self.deliveries = deliveries;
                }
                Changes::DELIVERIES
            }
            Message::Delivery(delivery) => {
                match self.deliveries.iter_mut().find(|d| d.id == delivery.id) {
                    Some(held) => *held = delivery,
                    None => self.deliveries.insert(0, delivery),
                }
                Changes::DELIVERIES
            }
            Message::Live(frame) => {
                let entries = self.live.entry(frame.task).or_default();
                if frame.reset {
                    *entries = frame.entries;
                } else {
                    for entry in frame.entries {
                        match entries.iter_mut().find(|held| held.id == entry.id) {
                            Some(held) => *held = entry,
                            None => entries.push(entry),
                        }
                    }
                }
                Changes::LIVE
            }
            Message::Failed(message) => {
                self.failure = Some(message);
                Changes::FAILURE
            }
        };
        self.loaded |= changes;
        changes
    }

    fn post(&mut self, event: HubEvent) {
        let list = if event.thread {
            // Thread events belong to a task's page, not to a channel.
            let detail = event
                .reference
                .as_deref()
                .and_then(|id| self.details.get_mut(id));
            let Some(detail) = detail else { return };
            &mut detail.events
        } else {
            self.feeds
                .entry(event.project.clone().unwrap_or_default())
                .or_default()
        };
        if list.iter().any(|held| held.id == event.id) {
            return;
        }
        let at = list.partition_point(|held| held.ts <= event.ts);
        list.insert(at, event);
    }

    /// What `LoadTasks` found for `query`; none until it answers.
    pub fn list(&self, query: &TaskQuery) -> Option<&TaskList> {
        self.lists.iter().find(|list| list.answers(query))
    }

    pub fn project(&self, slug: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.slug == slug)
    }

    pub fn task(&self, id: &str) -> Option<&TaskView> {
        self.status
            .tasks
            .iter()
            .find(|t| t.id == id)
            .or_else(|| self.details.get(id).map(|d| &d.task))
    }

    pub fn unread(&self, project: Option<&str>) -> usize {
        let key = project.unwrap_or("");
        unread(
            self.feeds.get(key).map_or(&[], Vec::as_slice),
            self.read.get(key).copied(),
        )
    }

    /// Moves a channel's read mark to its newest event; says whether it moved.
    pub fn mark_read(&mut self, project: Option<&str>) -> bool {
        let key = project.unwrap_or("");
        let Some(newest) = self.feeds.get(key).and_then(|f| f.last()).map(|e| e.ts) else {
            return false;
        };
        if self.read.get(key).is_some_and(|&mark| mark >= newest) {
            return false;
        }
        self.read.insert(key.to_owned(), newest);
        true
    }

    /// The owner's time zone, which every time in the app is shown in.
    pub fn time_zone(&self) -> TimeZone {
        TimeZone::get(&self.settings.owner.timezone).unwrap_or_else(|_| TimeZone::system())
    }
}

/// The events after `mark` that someone else said.
pub fn unread(events: &[HubEvent], mark: Option<Timestamp>) -> usize {
    events
        .iter()
        .rev()
        .take_while(|e| mark.is_none_or(|mark| e.ts > mark))
        .filter(|e| e.from != "owner" && e.kind != EventKind::System && !e.thread)
        .count()
}

/// The finished tasks a sidebar group keeps behind `更多`.
pub const RECENT: usize = 5;

/// The key of the group of work without a project. No slug can contain `_`.
pub const UNGROUPED: &str = "_none";

/// One project's work as the sidebar lists it.
#[derive(Debug)]
pub struct Group<'a> {
    /// None is the work without a project.
    pub project: Option<&'a Project>,
    /// Tasks that are not closed.
    pub open: usize,
    /// Cards that wait for the owner, oldest first.
    pub cards: Vec<&'a DecisionView>,
    /// Running, oldest first, so that new ones appear below.
    pub running: Vec<&'a TaskView>,
    /// In the order they would start.
    pub queued: Vec<&'a TaskView>,
    /// Closed, newest first, at most [`RECENT`].
    pub recent: Vec<&'a TaskView>,
}

impl<'a> Group<'a> {
    const fn new(project: Option<&'a Project>) -> Self {
        Self {
            project,
            open: 0,
            cards: Vec::new(),
            running: Vec::new(),
            queued: Vec::new(),
            recent: Vec::new(),
        }
    }

    pub fn key(&self) -> &'a str {
        self.project.map_or(UNGROUPED, |p| p.slug.as_str())
    }

    fn is_empty(&self) -> bool {
        self.cards.is_empty()
            && self.running.is_empty()
            && self.queued.is_empty()
            && self.recent.is_empty()
    }
}

/// Where work of the project `slug` shows: `None` when the project is archived
/// and the work is hidden, `Some(None)` among the work without a project.
fn placement<'a>(projects: &'a [Project], slug: Option<&str>) -> Option<Option<&'a Project>> {
    match slug.and_then(|slug| projects.iter().find(|p| p.slug == slug)) {
        Some(project) if project.archived => None,
        found => Some(found),
    }
}

/// The cards that wait in one project, or in none; oldest first.
pub fn waiting_cards<'a>(
    status: &'a Status,
    projects: &[Project],
    project: Option<&str>,
) -> Vec<&'a DecisionView> {
    status
        .decisions
        .iter()
        .filter(|card| {
            placement(projects, card.project.as_deref())
                .is_some_and(|at| at.map(|p| p.slug.as_str()) == project)
        })
        .collect()
}

/// The sidebar's groups: the projects in their `order`, then the work without
/// a project when there is any.
pub fn sidebar<'a>(status: &'a Status, projects: &'a [Project]) -> Vec<Group<'a>> {
    let mut shown: Vec<&Project> = projects.iter().filter(|p| !p.archived).collect();
    shown.sort_by(|a, b| (a.order, &a.name, &a.slug).cmp(&(b.order, &b.name, &b.slug)));
    let mut groups: Vec<Group> = shown
        .into_iter()
        .map(|p| Group::new(Some(p)))
        .chain([Group::new(None)])
        .collect();
    let ungrouped = groups.len() - 1;
    let index = |groups: &[Group], project: Option<&Project>| {
        project
            .and_then(|p| {
                groups
                    .iter()
                    .position(|g| g.project.is_some_and(|held| held.slug == p.slug))
            })
            .unwrap_or(ungrouped)
    };
    for card in &status.decisions {
        if let Some(project) = placement(projects, card.project.as_deref()) {
            let at = index(&groups, project);
            groups[at].cards.push(card);
        }
    }
    for task in &status.tasks {
        let Some(project) = placement(projects, task.project.as_deref()) else {
            continue;
        };
        let at = index(&groups, project);
        let group = &mut groups[at];
        if !task.state.closed() {
            group.open += 1;
        }
        match task.state {
            TaskState::Active => group.running.push(task),
            TaskState::Inbox | TaskState::Waiting => group.queued.push(task),
            // Its open card stands for it; without one it must not vanish.
            TaskState::Proposed | TaskState::Blocked => {
                let carded = task
                    .decision
                    .as_ref()
                    .is_some_and(|id| status.decisions.iter().any(|card| &card.id == id));
                if !carded {
                    group.queued.push(task);
                }
            }
            TaskState::Done | TaskState::Failed | TaskState::Rejected => group.recent.push(task),
        }
    }
    for group in &mut groups {
        group.running.sort_by_key(|t| (t.started, t.created));
        group.queued.sort_by_key(|t| (t.priority, t.created));
        group
            .recent
            .sort_by_key(|t| std::cmp::Reverse(t.finished.unwrap_or(t.updated)));
        group.recent.truncate(RECENT);
    }
    if groups[ungrouped].is_empty() {
        groups.pop();
    }
    groups
}

#[cfg(test)]
mod tests {
    use jiff::SignedDuration;
    use niuma_core::{DecisionKind, Priority, Source};

    use super::*;

    fn at(minutes: i64) -> Timestamp {
        Timestamp::UNIX_EPOCH + SignedDuration::from_mins(minutes)
    }

    fn project(slug: &str, order: i32, archived: bool) -> Project {
        Project {
            slug: slug.to_owned(),
            name: slug.to_owned(),
            goal: String::new(),
            color: 0,
            repos: Vec::new(),
            folders: BTreeMap::new(),
            member: None,
            runtimes: Vec::new(),
            checks: Vec::new(),
            webhooks: Default::default(),
            rest: None,
            max_parallel: None,
            order,
            archived,
            created: at(0),
        }
    }

    fn task(id: &str, state: TaskState, project: Option<&str>, minute: i64) -> TaskView {
        TaskView {
            id: id.to_owned(),
            title: id.to_owned(),
            state,
            project: project.map(str::to_owned),
            member: "lead".to_owned(),
            source: Source::Owner,
            priority: Priority::Normal,
            repo: None,
            thread_key: None,
            branch: None,
            host: None,
            runtime: None,
            model: None,
            effort: None,
            decision: None,
            parent: None,
            summary: None,
            wait: None,
            hold: None,
            activity: None,
            created: at(minute),
            updated: at(minute),
            started: None,
            finished: None,
        }
    }

    fn card(id: &str, project: Option<&str>) -> DecisionView {
        DecisionView {
            id: id.to_owned(),
            kind: DecisionKind::Decision,
            project: project.map(str::to_owned),
            task: None,
            member: "lead".to_owned(),
            question: id.to_owned(),
            body: String::new(),
            options: Vec::new(),
            recommendation: None,
            attachments: Vec::new(),
            created: at(0),
        }
    }

    fn ids<'a>(tasks: &[&'a TaskView]) -> Vec<&'a str> {
        tasks.iter().map(|t| t.id.as_str()).collect()
    }

    #[test]
    fn groups_follow_order_and_end_with_ungrouped_work() {
        let projects = [
            project("b", 2, false),
            project("old", 0, true),
            project("a", 1, false),
        ];
        let status = Status {
            tasks: vec![
                task("T-1", TaskState::Inbox, Some("old"), 1),
                task("T-2", TaskState::Inbox, None, 2),
                task("T-3", TaskState::Inbox, Some("gone"), 3),
            ],
            decisions: vec![card("D-1", Some("old"))],
            ..Status::default()
        };
        let groups = sidebar(&status, &projects);
        let keys: Vec<&str> = groups.iter().map(Group::key).collect();
        assert_eq!(keys, ["a", "b", UNGROUPED]);
        assert_eq!(ids(&groups[2].queued), ["T-2", "T-3"]);
        assert!(groups.iter().all(|g| g.cards.is_empty()));

        let empty = Status::default();
        let keys: Vec<&str> = sidebar(&empty, &projects).iter().map(Group::key).collect();
        assert_eq!(keys, ["a", "b"]);
    }

    #[test]
    fn a_group_sorts_its_work() {
        let projects = [project("a", 0, false)];
        let mut tasks = Vec::new();
        for minute in 1..=7 {
            let mut done = task(&format!("done-{minute}"), TaskState::Done, Some("a"), 0);
            done.finished = Some(at(minute));
            tasks.push(done);
        }
        for (id, started) in [("late", 9), ("early", 4)] {
            let mut running = task(id, TaskState::Active, Some("a"), 0);
            running.started = Some(at(started));
            tasks.push(running);
        }
        let mut urgent = task("urgent", TaskState::Inbox, Some("a"), 9);
        urgent.priority = Priority::Urgent;
        tasks.push(task("first", TaskState::Waiting, Some("a"), 1));
        tasks.push(urgent);
        let mut carded = task("carded", TaskState::Blocked, Some("a"), 2);
        carded.decision = Some("D-1".to_owned());
        tasks.push(carded);
        let mut orphan = task("orphan", TaskState::Blocked, Some("a"), 3);
        orphan.decision = Some("D-closed".to_owned());
        tasks.push(orphan);
        let status = Status {
            tasks,
            decisions: vec![card("D-1", Some("a"))],
            ..Status::default()
        };
        let groups = sidebar(&status, &projects);
        let group = &groups[0];
        assert_eq!(ids(&group.running), ["early", "late"]);
        assert_eq!(ids(&group.queued), ["urgent", "first", "orphan"]);
        assert_eq!(
            ids(&group.recent),
            ["done-7", "done-6", "done-5", "done-4", "done-3"]
        );
        assert_eq!(group.open, 6);
        assert_eq!(group.cards.len(), 1);
    }

    #[test]
    fn waiting_cards_belong_to_one_shown_project() {
        let projects = [project("a", 0, false), project("old", 1, true)];
        let status = Status {
            decisions: vec![
                card("D-1", Some("a")),
                card("D-2", None),
                card("D-3", Some("old")),
                card("D-4", Some("gone")),
            ],
            ..Status::default()
        };
        let of = |project| {
            waiting_cards(&status, &projects, project)
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(of(Some("a")), ["D-1"]);
        assert_eq!(of(None), ["D-2", "D-4"]);
        assert!(of(Some("old")).is_empty());
    }

    #[test]
    fn unread_counts_what_others_said_after_the_mark() {
        let event = |minute: i64, from: &str, kind: EventKind| HubEvent {
            id: minute.to_string(),
            client_id: None,
            ts: at(minute),
            from: from.to_owned(),
            kind,
            text: String::new(),
            reference: None,
            project: None,
            thread: false,
            options: Vec::new(),
            recommendation: None,
            attachments: Vec::new(),
            withdrawn: None,
            answered: None,
        };
        let events = [
            event(1, "lead", EventKind::Notice),
            event(2, "lead", EventKind::Result),
            event(3, "owner", EventKind::Owner),
            event(4, "hub", EventKind::System),
            event(5, "engineer", EventKind::Decision),
        ];
        assert_eq!(unread(&events, None), 3);
        assert_eq!(unread(&events, Some(at(1))), 2);
        assert_eq!(unread(&events, Some(at(5))), 0);

        let mut store = Store::default();
        store.apply(Message::Feed(events.to_vec()));
        assert_eq!(store.unread(None), 3);
        assert!(store.mark_read(None));
        assert_eq!(store.unread(None), 0);
        assert!(!store.mark_read(None));
    }
}
