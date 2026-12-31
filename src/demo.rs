//! A [`Backend`] in memory with a team's day of work: three projects, tasks in
//! every state, cards of every kind, two machines, rest hours and a running
//! transcript. `--demo` runs the app on it, and so do tests and goldens, so
//! everything in it follows from the app's clock.

use std::collections::{BTreeMap, VecDeque};

use brayer::window::Wake;
use jiff::{SignedDuration, Timestamp};
use niuma_core::{
    AccountState, AccountView, Activity, Answered, AnsweredBy, Autonomy, ChangedFile, DecisionKind,
    DecisionView, DeliveryState, DeliveryView, EventKind, FileChange, FileView, FolderEntry,
    FolderView, Hold, Hook, HookCreated, HostCommand, HostLoad, HostView, HubEvent, LiveBlock,
    LiveEntry, LiveFrame, Look, LookRequest, MemberView, NewMessage, NewTask, Op, Owner, PlanItem,
    PlanState, Priority, Project, RestMode, RestState, Routine, RuntimeView, Seen, Settings,
    Source, Status, TaskDetail, TaskState, TaskView, ToolStatus, Upkeep, Wait, WaitReason,
    WorkspaceKind, WorkspaceView,
};
use niuma_hub::Release;

use crate::{
    state::{
        Backend, Command, Connection, FileInfo, GithubHook, LoginDelivery, Message, TaskQuery,
    },
    text,
};

/// 2026-12-30 23:40 in Asia/Shanghai, inside the rest hours.
const START: Timestamp = Timestamp::constant(1_798_645_200, 0);
/// 09:00 the next morning, when the rest ends.
const MORNING: Timestamp = Timestamp::constant(1_798_645_200 + 9 * 3600 + 20 * 60, 0);
/// The version GitHub has.
const LATEST: &str = "0.2.0";
/// Between two entries of a watched transcript.
const STEP_MS: f64 = 1500.0;
/// Entries of the transcript a watcher gets at once.
const HISTORY: usize = 3;
/// Entries of the whole transcript.
const SCRIPT: usize = 9;

pub struct Demo {
    /// Only the login works until a code is entered.
    signed_out: bool,
    /// The stream is gone: what shows is what was loaded.
    offline: bool,
    wake: Wake,
    inbox: VecDeque<Command>,
    status: Status,
    projects: Vec<Project>,
    settings: Settings,
    events: Vec<HubEvent>,
    hooks: Vec<Hook>,
    deliveries: Vec<DeliveryView>,
    files: BTreeMap<String, String>,
    secrets: Vec<String>,
    media: BTreeMap<String, Vec<u8>>,
    watches: Vec<Watch>,
    /// Counts the tokens and secrets handed out, so that no two are alike.
    issued: u32,
    /// Replayed deliveries as they were, and when their outcome arrives.
    replays: Vec<(DeliveryView, f64)>,
    /// Channels whose lead still has to answer the owner, and when.
    replies: Vec<(Option<String>, f64)>,
    /// Machines that update or restart, and when they get on with it.
    upkeeps: Vec<(String, HostCommand, f64)>,
    now_ms: f64,
    next_task: u32,
    next_event: u32,
    /// The bodies of the tasks created here with details, by id.
    details: BTreeMap<String, String>,
}

struct Watch {
    task: String,
    /// The next entry of the script.
    step: usize,
    next_ms: f64,
}

impl Default for Demo {
    fn default() -> Self {
        Self::new()
    }
}

impl Demo {
    /// The demo before anyone signed in, for the login page.
    pub fn signed_out() -> Self {
        Self {
            signed_out: true,
            inbox: VecDeque::from([Command::LoadStatus]),
            ..Self::new()
        }
    }

    pub fn new() -> Self {
        Self {
            signed_out: false,
            offline: false,
            wake: Wake::default(),
            inbox: connecting(),
            status: status(),
            projects: projects(),
            settings: settings(),
            events: with_threads(events()),
            hooks: vec![Hook {
                id: "monitor".to_owned(),
                name: "监控告警".to_owned(),
                project: Some("shop".to_owned()),
                member: Some("engineer".to_owned()),
                priority: Priority::High,
                instructions: "收到告警后先看最近的部署记录，再查日志。".to_owned(),
                disabled: false,
            }],
            deliveries: deliveries(),
            files: files(),
            secrets: vec!["NPM_TOKEN".to_owned(), "SENTRY_DSN".to_owned()],
            media: BTreeMap::new(),
            watches: Vec::new(),
            issued: 0,
            replays: Vec::new(),
            replies: Vec::new(),
            upkeeps: Vec::new(),
            now_ms: 0.0,
            next_task: 41,
            next_event: 100,
            details: BTreeMap::new(),
        }
    }

    fn handle(&mut self, command: Command, now: Timestamp, out: &mut Vec<Message>) {
        if self.signed_out
            && !matches!(
                command,
                Command::UseHub { .. } | Command::StartLogin { .. } | Command::VerifyLogin { .. }
            )
        {
            if matches!(command, Command::LoadStatus) {
                out.push(Message::SignedOut);
            }
            return;
        }
        match command {
            Command::UseHub { url } => out.push(Message::Hub(url)),
            // A hub that does not answer: the page stays waiting.
            Command::StartLogin { email } if email == "slow@example.com" => {}
            // As a hub without a mail sender answers for its own address.
            Command::StartLogin { email } => {
                out.push(Message::LoginStarted(if email.ends_with("@niuma.local") {
                    LoginDelivery::Cli
                } else {
                    LoginDelivery::Email
                }))
            }
            // One code is wrong, so that the page's error can be seen.
            Command::VerifyLogin { code, .. } if code == "00000000" => {
                out.push(Message::Failed(text::LOGIN_WRONG_CODE.get().to_owned()));
            }
            Command::VerifyLogin { .. } | Command::HostSession { .. } => {
                // Another code loses the stream right after signing in, and a
                // third one is for a hub with nothing on it yet.
                self.offline = matches!(
                    &command,
                    Command::VerifyLogin { code, .. } if code == "OFFLINE0"
                );
                if matches!(&command, Command::VerifyLogin { code, .. } if code == "EMPTY000") {
                    self.projects.clear();
                    self.events.clear();
                    self.status.tasks.clear();
                    self.status.decisions.clear();
                }
                out.push(Message::SignedIn {
                    session: "demo".to_owned(),
                });
                if std::mem::take(&mut self.signed_out) {
                    self.inbox.extend(connecting());
                }
            }
            Command::Logout => {
                self.signed_out = true;
                out.push(Message::SignedOut);
            }
            Command::JoinHost { host } => out.push(Message::HostJoined {
                host,
                token: "demo-machine-token".to_owned(),
            }),
            Command::LoadFeed {
                project,
                before,
                limit,
            } => {
                let matching = self.events.iter().filter(|e| {
                    !e.thread
                        && project
                            .as_deref()
                            .is_none_or(|p| e.project.as_deref().unwrap_or("") == p)
                });
                let mut events: Vec<HubEvent> = matching
                    .take_while(|e| before.as_deref() != Some(e.id.as_str()))
                    .cloned()
                    .collect();
                events.drain(..events.len().saturating_sub(limit as usize));
                out.push(Message::Feed(events));
            }
            Command::Send(message) => {
                if !message.thread {
                    let due = self.now_ms + STEP_MS;
                    self.replies.push((message.project.clone(), due));
                }
                let event = self.message(message, now);
                out.push(Message::Event(event));
            }
            Command::Act(op) => {
                self.act(op, now, out);
                self.apply_rest(now);
                out.push(Message::Queued { host_online: true });
                out.push(Message::Status(Box::new(self.status.clone())));
            }
            Command::LoadStatus => {
                out.push(Message::Connection(if self.offline {
                    Connection::Offline
                } else {
                    Connection::Live
                }));
                out.push(Message::Status(Box::new(self.status.clone())));
            }
            Command::LoadTasks(query) => {
                let (tasks, next) = self.page(&query);
                out.push(Message::Tasks { query, tasks, next });
            }
            Command::LoadTask { id } => out.push(self.detail(&id)),
            Command::LoadSettings => {
                out.push(Message::Settings(Box::new(self.settings.clone())));
            }
            Command::SaveSettings(settings) => {
                self.settings = *settings;
                self.apply_rest(now);
                out.push(Message::Settings(Box::new(self.settings.clone())));
                out.push(Message::Status(Box::new(self.status.clone())));
            }
            Command::LoadProjects => out.push(Message::Projects(self.projects.clone())),
            Command::SaveProject(project) => {
                let taken = self.projects.iter().any(|p| {
                    p.slug != project.slug && p.repos.iter().any(|r| project.repos.contains(r))
                });
                if taken {
                    out.push(Message::Failed("这个仓库已经属于另一个项目".to_owned()));
                    return;
                }
                match self.projects.iter_mut().find(|p| p.slug == project.slug) {
                    Some(held) => held.clone_from(&project),
                    None => self.projects.push((*project).clone()),
                }
                out.push(Message::Project(project));
            }
            Command::DeleteProject { slug } => {
                let busy = self
                    .status
                    .tasks
                    .iter()
                    .any(|t| t.project.as_deref() == Some(slug.as_str()) && !t.state.closed());
                if busy {
                    out.push(Message::Failed("项目里还有未完成的任务".to_owned()));
                } else {
                    self.projects.retain(|p| p.slug != slug);
                    out.push(Message::ProjectDeleted { slug });
                }
            }
            Command::ListFiles { prefix } => {
                let files = self
                    .files
                    .iter()
                    .filter(|(path, _)| path.starts_with(&prefix))
                    .map(|(path, content)| FileInfo {
                        path: path.clone(),
                        size: content.len() as u64,
                        updated: ago(90),
                    })
                    .collect();
                out.push(Message::Files { prefix, files });
            }
            Command::ReadFile { path } => match self.files.get(&path) {
                Some(content) => out.push(Message::File {
                    content: content.clone(),
                    path,
                }),
                None => out.push(Message::Failed(format!("没有这个文件：{path}"))),
            },
            Command::Look(request) => out.push(Message::Looked {
                seen: Ok(self.seen(&request, now)),
                request,
            }),
            Command::Tell(request) => {
                let first = match request.command {
                    HostCommand::Update => Upkeep::Updating,
                    HostCommand::Restart => Upkeep::Restarting,
                };
                self.set_upkeep(&request.host, first, out);
                let due = self.now_ms + 2.0 * STEP_MS;
                self.upkeeps.push((request.host, request.command, due));
            }
            Command::LoadRelease => out.push(Message::Release(Ok(Some(Release {
                version: LATEST.to_owned(),
                page: "https://github.com/zerx-lab/Niuma/releases".to_owned(),
                assets: Vec::new(),
            })))),
            Command::UploadMedia { name, bytes } => {
                let url = format!("/media/demo-{}", self.media.len() + 1);
                self.media.insert(url.clone(), bytes);
                out.push(Message::MediaUploaded { name, url });
            }
            Command::LoadMedia { url } => match self.media.get(&url) {
                Some(bytes) => out.push(Message::Media {
                    bytes: bytes.clone(),
                    url,
                }),
                None => out.push(Message::Failed(format!("没有这个附件：{url}"))),
            },
            Command::LoadSecrets => out.push(Message::Secrets(self.secrets.clone())),
            Command::SetSecret { name, value } => {
                self.secrets.retain(|held| held != &name);
                if value.is_some() {
                    self.secrets.push(name);
                    self.secrets.sort();
                }
                out.push(Message::Secrets(self.secrets.clone()));
            }
            Command::LoadHooks => out.push(self.hook_list()),
            Command::CreateHook(hook) => {
                self.issued += 1;
                out.push(Message::HookCreated(Box::new(HookCreated {
                    url: format!("https://niuma.example.workers.dev/hook/{}", hook.id),
                    token: format!("demo-hook-token-{}", self.issued),
                    hook: (*hook).clone(),
                })));
                self.hooks.push(*hook);
                out.push(self.hook_list());
            }
            Command::SaveHook(hook) => {
                if let Some(held) = self.hooks.iter_mut().find(|h| h.id == hook.id) {
                    *held = *hook;
                }
                out.push(self.hook_list());
            }
            Command::DeleteHook { id } => {
                self.hooks.retain(|h| h.id != id);
                out.push(self.hook_list());
            }
            Command::NewGithubSecret => {
                self.issued += 1;
                out.push(Message::GithubSecret {
                    url: github().url,
                    secret: format!("demo-github-secret-{}", self.issued),
                });
            }
            Command::LoadDeliveries { before, limit } => {
                let skip = before.as_deref().map_or(0, |id| {
                    self.deliveries
                        .iter()
                        .position(|d| d.id == id)
                        .map_or(self.deliveries.len(), |at| at + 1)
                });
                out.push(Message::Deliveries {
                    before,
                    deliveries: self
                        .deliveries
                        .iter()
                        .skip(skip)
                        .take(limit as usize)
                        .cloned()
                        .collect(),
                });
            }
            Command::ReplayDelivery { id } => {
                let Some(delivery) = self.deliveries.iter_mut().find(|d| d.id == id) else {
                    out.push(Message::Failed("没有这条投递记录".to_owned()));
                    return;
                };
                if delivery.state == DeliveryState::Queued {
                    out.push(Message::Failed("这条投递还在排队".to_owned()));
                } else {
                    let due = self.now_ms + STEP_MS;
                    self.replays.push((delivery.clone(), due));
                    delivery.state = DeliveryState::Queued;
                    delivery.reason = None;
                    out.push(Message::Delivery(delivery.clone()));
                }
            }
            Command::Watch { tasks } => {
                self.watches.retain(|watch| tasks.contains(&watch.task));
                for task in tasks {
                    if self.watches.iter().any(|watch| watch.task == task) {
                        continue;
                    }
                    self.watches.push(Watch {
                        task: task.clone(),
                        step: HISTORY,
                        next_ms: self.now_ms + STEP_MS,
                    });
                    let entries = self
                        .running(&task)
                        .map(|title| (0..HISTORY).filter_map(|s| entry(s, title, now)).collect())
                        .unwrap_or_default();
                    out.push(Message::Live(LiveFrame {
                        task,
                        host: "mac-studio".to_owned(),
                        reset: true,
                        entries,
                    }));
                }
            }
        }
    }

    /// What a machine says about the workspace of a task.
    fn seen(&self, LookRequest { task, look, .. }: &LookRequest, now: Timestamp) -> Seen {
        let state = self.status.tasks.iter().find(|t| t.id == *task);
        let Some(state) = state.map(|t| t.state) else {
            return Seen::Missing;
        };
        // One that just closed stays a while; the others were cleaned.
        let there = !state.closed() || task == "T-0020";
        match look {
            Look::Workspace => Seen::Workspace(WorkspaceView {
                kind: if there {
                    WorkspaceKind::Worktree
                } else {
                    WorkspaceKind::None
                },
                path: format!("/Users/azhe/.niuma/work/{task}/repo"),
                size: if there { 175_112_192 } else { 0 },
                changed: [
                    ("assets/icon.png", FileChange::Added),
                    ("src/tabs/bar.rs", FileChange::Modified),
                    ("src/tabs/legacy.rs", FileChange::Deleted),
                ]
                .into_iter()
                .filter(|_| there)
                .map(|(path, change)| ChangedFile {
                    path: path.to_owned(),
                    change,
                })
                .collect(),
                uncommitted: 0,
                unpushed: 0,
                kept_until: (there && state.closed()).then(|| now + SignedDuration::from_hours(22)),
            }),
            // Only guests ask for it, over the Worker.
            Look::Transcript { .. } => Seen::Missing,
            _ if !there => Seen::Missing,
            Look::Folder { path } => folder(path),
            Look::File { path } => match WORKSPACE.iter().find(|(held, _)| held == path) {
                Some((_, content)) => Seen::File(FileView {
                    size: content.len() as u64,
                    text: (!path.ends_with(".png")).then(|| (*content).to_owned()),
                    cut: false,
                }),
                None => Seen::Missing,
            },
        }
    }

    /// The title of the task `id` when it runs.
    fn running(&self, id: &str) -> Option<&str> {
        self.status
            .tasks
            .iter()
            .find(|t| t.id == id && t.state == TaskState::Active)
            .map(|t| t.title.as_str())
    }

    fn hook_list(&self) -> Message {
        Message::Hooks {
            hooks: self.hooks.clone(),
            github: github(),
        }
    }

    fn search(&self, query: &TaskQuery) -> Vec<TaskView> {
        self.status
            .tasks
            .iter()
            .filter(|t| {
                query
                    .project
                    .as_deref()
                    .is_none_or(|p| t.project.as_deref().unwrap_or("") == p)
                    && query.state.is_none_or(|state| t.state == state)
                    && (t.title.contains(&query.q) || t.id.contains(&query.q))
            })
            .cloned()
            .collect()
    }

    /// The page of [`Self::search`] after the task `query.before`, and the
    /// cursor of the one after it.
    fn page(&self, query: &TaskQuery) -> (Vec<TaskView>, Option<String>) {
        let mut tasks = self.search(query);
        let skip = query
            .before
            .as_deref()
            .and_then(|id| tasks.iter().position(|t| t.id == id))
            .map_or(0, |at| at + 1);
        tasks.drain(..skip);
        let limit = match query.limit {
            0 => usize::MAX,
            limit => limit as usize,
        };
        let next = (tasks.len() > limit).then(|| tasks[limit - 1].id.clone());
        tasks.truncate(limit);
        (tasks, next)
    }

    fn detail(&self, id: &str) -> Message {
        let Some(task) = self.status.tasks.iter().find(|t| t.id == id) else {
            return Message::Failed(format!("找不到任务 {id}"));
        };
        let about = |e: &&HubEvent| {
            e.reference
                .as_deref()
                .is_some_and(|r| r == id || task.decision.as_deref() == Some(r))
        };
        Message::Task(Box::new(TaskDetail {
            body: self
                .details
                .get(id)
                .map_or_else(|| body(&task.id, &task.title), Clone::clone),
            events: self.events.iter().filter(about).cloned().collect(),
            children: self
                .status
                .tasks
                .iter()
                .filter(|t| t.parent.as_deref() == Some(id))
                .cloned()
                .collect(),
            task: task.clone(),
        }))
    }

    fn post(
        &mut self,
        now: Timestamp,
        project: Option<String>,
        reference: Option<String>,
        text: String,
        thread: bool,
    ) -> HubEvent {
        self.next_event += 1;
        let event = HubEvent {
            id: format!("E-{}", self.next_event),
            client_id: None,
            ts: now,
            from: "owner".to_owned(),
            kind: EventKind::Owner,
            text,
            reference,
            project,
            thread,
            options: Vec::new(),
            recommendation: None,
            attachments: Vec::new(),
            withdrawn: None,
            answered: None,
        };
        self.events.push(event.clone());
        event
    }

    fn message(&mut self, message: NewMessage, now: Timestamp) -> HubEvent {
        let mut event = self.post(
            now,
            message.project,
            message.reply_to,
            message.text,
            message.thread,
        );
        event.client_id = message.client_id;
        event.attachments = message.attachments;
        event
    }

    /// The lead takes up what the owner wrote in a channel.
    fn finish_replies(&mut self, now_ms: f64, out: &mut Vec<Message>) {
        let due: Vec<Option<String>> = self
            .replies
            .extract_if(.., |(_, due)| *due <= now_ms)
            .map(|(project, _)| project)
            .collect();
        for project in due {
            let now = self.now(now_ms);
            self.post(now, project, None, "收到，我来安排。".to_owned(), false);
            if let Some(event) = self.events.last_mut() {
                event.from = "lead".to_owned();
                event.kind = EventKind::Notice;
                out.push(Message::Event(event.clone()));
            }
        }
    }

    fn task_mut(&mut self, id: &str) -> Option<&mut TaskView> {
        self.status.tasks.iter_mut().find(|t| t.id == id)
    }

    fn act(&mut self, op: Op, now: Timestamp, out: &mut Vec<Message>) {
        match op {
            Op::CreateTask(new) => self.create(new, Source::Owner, now),
            Op::AmendTask { id, text } => {
                let Some(task) = self.task_mut(&id) else {
                    return;
                };
                if task.state.closed() {
                    task.state = TaskState::Inbox;
                    task.finished = None;
                }
                task.updated = now;
                let project = task.project.clone();
                let event = self.post(now, project, Some(id), text, true);
                out.push(Message::Event(event));
            }
            Op::CancelTask { id, done } => {
                if let Some(task) = self.task_mut(&id) {
                    task.state = if done {
                        TaskState::Done
                    } else {
                        TaskState::Rejected
                    };
                    task.finished = Some(now);
                    task.updated = now;
                    task.activity = None;
                    task.hold = None;
                    task.wait = None;
                }
            }
            Op::RetryTask { id } | Op::ApproveTask { id } => {
                if let Some(task) = self.task_mut(&id) {
                    task.state = TaskState::Inbox;
                    task.finished = None;
                    task.hold = None;
                    task.updated = now;
                }
            }
            Op::SetPriority { id, priority } => {
                let settings = &self.settings;
                if let Some(task) = self.status.tasks.iter_mut().find(|t| t.id == id) {
                    task.priority = priority;
                    task.updated = now;
                    // Urgent work the settings except no longer waits out the rest.
                    if matches!(task.hold, Some(Hold::Rest { .. }))
                        && niuma_core::rest::may_start(settings, None, &task.source, priority, now)
                            .is_ok()
                    {
                        task.hold = None;
                    }
                }
            }
            Op::MoveTask { id, project } => {
                let decision = self.task_mut(&id).and_then(|t| t.decision.clone());
                for task in &mut self.status.tasks {
                    if task.id == id || task.parent.as_deref() == Some(id.as_str()) {
                        task.project.clone_from(&project);
                        task.updated = now;
                    }
                }
                for card in &mut self.status.decisions {
                    if Some(&card.id) == decision.as_ref() {
                        card.project.clone_from(&project);
                    }
                }
            }
            Op::Reassign {
                id,
                member,
                host,
                runtime,
                model,
                effort,
            } => {
                if let Some(task) = self.task_mut(&id) {
                    if let Some(member) = member {
                        task.member = member;
                    }
                    if let Some(host) = host {
                        task.host = (host != "any").then_some(host);
                    }
                    if runtime.is_some() && runtime != task.runtime {
                        task.runtime = runtime;
                        (task.model, task.effort) = (None, None);
                    }
                    task.model = model.or(task.model.take());
                    task.effort = effort.or(task.effort.take());
                    task.updated = now;
                }
            }
            Op::AnswerDecision { id, answer } => self.answer(&id, answer, now, out),
            Op::IgnoreDecision { id } => self.status.decisions.retain(|c| c.id != id),
            Op::Remember { file, text } => {
                let content = self.files.entry(file).or_default();
                content.push_str(&format!("- {text}\n"));
            }
            Op::EditMemory {
                file,
                matching,
                text,
            } => {
                if let Some(content) = self.files.get_mut(&file) {
                    let lines = content
                        .lines()
                        .filter_map(|line| {
                            if line.contains(&matching) {
                                text.as_ref().map(|text| format!("- {text}\n"))
                            } else {
                                Some(format!("{line}\n"))
                            }
                        })
                        .collect();
                    *content = lines;
                }
            }
            Op::RunRoutine { name } => {
                let Some(routine) = self.settings.routines.get(&name) else {
                    out.push(Message::Failed(format!("没有例行任务 {name}")));
                    return;
                };
                let new = NewTask {
                    title: routine.prompt.clone(),
                    project: routine.project.clone(),
                    member: Some(routine.member.clone()),
                    ..NewTask::default()
                };
                self.create(new, Source::Routine(name), now);
            }
            Op::SaveMember {
                id,
                name,
                about,
                profile,
            } => self.save_member(id, name, about, profile),
        }
    }

    /// Writes the member's profile and shows it in the team.
    fn save_member(&mut self, id: String, name: String, about: String, profile: String) {
        self.files.insert(
            format!("agents/{id}/profile.md"),
            format!("---\nname: {name}\nabout: {about}\n---\n\n{profile}\n"),
        );
        match self.status.members.iter_mut().find(|held| held.id == id) {
            Some(member) => {
                member.name = name;
                member.about = about;
            }
            None => self.status.members.push(niuma_core::MemberView {
                id,
                name,
                about,
                runtimes: Vec::new(),
                model: None,
                autonomy: niuma_core::Autonomy::default(),
            }),
        }
    }

    fn create(&mut self, new: NewTask, source: Source, now: Timestamp) {
        let id = format!("T-{:04}", self.next_task);
        self.next_task += 1;
        if !new.details.trim().is_empty() {
            self.details
                .insert(id.clone(), format!("{}\n", new.details.trim()));
        }
        self.status.tasks.insert(
            0,
            TaskView {
                project: new.project,
                repo: new.repo,
                runtime: new.runtime,
                priority: new.priority,
                source,
                created: now,
                updated: now,
                ..task(
                    &id,
                    &new.title,
                    TaskState::Inbox,
                    None,
                    new.member.as_deref().unwrap_or("lead"),
                    0,
                )
            },
        );
    }

    fn answer(&mut self, id: &str, answer: String, now: Timestamp, out: &mut Vec<Message>) {
        let Some(at) = self.status.decisions.iter().position(|c| c.id == id) else {
            // A card that was answered before is corrected.
            let asked = self
                .events
                .iter()
                .find(|e| e.kind.asks() && e.reference.as_deref() == Some(id))
                .map(|e| e.project.clone());
            if let Some(project) = asked {
                self.answered(id.to_owned(), project, answer, "已更正", now, out);
            }
            return;
        };
        let card = self.status.decisions.remove(at);
        let refused = card.kind == DecisionKind::Proposals && answer == "none";
        for task in &mut self.status.tasks {
            if task.decision.as_deref() == Some(id)
                && matches!(task.state, TaskState::Blocked | TaskState::Proposed)
            {
                task.state = if refused {
                    TaskState::Rejected
                } else {
                    TaskState::Inbox
                };
                task.updated = now;
            }
        }
        self.answered(card.id, card.project, answer, "已回答", now, out);
    }

    /// The hub's line that records how the owner answered a card.
    fn answered(
        &mut self,
        id: String,
        project: Option<String>,
        answer: String,
        verb: &str,
        now: Timestamp,
        out: &mut Vec<Message>,
    ) {
        let text = format!("{verb} {id}：{answer}");
        self.post(now, project, Some(id), text, false);
        if let Some(event) = self.events.last_mut() {
            event.from = "hub".to_owned();
            event.kind = EventKind::System;
            event.answered = Some(Answered {
                by: AnsweredBy::Owner,
                answer,
                reason: String::new(),
            });
            out.push(Message::Event(event.clone()));
        }
    }

    /// Sets the rest state the settings and the demo's night give, and holds
    /// or frees the queued tasks with it.
    fn apply_rest(&mut self, now: Timestamp) {
        let rest = &self.settings.rest;
        self.status.rest = match rest.manual.filter(|manual| manual.until > now) {
            Some(manual) => RestState {
                resting: manual.mode == RestMode::Rest,
                until: Some(manual.until),
                manual: true,
            },
            None => RestState {
                resting: rest.enabled,
                until: rest.enabled.then_some(MORNING),
                manual: false,
            },
        };
        let until = self.status.rest.until.filter(|_| self.status.rest.resting);
        for task in &mut self.status.tasks {
            let waits = task.state == TaskState::Inbox && task.priority != Priority::Urgent;
            match (&task.hold, until) {
                (None, Some(until)) if waits => task.hold = Some(Hold::Rest { until }),
                (Some(Hold::Rest { .. }), Some(until)) => task.hold = Some(Hold::Rest { until }),
                (Some(Hold::Rest { .. }), None) => task.hold = None,
                _ => {}
            }
        }
    }
}

impl Demo {
    /// A replay ends as it would on the primary: what was skipped is skipped
    /// again, everything else reaches its task.
    fn finish_replays(&mut self, now_ms: f64, out: &mut Vec<Message>) {
        let deliveries = &mut self.deliveries;
        self.replays.retain(|(before, due)| {
            if *due > now_ms {
                return true;
            }
            if let Some(delivery) = deliveries.iter_mut().find(|d| d.id == before.id) {
                if before.state == DeliveryState::Skipped {
                    delivery.clone_from(before);
                } else {
                    delivery.state = DeliveryState::Done;
                    delivery.task = before.task.clone().or_else(|| Some("T-0013".to_owned()));
                }
                out.push(Message::Delivery(delivery.clone()));
            }
            false
        });
    }
}

impl Demo {
    fn set_upkeep(&mut self, host: &str, upkeep: Upkeep, out: &mut Vec<Message>) {
        if let Some(host) = self.status.hosts.iter_mut().find(|h| h.name == host) {
            host.upkeep = Some(upkeep);
        }
        out.push(Message::Status(Box::new(self.status.clone())));
    }

    /// An update is followed by a restart, and that by the usual.
    fn advance_upkeeps(&mut self, now_ms: f64, out: &mut Vec<Message>) {
        for (host, command, due) in std::mem::take(&mut self.upkeeps) {
            if due > now_ms {
                self.upkeeps.push((host, command, due));
            } else if command == HostCommand::Update {
                if let Some(held) = self.status.hosts.iter_mut().find(|h| h.name == host) {
                    LATEST.clone_into(&mut held.version);
                }
                self.set_upkeep(&host, Upkeep::Restarting, out);
                let due = now_ms + 2.0 * STEP_MS;
                self.upkeeps.push((host, HostCommand::Restart, due));
            } else {
                self.set_upkeep(&host, Upkeep::Ready, out);
            }
        }
    }
}

impl Backend for Demo {
    fn connect(&mut self, wake: Wake) {
        if !self.inbox.is_empty() {
            wake.wake();
        }
        self.wake = wake;
    }

    fn send(&mut self, command: Command) {
        self.inbox.push_back(command);
        self.wake.wake();
    }

    fn poll(&mut self, now_ms: f64) -> Vec<Message> {
        self.now_ms = now_ms;
        let now = self.now(now_ms);
        let mut out = Vec::new();
        while let Some(command) = self.inbox.pop_front() {
            self.handle(command, now, &mut out);
        }
        self.finish_replays(now_ms, &mut out);
        self.finish_replies(now_ms, &mut out);
        self.advance_upkeeps(now_ms, &mut out);
        for at in 0..self.watches.len() {
            let watch = &self.watches[at];
            if watch.next_ms <= now_ms
                && let Some(title) = self.running(&watch.task)
                && let Some(entry) = entry(watch.step, title, now)
            {
                out.push(Message::Live(LiveFrame {
                    task: watch.task.clone(),
                    host: "mac-studio".to_owned(),
                    reset: false,
                    entries: vec![entry],
                }));
                let watch = &mut self.watches[at];
                watch.step += 1;
                watch.next_ms = now_ms + STEP_MS;
            }
        }
        out
    }

    fn now(&self, now_ms: f64) -> Timestamp {
        START + SignedDuration::from_millis(now_ms as i64)
    }

    fn tick_after(&self) -> Option<f64> {
        self.watches
            .iter()
            .filter(|w| w.step < SCRIPT && self.running(&w.task).is_some())
            .map(|w| w.next_ms)
            .chain(self.replays.iter().map(|&(_, due)| due))
            .chain(self.replies.iter().map(|&(_, due)| due))
            .chain(self.upkeeps.iter().map(|&(_, _, due)| due))
            .reduce(f64::min)
            .map(|due| (due - self.now_ms).max(0.0))
    }
}

/// What a backend loads when it connects, before any page asks.
fn connecting() -> VecDeque<Command> {
    VecDeque::from([
        Command::LoadStatus,
        Command::LoadProjects,
        Command::LoadSettings,
        Command::LoadFeed {
            project: None,
            before: None,
            limit: 100,
        },
    ])
}

/// What the agent says at the end, with one of each kind of block it may use.
const SUMMARY: &str = "\
改好了，正在录一段操作视频确认。只重绘**变化的标签**：

```mermaid
flowchart LR
  A[拖动标签] --> B{有变化?}
  B -->|是| C[重绘该标签]
  B -->|否| D[跳过]
```

| 场景 | 改前 | 改后 |
|---|---:|---:|
| 20 个标签 | 14.2 ms | 1.1 ms |
| 100 个标签 | 61.0 ms | 1.3 ms |

```rust
fn drag(&mut self, tab: TabId) {
    self.repaint(self.dirty(tab));
}
```

每帧开销从 $O(n)$ 降到 $O(1)$。

> [!WARNING]
> 旧主题没有逐个标签的缓存，仍会整条重绘。

- [x] 修改重绘范围
- [ ] 录操作视频
";

/// Entry `step` of the transcript of the running task `title`.
fn entry(step: usize, title: &str, now: Timestamp) -> Option<LiveEntry> {
    let tool = |title: &str, kind: &str, status: ToolStatus, output: &str| LiveBlock::Tool {
        title: title.to_owned(),
        kind: kind.to_owned(),
        status,
        output: output.to_owned(),
        locations: Vec::new(),
    };
    let (id, block) = match step {
        0 => (
            "prompt",
            LiveBlock::Prompt {
                text: title.to_owned(),
            },
        ),
        1 => (
            "thought",
            LiveBlock::Thought {
                text: "先找到是哪一层在重绘。".to_owned(),
            },
        ),
        2 => (
            "read",
            tool(
                "读取 src/ui/tabs.rs",
                "read",
                ToolStatus::Done,
                "fn repaint_all(&mut self) {",
            ),
        ),
        3 => (
            "test",
            tool("cargo nextest run", "execute", ToolStatus::Running, ""),
        ),
        4 => (
            "test",
            tool(
                "cargo nextest run",
                "execute",
                ToolStatus::Done,
                "128 tests run: 128 passed",
            ),
        ),
        5 => (
            "plan",
            LiveBlock::Plan {
                items: vec![
                    PlanItem {
                        text: "定位原因".to_owned(),
                        state: PlanState::Done,
                    },
                    PlanItem {
                        text: "修改并验证".to_owned(),
                        state: PlanState::Active,
                    },
                ],
            },
        ),
        6 => (
            "edit",
            tool(
                "编辑 src/ui/tabs.rs",
                "edit",
                ToolStatus::Done,
                "src/ui/tabs.rs\n-        self.repaint_all();\n+        self.repaint(dirty);\n",
            ),
        ),
        7 => (
            "message",
            LiveBlock::Message {
                text: "改好了，正在整理".to_owned(),
            },
        ),
        8 => (
            "message",
            LiveBlock::Message {
                text: SUMMARY.to_owned(),
            },
        ),
        _ => return None,
    };
    Some(LiveEntry {
        id: id.to_owned(),
        ts: now,
        block,
    })
}

/// The files of every workspace.
const WORKSPACE: [(&str, &str); 6] = [
    (
        "Cargo.toml",
        "[package]\nname = \"tern\"\nedition = \"2024\"\n",
    ),
    ("README.md", "# Tern\n\n终端。\n"),
    ("assets/icon.png", "\u{0}PNG"),
    (
        "src/main.rs",
        "mod tabs;\n\nfn main() {\n    tabs::run();\n}\n",
    ),
    (
        "src/tabs/bar.rs",
        "//! The tab bar.\n\nuse super::Tab;\n\n\
         /// Moves the dragged tab without laying out the others.\n\
         pub fn drag(tabs: &mut [Tab], from: usize, to: usize) {\n    \
         if from != to {\n        tabs.swap(from, to);\n    }\n}\n",
    ),
    (
        "src/tabs/mod.rs",
        "pub mod bar;\n\npub struct Tab;\n\npub fn run() {}\n",
    ),
];

fn folder(path: &str) -> Seen {
    let prefix = if path.is_empty() {
        String::new()
    } else {
        format!("{path}/")
    };
    let mut entries: Vec<FolderEntry> = Vec::new();
    for (file, content) in WORKSPACE {
        let Some(rest) = file.strip_prefix(&prefix) else {
            continue;
        };
        let (name, folder) = match rest.split_once('/') {
            Some((name, _)) => (name, true),
            None => (rest, false),
        };
        if entries.iter().all(|entry| entry.name != name) {
            entries.push(FolderEntry {
                name: name.to_owned(),
                folder,
                size: if folder { 0 } else { content.len() as u64 },
            });
        }
    }
    if entries.is_empty() {
        return Seen::Missing;
    }
    entries.sort_by_key(|entry| !entry.folder);
    Seen::Folder(FolderView { entries, more: 0 })
}

fn ago(minutes: i64) -> Timestamp {
    START - SignedDuration::from_mins(minutes)
}

/// A task created `minutes` ago.
fn task(
    id: &str,
    title: &str,
    state: TaskState,
    project: Option<&str>,
    member: &str,
    minutes: i64,
) -> TaskView {
    TaskView {
        branch: None,
        id: id.to_owned(),
        title: title.to_owned(),
        state,
        project: project.map(str::to_owned),
        member: member.to_owned(),
        source: Source::Owner,
        priority: Priority::Normal,
        repo: None,
        thread_key: None,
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
        created: ago(minutes),
        updated: ago(minutes),
        started: None,
        finished: None,
    }
}

/// Where the work of some tasks is and was: branch, issue, parent, last run.
fn with_history(mut tasks: Vec<TaskView>) -> Vec<TaskView> {
    for task in &mut tasks {
        match task.id.as_str() {
            "T-0012" => {
                task.branch = Some("niuma/t-0012".to_owned());
                task.model = Some("opus".to_owned());
                task.effort = Some("high".to_owned());
                task.thread_key = Some("stencil-hq/tern#91".to_owned());
            }
            "T-0009" => task.parent = Some("T-0012".to_owned()),
            "T-0020" => {
                task.host = Some("mac-studio".to_owned());
                task.runtime = Some("claude".to_owned());
                task.branch = Some("niuma/t-0020".to_owned());
                task.thread_key = Some("azhe/shop#41".to_owned());
                task.started = Some(ago(175));
            }
            _ => {}
        }
    }
    tasks
}

/// The body of a task's file: the request, then what its runs recorded.
fn body(id: &str, title: &str) -> String {
    let rest = match id {
        "T-0012" => {
            "\n复现：在标签栏里快速拖动任意标签页。\n\n\
             ## Run 2026-12-30 22:50 · mac-studio · claude · 310s\n\n\
             **error** — 复现脚本超时，换用录屏定位。CI 见 \
             https://github.com/stencil-hq/tern/actions/runs/7000000001\n\n\
             PR：https://github.com/stencil-hq/tern/pull/91，图标的改动在 \
             `5798e26d4036800f26ac9d6b7ffa5c69ea500905`，还没有合并。\n"
        }
        "T-0020" => {
            "\n## Run 2026-12-30 20:50 · mac-studio · claude · 1200s\n\n\
             **needs_decision** — 过期后回到哪一页需要你定。\n\n\
             ## Decision D-0002 · owner · 2026-12-30 21:00\n\n回到登录页。\n\n\
             ## Run 2026-12-30 21:20 · mac-studio · claude · 780s\n\n\
             **done** — 过期后回到登录页：\n\n- 拦截 401\n- 清掉本地缓存\n"
        }
        _ => "",
    };
    format!("{title}\n{rest}")
}

/// Adds what was said in tasks' threads.
fn with_threads(mut events: Vec<HubEvent>) -> Vec<HubEvent> {
    events.push(HubEvent {
        id: "E-12".to_owned(),
        client_id: None,
        ts: ago(10),
        from: "engineer".to_owned(),
        kind: EventKind::Notice,
        text: "已经在本机复现，正在看标签栏的重绘路径。".to_owned(),
        reference: Some("T-0012".to_owned()),
        project: Some("tern".to_owned()),
        thread: true,
        options: Vec::new(),
        recommendation: None,
        attachments: Vec::new(),
        withdrawn: None,
        answered: None,
    });
    events
}

/// A task that runs on `host` since `minutes` ago.
fn running(mut task: TaskView, host: &str, runtime: &str, minutes: i64, step: &str) -> TaskView {
    task.state = TaskState::Active;
    task.host = Some(host.to_owned());
    task.runtime = Some(runtime.to_owned());
    task.started = Some(ago(minutes));
    task.updated = ago(1);
    task.activity = Some(Activity {
        at: ago(1),
        step: step.to_owned(),
        steps: 12,
        plan: Vec::new(),
    });
    task
}

/// A task closed `minutes` ago.
fn finished(mut task: TaskView, state: TaskState, minutes: i64, summary: &str) -> TaskView {
    task.state = state;
    task.finished = Some(ago(minutes));
    task.updated = ago(minutes);
    task.summary = Some(summary.to_owned());
    task
}

/// A task that an open card stands for.
fn carded(mut task: TaskView, state: TaskState, decision: &str) -> TaskView {
    task.state = state;
    task.decision = Some(decision.to_owned());
    task
}

fn held(mut task: TaskView, hold: Hold) -> TaskView {
    task.hold = Some(hold);
    task
}

fn tasks() -> Vec<TaskView> {
    use TaskState::{Inbox, Waiting};
    let tern = Some("tern");
    let shop = Some("shop");
    let docs = Some("docs");
    let rest = Hold::Rest { until: MORNING };
    let mut review = running(
        task(
            "T-0013",
            "审查 PR #214：终端滚动性能",
            Inbox,
            tern,
            "reviewer",
            12,
        ),
        "mac-studio",
        "codex",
        8,
        "读取 PR 的改动",
    );
    review.source = Source::Webhook("github".to_owned());
    review.repo = Some("azhe/tern".to_owned());
    review.thread_key = Some("azhe/tern#214".to_owned());
    let mut ci = task(
        "T-0015",
        "升级 wgpu 到新版本",
        Waiting,
        tern,
        "engineer",
        300,
    );
    ci.wait = Some(Wait {
        reason: WaitReason::Ci,
        on: "PR 的 CI 跑完".to_owned(),
        until: None,
        check: None,
    });
    vec![
        held(
            task(
                "T-0040",
                "看看 NAS 备份脚本为什么失败",
                Inbox,
                None,
                "engineer",
                18,
            ),
            rest.clone(),
        ),
        held(
            task(
                "T-0023",
                "订单导出支持按日期筛选",
                Inbox,
                shop,
                "engineer",
                50,
            ),
            Hold::NoHost {
                needs: vec!["android".to_owned()],
            },
        ),
        held(
            task(
                "T-0031",
                "把快速上手翻译成英文",
                Inbox,
                docs,
                "engineer",
                70,
            ),
            Hold::Retry { until: ago(-4) },
        ),
        running(
            task(
                "T-0012",
                "修复 macOS 上拖拽标签页时闪烁",
                Inbox,
                tern,
                "engineer",
                40,
            ),
            "mac-studio",
            "claude",
            25,
            "cargo nextest run",
        ),
        review,
        running(
            task(
                "T-0022",
                "商品详情页首屏加载优化",
                Inbox,
                shop,
                "engineer",
                95,
            ),
            "nuc-linux",
            "omp",
            42,
            "分析首屏资源体积",
        ),
        held(
            task(
                "T-0014",
                "命令面板高亮匹配到的字",
                Inbox,
                tern,
                "engineer",
                35,
            ),
            rest,
        ),
        ci,
        carded(
            task(
                "T-0016",
                "启动时缓存 GPU 管线",
                Inbox,
                tern,
                "engineer",
                180,
            ),
            TaskState::Blocked,
            "D-0003",
        ),
        carded(
            task(
                "T-0021",
                "结算页优惠券叠加算错",
                Inbox,
                shop,
                "engineer",
                200,
            ),
            TaskState::Blocked,
            "D-0004",
        ),
        carded(
            task("T-0024", "微信支付回调加重试", Inbox, shop, "lead", 30),
            TaskState::Proposed,
            "P-0001",
        ),
        finished(
            task("T-0009", "整理快捷键文档", Inbox, tern, "engineer", 900),
            TaskState::Done,
            620,
            "快捷键按场景分了组",
        ),
        finished(
            task(
                "T-0007",
                "修复 Windows 上的字体回退",
                Inbox,
                tern,
                "engineer",
                1500,
            ),
            TaskState::Failed,
            1300,
            "没有 Windows 机器可以验证",
        ),
        finished(
            task(
                "T-0020",
                "修复登录过期后白屏",
                Inbox,
                shop,
                "engineer",
                1000,
            ),
            TaskState::Done,
            140,
            "过期后回到登录页",
        ),
        finished(
            task("T-0018", "删掉旧版本的兼容代码", Inbox, shop, "lead", 3000),
            TaskState::Rejected,
            2880,
            "先留着",
        ),
        finished(
            task(
                "T-0030",
                "修正 API 参考里的坏链接",
                Inbox,
                docs,
                "engineer",
                500,
            ),
            TaskState::Done,
            260,
            "改了 14 处链接",
        ),
        held(
            task(
                "T-0002",
                "旧官网换域名",
                Inbox,
                Some("old-site"),
                "lead",
                9000,
            ),
            Hold::Archived,
        ),
    ]
}

fn cards() -> Vec<DecisionView> {
    let card = |id: &str,
                kind: DecisionKind,
                project: &str,
                task: Option<&str>,
                question: &str,
                options: &[&str],
                recommendation: Option<usize>,
                minutes: i64| DecisionView {
        id: id.to_owned(),
        kind,
        project: Some(project.to_owned()),
        task: task.map(str::to_owned),
        member: "lead".to_owned(),
        question: question.to_owned(),
        body: String::new(),
        options: options.iter().map(|&o| o.to_owned()).collect(),
        recommendation: recommendation.and_then(|i| options.get(i).map(|&o| o.to_owned())),
        attachments: Vec::new(),
        created: ago(minutes),
    };
    vec![
        card(
            "D-0003",
            DecisionKind::Decision,
            "tern",
            Some("T-0016"),
            "GPU 管线缓存默认开启吗？",
            &[
                "A. 默认开启，内存多占约 80 MB",
                "B. 默认关闭，在设置里可开",
                "C. 按显存大小自动决定",
            ],
            Some(2),
            160,
        ),
        card(
            "D-0004",
            DecisionKind::Decision,
            "shop",
            Some("T-0021"),
            "两张满减券能叠加使用吗？",
            &["A. 可以叠加", "B. 只取面额大的一张"],
            Some(1),
            110,
        ),
        card(
            "D-0005",
            DecisionKind::Menu,
            "tern",
            None,
            "接下来做哪些？",
            &[
                "1. 补充终端的无障碍标签",
                "2. 给设置页加搜索",
                "3. 清理过期的依赖",
            ],
            None,
            45,
        ),
        card(
            "P-0001",
            DecisionKind::Proposals,
            "shop",
            Some("T-0024"),
            "有 1 个提议的任务等你批准",
            &["1. 微信支付回调加重试"],
            None,
            30,
        ),
    ]
}

fn status() -> Status {
    let account = |id: &str, runtime: &str, state: AccountState| AccountView {
        id: id.to_owned(),
        runtime: runtime.to_owned(),
        label: id.to_owned(),
        state,
        until: (state == AccountState::Cooldown).then_some(ago(-95)),
    };
    let host = |name: &str, primary: bool, os: &str, arch: &str| HostView {
        name: name.to_owned(),
        primary,
        seen: ago(1),
        os: os.to_owned(),
        arch: arch.to_owned(),
        version: "0.1.0".to_owned(),
        upkeep: Some(Upkeep::Ready),
        caps: vec![os.to_owned()],
        load: HostLoad {
            cores: 12,
            cpu: 0.42,
            mem_free_pct: 55.0,
            disk_free_gb: 214.0,
            owner_active: false,
        },
        running: Vec::new(),
        max_parallel: 3,
        accounts: Vec::new(),
        runtimes: vec!["claude".to_owned(), "codex".to_owned(), "omp".to_owned()],
        activity: BTreeMap::new(),
    };
    let mut studio = host("mac-studio", true, "macos", "aarch64");
    studio.running = vec!["T-0012".to_owned(), "T-0013".to_owned()];
    studio.accounts = vec![
        account("claude-main", "claude", AccountState::Ok),
        account("codex-main", "codex", AccountState::Cooldown),
    ];
    let mut nuc = host("nuc-linux", false, "linux", "x86_64");
    nuc.running = vec!["T-0022".to_owned()];
    nuc.accounts = vec![account("omp-main", "omp", AccountState::Ok)];
    nuc.load.owner_active = true;
    let mut mini = host("mac-mini", false, "macos", "aarch64");
    mini.seen = ago(180);
    mini.accounts = vec![account("claude-main", "claude", AccountState::NeedsLogin)];
    let member = |id: &str, name: &str, about: &str| MemberView {
        id: id.to_owned(),
        name: name.to_owned(),
        about: about.to_owned(),
        runtimes: Vec::new(),
        model: None,
        autonomy: Autonomy::Onboarding,
    };
    let runtime =
        |id: &str, name: &str, models: &[(&str, &str)], effort: Option<&str>| RuntimeView {
            id: id.to_owned(),
            name: name.to_owned(),
            hosts: vec!["mac-studio".to_owned(), "nuc-linux".to_owned()],
            protocol: Some(1),
            version: None,
            models: models
                .iter()
                .map(|&(id, name)| (id.to_owned(), name.to_owned()))
                .collect(),
            efforts: effort
                .iter()
                .flat_map(|_| ["low", "medium", "high", "xhigh"])
                .map(|level| (level.to_owned(), level.to_owned()))
                .collect(),
            model: models.first().map(|&(id, _)| id.to_owned()),
            effort: effort.map(str::to_owned),
            custom: false,
        };
    Status {
        tasks: with_history(tasks())
            .into_iter()
            .chain([routine_run()])
            .collect(),
        decisions: cards(),
        hosts: vec![studio, nuc, mini],
        members: vec![
            member("lead", "组长", "拆任务、排优先级、答复你"),
            member("engineer", "工程师", "实现和修复"),
            member("reviewer", "审查", "审查 PR"),
        ],
        runtimes: vec![
            runtime(
                "claude",
                "Claude Code",
                &[("default", "default"), ("opus", "opus"), ("haiku", "haiku")],
                Some("high"),
            ),
            runtime(
                "codex",
                "Codex",
                &[("gpt-5.2", "gpt-5.2"), ("gpt-5.2-codex", "gpt-5.2-codex")],
                Some("medium"),
            ),
            runtime("omp", "omp", &[], None),
            RuntimeView {
                hosts: Vec::new(),
                protocol: None,
                ..runtime("gemini", "Gemini CLI", &[], None)
            },
        ],
        rest: RestState {
            resting: true,
            until: Some(MORNING),
            manual: false,
        },
        project_rest: BTreeMap::new(),
    }
}

fn projects() -> Vec<Project> {
    let project = |slug: &str, name: &str, goal: &str, color: u8, order: i32| Project {
        slug: slug.to_owned(),
        name: name.to_owned(),
        goal: goal.to_owned(),
        color,
        repos: vec![format!("azhe/{slug}")],
        folders: BTreeMap::new(),
        member: None,
        runtimes: Vec::new(),
        checks: Vec::new(),
        webhooks: Default::default(),
        rest: None,
        max_parallel: None,
        order,
        archived: false,
        created: ago(60 * 24 * 30),
    };
    let mut old = project("old-site", "旧官网", "已下线", 5, 0);
    old.archived = true;
    vec![
        project("tern", "Tern 终端", "做一个顺手的原生终端", 0, 1),
        project("shop", "商城小程序", "稳定下单和支付", 2, 2),
        project("docs", "文档站", "让新用户十分钟跑起来", 4, 3),
        old,
    ]
}

fn settings() -> Settings {
    let routine = |project: &str, every: &str, member: &str, prompt: &str| Routine {
        project: Some(project.to_owned()),
        every: every.to_owned(),
        member: member.to_owned(),
        prompt: prompt.to_owned(),
        ..Routine::default()
    };
    Settings {
        owner: Owner {
            name: "阿哲".to_owned(),
            github: "azhe".to_owned(),
            ..Owner::default()
        },
        members: BTreeMap::from([(
            "engineer".to_owned(),
            niuma_core::MemberSettings {
                runtimes: vec!["claude".to_owned(), "codex".to_owned()],
                model: Some("opus".to_owned()),
                ..niuma_core::MemberSettings::default()
            },
        )]),
        routines: BTreeMap::from([
            (
                "daily-check".to_owned(),
                routine("tern", "daily 09:00", "lead", "巡检昨天的 CI 和 issue"),
            ),
            (
                "deps".to_owned(),
                routine("shop", "weekly MON 09:00", "engineer", "检查依赖更新"),
            ),
        ]),
        accounts: [
            ("claude-main", "claude", 10),
            ("codex-main", "codex", 5),
            ("omp-main", "omp", 0),
        ]
        .map(|(id, runtime, priority)| niuma_core::Account {
            id: id.to_owned(),
            runtime: runtime.to_owned(),
            label: String::new(),
            priority,
            disabled: false,
            env: BTreeMap::new(),
        })
        .into(),
        ..Settings::default()
    }
}

fn events() -> Vec<HubEvent> {
    let event = |id: u32,
                 minutes: i64,
                 from: &str,
                 kind: EventKind,
                 project: Option<&str>,
                 reference: Option<&str>,
                 text: &str| HubEvent {
        id: format!("E-{id}"),
        client_id: None,
        ts: ago(minutes),
        from: from.to_owned(),
        kind,
        text: text.to_owned(),
        reference: reference.map(str::to_owned),
        project: project.map(str::to_owned),
        thread: false,
        options: Vec::new(),
        recommendation: None,
        attachments: Vec::new(),
        withdrawn: None,
        answered: None,
    };
    let tern = Some("tern");
    let shop = Some("shop");
    let docs = Some("docs");
    let mut judged = event(
        14,
        499,
        "hub",
        EventKind::System,
        tern,
        Some("D-0001"),
        "按先例替你回答了 D-0001：A. info",
    );
    judged.answered = Some(Answered {
        by: AnsweredBy::Judge,
        answer: "A. info".to_owned(),
        reason: "原则里写了：默认不刷屏，debug 只在排查问题时打开".to_owned(),
    });
    let mut events = vec![
        event(
            1,
            700,
            "hub",
            EventKind::Digest,
            tern,
            None,
            "休息期间：完成 2 个任务，1 张卡片在等你",
        ),
        event(
            2,
            620,
            "engineer",
            EventKind::Result,
            tern,
            Some("T-0009"),
            "快捷键文档按场景分了组",
        ),
        event(
            13,
            500,
            "lead",
            EventKind::Decision,
            tern,
            Some("D-0001"),
            "日志默认级别用哪个？",
        ),
        judged,
        event(
            3,
            300,
            "owner",
            EventKind::Owner,
            None,
            None,
            "今晚先处理支付相关的问题",
        ),
        event(
            4,
            260,
            "engineer",
            EventKind::Result,
            docs,
            Some("T-0030"),
            "改了 14 处坏链接",
        ),
        event(
            5,
            160,
            "lead",
            EventKind::Decision,
            tern,
            Some("D-0003"),
            "GPU 管线缓存默认开启吗？",
        ),
        event(
            6,
            140,
            "engineer",
            EventKind::Result,
            shop,
            Some("T-0020"),
            "登录过期后回到登录页，不再白屏",
        ),
        event(
            7,
            110,
            "lead",
            EventKind::Decision,
            shop,
            Some("D-0004"),
            "两张满减券能叠加使用吗？",
        ),
        event(
            8,
            60,
            "hub",
            EventKind::Login,
            None,
            None,
            "codex-main 需要重新登录",
        ),
        event(
            9,
            45,
            "lead",
            EventKind::Menu,
            tern,
            Some("D-0005"),
            "接下来做哪些？",
        ),
        event(
            10,
            30,
            "lead",
            EventKind::Proposals,
            shop,
            Some("P-0001"),
            "有 1 个提议的任务等你批准",
        ),
        event(
            11,
            20,
            "hub",
            EventKind::System,
            None,
            None,
            "nuc-linux 已上线",
        ),
    ];
    // An event that asks carries its card's choices.
    let cards = cards();
    for event in events.iter_mut().filter(|e| e.kind.asks()) {
        if event.reference.as_deref() == Some("D-0001") {
            event.options = vec!["A. info".to_owned(), "B. debug".to_owned()];
            event.recommendation = event.options.first().cloned();
        } else if let Some(card) = cards
            .iter()
            .find(|c| event.reference.as_deref() == Some(c.id.as_str()))
        {
            event.options.clone_from(&card.options);
            event.recommendation.clone_from(&card.recommendation);
        }
    }
    events
}

fn deliveries() -> Vec<DeliveryView> {
    let delivery = |id: &str,
                    source: &str,
                    event: &str,
                    minutes: i64,
                    state: DeliveryState,
                    reason: Option<&str>,
                    task: Option<&str>| DeliveryView {
        id: id.to_owned(),
        source: source.to_owned(),
        event: event.to_owned(),
        repo: (source == "github").then(|| "azhe/tern".to_owned()),
        received: ago(minutes),
        state,
        reason: reason.map(str::to_owned),
        task: task.map(str::to_owned),
    };
    vec![
        delivery("d-3", "monitor", "", 3, DeliveryState::Queued, None, None),
        delivery(
            "d-2",
            "github",
            "pull_request.opened",
            12,
            DeliveryState::Done,
            None,
            Some("T-0013"),
        ),
        delivery(
            "d-1",
            "github",
            "issue_comment.created",
            200,
            DeliveryState::Skipped,
            Some("评论来自机器人"),
            None,
        ),
        delivery(
            "d-0",
            "github",
            "workflow_run.completed",
            1500,
            DeliveryState::Failed,
            Some("仓库还没有 clone 到任何机器"),
            None,
        ),
    ]
}

fn github() -> GithubHook {
    GithubHook {
        url: "https://niuma.example.workers.dev/hook/github".to_owned(),
        configured: true,
    }
}

/// This morning's run of the routine `daily-check`.
fn routine_run() -> TaskView {
    let mut run = finished(
        task(
            "T-0008",
            "巡检昨天的 CI 和 issue",
            TaskState::Inbox,
            Some("tern"),
            "lead",
            880,
        ),
        TaskState::Done,
        860,
        "CI 全部通过，没有新 issue",
    );
    run.source = Source::Routine("daily-check".to_owned());
    run
}

fn files() -> BTreeMap<String, String> {
    [
        (
            "reports/general/2026-12-29.md",
            "# 昨日小结\n\n完成 3 个任务。\n\n- T-0009 整理快捷键文档\n- T-0020 修复登录过期后白屏\n- T-0030 修正坏链接\n",
        ),
        (
            "reports/shop/payment.md",
            "# 支付回调排查\n\n超时没有重试。来自 T-0021。\n\n## 结论\n\n1. 回调超时是 `5s`，网关偶尔超过\n2. 失败后没有进重试队列\n\n| 时间 | 失败次数 |\n|---|---|\n| 周一 | 3 |\n| 周二 | 7 |\n",
        ),
        (
            "reports/tern/scroll.md",
            "# 滚动性能\n\n掉帧在字形缓存。\n",
        ),
        (
            "agents/lead/profile.md",
            "---\nname: 组长\nabout: 拆任务、排优先级、答复你\n---\n\n先弄清目标，再把大事拆成能独立完成的任务。\n",
        ),
        (
            "agents/engineer/profile.md",
            "---\nname: 工程师\nabout: 实现和修复\n---\n\n先复现，再改；改完跑相关测试。\n",
        ),
        (
            "agents/reviewer/profile.md",
            "---\nname: 审查\nabout: 审查 PR\n---\n\n按文件和行号留评论，从不批准。\n",
        ),
        ("memory/owner.md", "- 界面文案用中文\n"),
        ("policies/review.md", "- 合并前要跑测试\n"),
    ]
    .into_iter()
    .map(|(path, content)| (path.to_owned(), content.to_owned()))
    .collect()
}
