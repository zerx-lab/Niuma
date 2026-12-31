//! [`Remote`]: the app's data from the owner's hub, over its HTTP routes and
//! the owner stream, on a tokio runtime of its own.
//!
//! One task owns the session. It takes the commands, runs each call on a task
//! of its own and hands the answers to the window. Calls of one kind on one
//! thing run one after another, so two saves cannot overtake each other; an
//! answer of an earlier session is dropped.

use std::{
    collections::HashMap,
    future, io,
    io::Write as _,
    mem::{Discriminant, discriminant},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use brayer::window::Wake;
use jiff::Timestamp;
use niuma_core::{ClientFrame, Commanded, LookRequest, OwnerFrame};
use niuma_hub::{Error, Hub, OwnerStream, Releases, StreamEvent, owner_stream};
use serde::{Deserialize, Serialize};
use tokio::{
    runtime::{Builder, Runtime},
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
    task::{JoinHandle, JoinSet},
};

use crate::{
    state::{Backend, Command, Connection, FileInfo, GithubHook, LoginDelivery, Message},
    text,
};

/// Events of one page of a channel.
const PAGE: u32 = 100;
/// Pages read back after a reconnect; what is older comes by scrolling.
const CATCH_UP_PAGES: usize = 10;
const DAEMON_TIMEOUT: Duration = Duration::from_secs(20);

/// Where [`Remote`] finds its hub and its session.
#[derive(Debug, Default)]
pub struct Config {
    /// `--url`.
    pub url: Option<String>,
    /// `app.json`, which keeps the address and the session.
    pub file: Option<PathBuf>,
    /// The `niumad` that gives a session without a login.
    pub daemon: Option<PathBuf>,
}

/// The owner's hub as the app's [`Backend`].
pub struct Remote {
    commands: UnboundedSender<Command>,
    inbox: Arc<Inbox>,
    /// Runs the calls and the stream; taken only by `drop`.
    runtime: Option<Runtime>,
}

impl Remote {
    pub fn new(config: Config) -> io::Result<Self> {
        // What these threads say is in the language of the app they work for.
        let language = text::shared();
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("niuma-hub")
            .on_thread_start(move || text::join(language.clone()))
            .enable_all()
            .build()?;
        let (commands, received) = mpsc::unbounded_channel();
        let inbox = Arc::<Inbox>::default();
        let (done, finished) = mpsc::unbounded_channel();
        let actor = Actor {
            inbox: Arc::clone(&inbox),
            file: config.file,
            url: None,
            session: None,
            epoch: 0,
            connection: Connection::Connecting,
            lanes: HashMap::new(),
            done,
        };
        runtime.spawn(actor.run(config.url, config.daemon, received, finished));
        Ok(Self {
            commands,
            inbox,
            runtime: Some(runtime),
        })
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        // The wake holds the window's view, which macOS releases on the main
        // thread. Were the actor the last to hold it, its thread would wait for
        // this one, while this one waits for the runtime to stop.
        let wake = std::mem::take(&mut self.inbox.lock().wake);
        drop(wake);
        // Dropping the runtime would wait for a host name being looked up,
        // which nothing can cancel, with the window frozen meanwhile.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl Backend for Remote {
    fn connect(&mut self, wake: Wake) {
        let mut held = self.inbox.lock();
        if !held.messages.is_empty() {
            wake.wake();
        }
        held.wake = wake;
    }

    fn send(&mut self, command: Command) {
        // Fails only while the runtime goes down.
        let _ = self.commands.send(command);
    }

    fn poll(&mut self, _now_ms: f64) -> Vec<Message> {
        std::mem::take(&mut self.inbox.lock().messages)
    }
}

/// What waits for the window.
#[derive(Default)]
struct Held {
    messages: Vec<Message>,
    wake: Wake,
}

#[derive(Default)]
struct Inbox(Mutex<Held>);

impl Inbox {
    fn lock(&self) -> MutexGuard<'_, Held> {
        // Nothing panics while it is held.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `app.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    url: Option<String>,
    session: Option<String>,
    /// The owner logged out: the daemon is not asked for a new session.
    signed_out: bool,
}

impl Saved {
    fn load(path: &Path) -> io::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    /// Writes the file so that only the owner can read it.
    fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let part = path.with_extension("part");
        // A leftover would keep its own permissions.
        match std::fs::remove_file(&part) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options
            .open(&part)?
            .write_all(&serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(part, path)
    }
}

/// Calls of one lane run one after another.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Lane {
    Login,
    Feed(Option<String>),
    Send,
    Act,
    Status,
    Tasks,
    Task(String),
    Settings,
    Projects,
    File(String),
    Look(LookRequest),
    Command(String),
    Release,
    Upload,
    Media(String),
    Secrets,
    Hooks,
    Deliveries,
    Host,
}

/// What a task tells the actor.
#[expect(
    clippy::large_enum_variant,
    reason = "moved through a channel, few at a time"
)]
enum Done {
    Message(Message),
    /// A call failed; the words say what did not work.
    Failed(&'static str, Error),
    /// A login did not work; the words are the whole sentence.
    Refused(String),
    /// A login got a session.
    Session(String),
    /// Everything was loaded, or could not be.
    Loaded(Result<(), Error>),
    /// The task's messages were all it had to say.
    Nothing,
}

struct Session {
    hub: Hub,
    /// Opened after the first load.
    stream: Option<OwnerStream>,
    /// Whether everything has been loaded once.
    loaded: bool,
    /// The newest event delivered.
    latest: Option<Timestamp>,
    /// The tasks whose pages are open.
    watch: Vec<String>,
    /// What other pages loaded last, one of each kind, to load after a
    /// reconnect.
    reload: HashMap<Discriminant<Command>, Command>,
}

struct Actor {
    inbox: Arc<Inbox>,
    file: Option<PathBuf>,
    /// The hub of the session, or of the login under way.
    url: Option<String>,
    session: Option<Session>,
    /// Counts sessions; see [`Done`].
    epoch: u64,
    connection: Connection,
    lanes: HashMap<Lane, JoinHandle<()>>,
    done: UnboundedSender<(u64, Done)>,
}

impl Actor {
    async fn run(
        mut self,
        url: Option<String>,
        daemon: Option<PathBuf>,
        mut commands: UnboundedReceiver<Command>,
        mut finished: UnboundedReceiver<(u64, Done)>,
    ) {
        // Commands sent meanwhile wait in the channel.
        self.start(url, daemon).await;
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => self.command(command),
                    None => return,
                },
                Some((epoch, done)) = finished.recv() => {
                    if epoch == self.epoch {
                        self.finished(done);
                    }
                }
                event = next_event(&mut self.session) => self.streamed(event),
            }
        }
    }

    /// Signs in with the saved session or the daemon's, else asks the app to
    /// show the login.
    async fn start(&mut self, url: Option<String>, daemon: Option<PathBuf>) {
        let saved = match self.file.as_deref().map(Saved::load) {
            Some(Ok(saved)) => saved,
            Some(Err(error)) => {
                self.emit(Message::Failed(text::labeled(
                    text::APP_FILE_UNREADABLE.get(),
                    error,
                )));
                Saved::default()
            }
            None => Saved::default(),
        };
        let wanted = url.as_deref().map(normalize_url);
        let held = saved.url.as_deref().map(normalize_url);
        self.url = wanted.clone().or_else(|| held.clone());
        let same = self.url == held;
        let mut session = saved.session.filter(|_| same);
        if session.is_none()
            && !(saved.signed_out && same)
            && let Some(daemon) = daemon
        {
            match app_session(&daemon).await {
                Ok((url, granted)) => {
                    let url = normalize_url(&url);
                    if wanted.as_ref().is_none_or(|wanted| *wanted == url) {
                        self.url = Some(url);
                        self.save(Some(&granted), false);
                        session = Some(granted);
                    }
                }
                // Not joined, for one: the login page is the way in.
                Err(error) => eprintln!("niumad app-session: {error}"),
            }
        }
        if let Some(url) = self.url.clone() {
            self.emit(Message::Hub(url));
        }
        match (self.url.clone(), session) {
            (Some(url), Some(session)) => self.begin(&url, session),
            _ => {
                self.connection = Connection::SignedOut;
                self.emit(Message::SignedOut);
            }
        }
    }

    fn emit(&self, message: Message) {
        let mut held = self.inbox.lock();
        held.messages.push(message);
        held.wake.wake();
    }

    fn set_connection(&mut self, connection: Connection) {
        if self.connection != connection {
            self.connection = connection;
            self.emit(Message::Connection(connection));
        }
    }

    fn save(&self, session: Option<&str>, signed_out: bool) {
        let Some(file) = &self.file else { return };
        let saved = Saved {
            url: self.url.clone(),
            session: session.map(str::to_owned),
            signed_out,
        };
        if let Err(error) = saved.save(file) {
            self.emit(Message::Failed(text::labeled(
                text::SESSION_UNSAVED.get(),
                error,
            )));
        }
    }

    /// Starts a session: loads everything, then opens the stream.
    fn begin(&mut self, url: &str, session: String) {
        self.epoch += 1;
        self.lanes.clear();
        self.session = Some(Session {
            hub: Hub::new(url, Some(session)),
            stream: None,
            loaded: false,
            latest: None,
            watch: Vec::new(),
            reload: HashMap::new(),
        });
        self.set_connection(Connection::Connecting);
        self.load();
    }

    fn sign_out(&mut self, by_owner: bool) {
        self.epoch += 1;
        self.session = None;
        self.lanes.clear();
        self.connection = Connection::SignedOut;
        self.save(None, by_owner);
        self.emit(Message::SignedOut);
    }

    /// The hub refused the session.
    fn expired(&mut self) {
        if self.session.is_some() {
            self.sign_out(false);
            self.emit(Message::Failed(text::SESSION_EXPIRED.get().to_owned()));
        }
    }

    fn logout(&mut self) {
        let Some(session) = &self.session else { return };
        let hub = session.hub.clone();
        self.sign_out(true);
        // Forgotten here whatever the hub answers.
        let (done, epoch) = (self.done.clone(), self.epoch);
        tokio::spawn(async move {
            match hub.logout().await {
                Ok(()) | Err(Error::Unauthorized) => {}
                Err(error) => {
                    let message = text::failed(text::DO_LOGOUT.get(), &why(&error));
                    let _ = done.send((epoch, Done::Refused(message)));
                }
            }
        });
    }

    /// Runs `work` after what its lane already runs.
    fn queue(&mut self, lane: Lane, work: impl Future<Output = Done> + Send + 'static) {
        self.lanes.retain(|_, task| !task.is_finished());
        let before = self.lanes.remove(&lane);
        let (done, epoch) = (self.done.clone(), self.epoch);
        let task = tokio::spawn(async move {
            if let Some(before) = before {
                // However it ended, it is over.
                let _ = before.await;
            }
            // Fails only when the actor is gone.
            let _ = done.send((epoch, work.await));
        });
        self.lanes.insert(lane, task);
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::UseHub { url } => {
                // What the last hub still answers is not about this one.
                self.epoch += 1;
                self.lanes.clear();
                let url = normalize_url(&url);
                self.url = Some(url.clone());
                self.emit(Message::Hub(url));
            }
            Command::StartLogin { email } => {
                let Some(url) = &self.url else {
                    self.emit(Message::Failed(text::LOGIN_NO_HUB.get().to_owned()));
                    return;
                };
                let hub = Hub::new(url, None);
                self.queue(Lane::Login, start_login(hub, email));
            }
            Command::VerifyLogin { email, code } => {
                let Some(url) = &self.url else {
                    self.emit(Message::Failed(text::LOGIN_NO_HUB.get().to_owned()));
                    return;
                };
                let hub = Hub::new(url, None);
                self.queue(Lane::Login, verify_login(hub, email, code));
            }
            Command::Logout => self.logout(),
            Command::HostSession { label } => {
                let Some(session) = &self.session else { return };
                let hub = session.hub.clone();
                self.queue(Lane::Host, async move {
                    match hub.host_session(&label).await {
                        Ok(session) => Done::Session(session),
                        // A route for machines: refusing it says nothing about
                        // the owner's session.
                        Err(error) => {
                            Done::Refused(text::failed(text::DO_JOIN.get(), &why(&error)))
                        }
                    }
                });
            }
            Command::Watch { tasks } => {
                let Some(session) = &mut self.session else {
                    return;
                };
                if let Some(stream) = &session.stream {
                    stream.send(ClientFrame::Watch {
                        tasks: tasks.clone(),
                    });
                }
                session.watch = tasks;
            }
            command => self.call(command),
        }
    }

    /// Runs the call of a command of a signed-in app.
    fn call(&mut self, command: Command) {
        let Some(session) = &mut self.session else {
            return;
        };
        let lane = match &command {
            Command::LoadFeed { project, .. } => Lane::Feed(project.clone()),
            Command::Send(_) => Lane::Send,
            Command::Act(_) => Lane::Act,
            Command::LoadStatus => Lane::Status,
            Command::LoadTasks(_) => Lane::Tasks,
            Command::LoadTask { id } => Lane::Task(id.clone()),
            Command::LoadSettings | Command::SaveSettings(_) => Lane::Settings,
            Command::LoadProjects | Command::SaveProject(_) | Command::DeleteProject { .. } => {
                Lane::Projects
            }
            Command::ListFiles { prefix: path } | Command::ReadFile { path } => {
                Lane::File(path.clone())
            }
            Command::Look(request) => Lane::Look(request.clone()),
            Command::Tell(request) => Lane::Command(request.host.clone()),
            Command::LoadRelease => Lane::Release,
            Command::UploadMedia { .. } => Lane::Upload,
            Command::LoadMedia { url } => Lane::Media(url.clone()),
            Command::LoadSecrets | Command::SetSecret { .. } => Lane::Secrets,
            Command::LoadHooks
            | Command::CreateHook(_)
            | Command::SaveHook(_)
            | Command::DeleteHook { .. }
            | Command::NewGithubSecret => Lane::Hooks,
            Command::LoadDeliveries { .. } | Command::ReplayDelivery { .. } => Lane::Deliveries,
            Command::JoinHost { .. } => Lane::Host,
            Command::UseHub { .. }
            | Command::StartLogin { .. }
            | Command::VerifyLogin { .. }
            | Command::Logout
            | Command::HostSession { .. }
            | Command::Watch { .. } => unreachable!("handled by `command`"),
        };
        if matches!(
            command,
            Command::LoadTasks(crate::state::TaskQuery { before: None, .. })
                | Command::LoadDeliveries { before: None, .. }
                | Command::LoadHooks
                | Command::LoadSecrets
                | Command::ListFiles { .. }
                | Command::ReadFile { .. }
        ) {
            session
                .reload
                .insert(discriminant(&command), command.clone());
        }
        let hub = session.hub.clone();
        let emit = self.emitter();
        self.queue(lane, async move {
            let mut next = Some(command);
            while let Some(command) = next.take() {
                let what = action(&command);
                match perform(&hub, command, &emit).await {
                    Ok(follow) => next = follow,
                    Err(error) => return Done::Failed(what, error),
                }
            }
            Done::Nothing
        });
    }

    /// Sends messages of the current session from a task.
    fn emitter(&self) -> impl Fn(Message) + Send + Sync + use<> {
        let (done, epoch) = (self.done.clone(), self.epoch);
        move |message| {
            let _ = done.send((epoch, Done::Message(message)));
        }
    }

    /// Loads what the app shows when it connects.
    fn load(&mut self) {
        let Some(session) = &self.session else { return };
        let hub = session.hub.clone();
        let emit = self.emitter();
        self.queue(Lane::Status, async move {
            Done::Loaded(load(&hub, &emit).await)
        });
    }

    /// Loads what may have been missed while the stream was away.
    fn catch_up(&mut self) {
        let Some(session) = &self.session else { return };
        let hub = session.hub.clone();
        let since = session.latest.unwrap_or_default();
        let tasks = session.watch.iter().cloned();
        let pages: Vec<Command> = tasks
            .map(|id| Command::LoadTask { id })
            .chain(session.reload.values().cloned())
            .collect();
        let emit = self.emitter();
        self.queue(Lane::Feed(None), async move {
            match missed(&hub, since, &emit).await {
                Ok(()) => Done::Nothing,
                Err(error) => Done::Failed(text::DO_LOAD_FEED.get(), error),
            }
        });
        for command in [
            Command::LoadStatus,
            Command::LoadProjects,
            Command::LoadSettings,
        ]
        .into_iter()
        .chain(pages)
        {
            self.call(command);
        }
    }

    fn deliver(&mut self, message: Message) {
        if let Some(session) = &mut self.session {
            let newest = match &message {
                Message::Feed(events) => events.iter().map(|e| e.ts).max(),
                Message::Event(event) => Some(event.ts),
                _ => None,
            };
            session.latest = session.latest.max(newest);
        }
        self.emit(message);
    }

    fn finished(&mut self, done: Done) {
        match done {
            Done::Message(message) => self.deliver(message),
            Done::Failed(_, Error::Unauthorized) | Done::Loaded(Err(Error::Unauthorized)) => {
                self.expired();
            }
            Done::Failed(what, error) => {
                self.emit(Message::Failed(text::failed(what, &why(&error))));
            }
            Done::Refused(message) => self.emit(Message::Failed(message)),
            Done::Session(session) => {
                let Some(url) = self.url.clone() else { return };
                self.save(Some(&session), false);
                self.emit(Message::SignedIn {
                    session: session.clone(),
                });
                // The app takes a sign-in as connected; `begin` corrects that
                // until the stream says so.
                self.connection = Connection::Live;
                self.begin(&url, session);
            }
            Done::Nothing => {}
            Done::Loaded(result) => {
                match result {
                    Ok(()) => {
                        if let Some(session) = &mut self.session {
                            session.loaded = true;
                        }
                    }
                    Err(Error::Offline) => self.set_connection(Connection::Offline),
                    Err(error) => self.emit(Message::Failed(text::failed(
                        text::DO_LOAD_STATUS.get(),
                        &why(&error),
                    ))),
                }
                if let Some(session) = &mut self.session
                    && session.stream.is_none()
                {
                    let stream = owner_stream(session.hub.clone());
                    if !session.watch.is_empty() {
                        stream.send(ClientFrame::Watch {
                            tasks: session.watch.clone(),
                        });
                    }
                    session.stream = Some(stream);
                }
            }
        }
    }

    fn streamed(&mut self, event: Option<StreamEvent<OwnerFrame>>) {
        match event {
            Some(StreamEvent::Connected) => {
                self.set_connection(Connection::Live);
                if self.session.as_ref().is_some_and(|s| s.loaded) {
                    self.catch_up();
                } else {
                    self.load();
                }
            }
            Some(StreamEvent::Disconnected(reason)) => {
                eprintln!("hub stream: {reason}");
                self.set_connection(Connection::Offline);
            }
            Some(StreamEvent::Unauthorized) => self.expired(),
            Some(StreamEvent::Frame(frame)) => self.deliver(match frame {
                OwnerFrame::Event(event) => Message::Event(event),
                OwnerFrame::Status(status) => Message::Status(status),
                OwnerFrame::Live(frame) => Message::Live(frame),
                OwnerFrame::SettingsChanged => Message::SettingsChanged,
                OwnerFrame::Delivery(delivery) => Message::Delivery(delivery),
            }),
            None => {
                if let Some(session) = &mut self.session {
                    session.stream = None;
                    self.set_connection(Connection::Offline);
                }
            }
        }
    }
}

/// The next event of the session's stream; never without one.
async fn next_event(session: &mut Option<Session>) -> Option<StreamEvent<OwnerFrame>> {
    match session.as_mut().and_then(|s| s.stream.as_mut()) {
        Some(stream) => stream.recv().await,
        None => future::pending().await,
    }
}

async fn start_login(hub: Hub, email: String) -> Done {
    match hub.login_start(&email).await {
        Ok(delivery) => Done::Message(Message::LoginStarted(match delivery {
            niuma_hub::LoginDelivery::Email => LoginDelivery::Email,
            niuma_hub::LoginDelivery::Cli => LoginDelivery::Cli,
        })),
        Err(Error::Api { code, .. }) if code == "not_owner" => {
            Done::Refused(text::LOGIN_NOT_OWNER.get().to_owned())
        }
        Err(Error::Api { code, .. }) if code == "mail_failed" => {
            Done::Refused(text::LOGIN_MAIL_FAILED.get().to_owned())
        }
        Err(error) => Done::Refused(text::failed(text::DO_SEND_CODE.get(), &why(&error))),
    }
}

async fn verify_login(hub: Hub, email: String, code: String) -> Done {
    match hub.login_verify(&email, &code).await {
        Ok(session) => Done::Session(session),
        // 401 here is the code, not a session.
        Err(Error::Unauthorized) => Done::Refused(text::LOGIN_WRONG_CODE.get().to_owned()),
        Err(Error::Busy { .. }) => Done::Refused(text::LOGIN_LOCKED.get().to_owned()),
        Err(Error::Api { code, .. }) if code == "not_owner" => {
            Done::Refused(text::LOGIN_NOT_OWNER.get().to_owned())
        }
        Err(error) => Done::Refused(text::failed(text::DO_LOGIN.get(), &why(&error))),
    }
}

/// Everything the app shows when it connects: status, projects, settings and
/// the first page of every channel.
async fn load(hub: &Hub, emit: &impl Fn(Message)) -> Result<(), Error> {
    let (status, projects, settings) =
        tokio::try_join!(hub.status(), hub.projects(), hub.settings())?;
    let mut feeds = JoinSet::new();
    let channels = projects
        .iter()
        .filter(|p| !p.archived)
        .map(|p| p.slug.clone());
    for channel in std::iter::once(String::new()).chain(channels) {
        let hub = hub.clone();
        feeds.spawn(async move { hub.feed(None, Some(PAGE), Some(&channel)).await });
    }
    emit(Message::Status(Box::new(status)));
    emit(Message::Projects(projects));
    emit(Message::Settings(Box::new(settings)));
    for events in feeds.join_all().await {
        emit(Message::Feed(events?));
    }
    Ok(())
}

/// The events of every channel back to `since`, a page at a time. What the app
/// holds already it drops by id.
async fn missed(hub: &Hub, since: Timestamp, emit: &impl Fn(Message)) -> Result<(), Error> {
    let mut before: Option<String> = None;
    for _ in 0..CATCH_UP_PAGES {
        let events = hub.feed(before.as_deref(), Some(PAGE), None).await?;
        let Some(oldest) = events.first() else { break };
        let more = events.len() >= PAGE as usize && oldest.ts > since;
        before = Some(oldest.id.clone());
        emit(Message::Feed(events));
        if !more {
            break;
        }
    }
    Ok(())
}

/// Calls the route of `command`; returns the load that shows what it changed.
async fn perform(
    hub: &Hub,
    command: Command,
    emit: &impl Fn(Message),
) -> Result<Option<Command>, Error> {
    match command {
        Command::LoadFeed {
            project,
            before,
            limit,
        } => {
            let events = hub
                .feed(before.as_deref(), Some(limit), project.as_deref())
                .await?;
            emit(Message::Feed(events));
        }
        Command::Send(message) => emit(Message::Event(hub.send_message(&message).await?)),
        Command::Act(op) => emit(Message::Queued {
            host_online: hub.act(&op).await?.host_online,
        }),
        Command::LoadStatus => emit(Message::Status(Box::new(hub.status().await?))),
        Command::LoadTasks(query) => {
            let page = hub
                .tasks(&niuma_hub::TaskQuery {
                    project: query.project.clone(),
                    state: query.state,
                    q: (!query.q.is_empty()).then(|| query.q.clone()),
                    before: query.before.clone(),
                    limit: (query.limit > 0).then_some(query.limit),
                })
                .await?;
            emit(Message::Tasks {
                query,
                tasks: page.tasks,
                next: page.next,
            });
        }
        Command::LoadTask { id } => emit(Message::Task(Box::new(hub.task(&id).await?))),
        Command::LoadSettings => emit(Message::Settings(Box::new(hub.settings().await?))),
        Command::SaveSettings(settings) => {
            hub.put_settings(&settings).await?;
            emit(Message::Settings(settings));
        }
        Command::LoadProjects => emit(Message::Projects(hub.projects().await?)),
        Command::SaveProject(project) => {
            let saved = hub.put_project(&project).await?;
            emit(Message::Project(Box::new(saved)));
        }
        Command::DeleteProject { slug } => {
            hub.delete_project(&slug).await?;
            emit(Message::ProjectDeleted { slug });
        }
        Command::ListFiles { prefix } => {
            let files = hub
                .files(&prefix)
                .await?
                .into_iter()
                .map(|file| FileInfo {
                    path: file.path,
                    size: file.size,
                    updated: file.updated,
                })
                .collect();
            emit(Message::Files { prefix, files });
        }
        Command::ReadFile { path } => {
            let content = hub.read_file(&path).await?;
            emit(Message::File { path, content });
        }
        Command::Look(request) => {
            let seen = match hub.look(&request).await {
                Err(Error::Unauthorized) => return Err(Error::Unauthorized),
                // Said where the answer would show, not in a passing notice.
                seen => seen.map_err(|error| why_unanswered(&error)),
            };
            emit(Message::Looked { request, seen });
        }
        Command::Tell(request) => match hub.command_host(&request).await {
            // How it goes on comes with the status.
            Ok(Commanded::Accepted) => {}
            Ok(Commanded::Busy) => emit(Message::Failed(text::HOST_BUSY.get().to_owned())),
            Err(Error::Unauthorized) => return Err(Error::Unauthorized),
            Err(error) => emit(Message::Failed(text::failed(
                text::DO_COMMAND_HOST.get(),
                &why_unanswered(&error),
            ))),
        },
        Command::LoadRelease => {
            let release = Releases::default().latest().await;
            emit(Message::Release(release.map_err(|error| match error {
                Error::Offline => text::WHY_GITHUB_OFFLINE.get().to_owned(),
                error => why(&error),
            })));
        }
        Command::UploadMedia { name, bytes } => {
            let url = hub.upload_media(content_type(&name), bytes).await?;
            emit(Message::MediaUploaded { name, url });
        }
        Command::LoadMedia { url } => {
            let bytes = hub.media(&url).await?;
            emit(Message::Media { url, bytes });
        }
        Command::LoadSecrets => emit(Message::Secrets(hub.secret_names().await?)),
        Command::SetSecret { name, value } => {
            hub.put_secret(&name, value.as_deref()).await?;
            return Ok(Some(Command::LoadSecrets));
        }
        Command::LoadHooks => {
            let answer = hub.hooks().await?;
            emit(Message::Hooks {
                hooks: answer.hooks,
                github: GithubHook {
                    url: answer.github.url,
                    configured: answer.github.configured,
                },
            });
        }
        Command::CreateHook(hook) => {
            let created = hub.create_hook(&hook).await?;
            emit(Message::HookCreated(Box::new(created)));
            return Ok(Some(Command::LoadHooks));
        }
        Command::SaveHook(hook) => {
            hub.update_hook(&hook).await?;
            return Ok(Some(Command::LoadHooks));
        }
        Command::DeleteHook { id } => {
            hub.delete_hook(&id).await?;
            return Ok(Some(Command::LoadHooks));
        }
        Command::NewGithubSecret => {
            let secret = hub.new_github_secret().await?;
            emit(Message::GithubSecret {
                url: secret.url,
                secret: secret.secret,
            });
            return Ok(Some(Command::LoadHooks));
        }
        Command::LoadDeliveries { before, limit } => {
            let deliveries = hub.deliveries(before.as_deref(), Some(limit)).await?;
            emit(Message::Deliveries { before, deliveries });
        }
        Command::ReplayDelivery { id } => emit(Message::Delivery(hub.replay(&id).await?)),
        Command::JoinHost { host } => {
            let token = hub.join(&host).await?;
            emit(Message::HostJoined { host, token });
        }
        Command::UseHub { .. }
        | Command::StartLogin { .. }
        | Command::VerifyLogin { .. }
        | Command::Logout
        | Command::HostSession { .. }
        | Command::Watch { .. } => unreachable!("handled by the actor"),
    }
    Ok(None)
}

/// What a command does, for the sentence that says it did not work.
fn action(command: &Command) -> &'static str {
    match command {
        Command::UseHub { .. } | Command::StartLogin { .. } => text::DO_SEND_CODE.get(),
        Command::VerifyLogin { .. } => text::DO_LOGIN.get(),
        Command::Logout => text::DO_LOGOUT.get(),
        Command::HostSession { .. } | Command::JoinHost { .. } => text::DO_JOIN.get(),
        Command::LoadFeed { .. } => text::DO_LOAD_FEED.get(),
        Command::Send(_) => text::DO_SEND.get(),
        Command::Act(_) => text::DO_ACT.get(),
        Command::LoadStatus | Command::Watch { .. } => text::DO_LOAD_STATUS.get(),
        Command::LoadTasks(_) => text::DO_LOAD_TASKS.get(),
        Command::LoadTask { .. } => text::DO_LOAD_TASK.get(),
        Command::LoadSettings => text::DO_LOAD_SETTINGS.get(),
        Command::SaveSettings(_) => text::DO_SAVE_SETTINGS.get(),
        Command::LoadProjects => text::DO_LOAD_PROJECTS.get(),
        Command::SaveProject(_) => text::DO_SAVE_PROJECT.get(),
        Command::DeleteProject { .. } => text::DO_DELETE_PROJECT.get(),
        Command::ListFiles { .. } => text::DO_LIST_FILES.get(),
        Command::ReadFile { .. } | Command::Look(_) => text::DO_READ_FILE.get(),
        Command::Tell(_) => text::DO_COMMAND_HOST.get(),
        Command::LoadRelease => text::DO_CHECK_VERSION.get(),
        Command::UploadMedia { .. } => text::DO_UPLOAD.get(),
        Command::LoadMedia { .. } => text::DO_LOAD_MEDIA.get(),
        Command::LoadSecrets => text::DO_LOAD_SECRETS.get(),
        Command::SetSecret { .. } => text::DO_SET_SECRET.get(),
        Command::LoadHooks => text::DO_LOAD_HOOKS.get(),
        Command::CreateHook(_) => text::DO_CREATE_HOOK.get(),
        Command::SaveHook(_) => text::DO_SAVE_HOOK.get(),
        Command::DeleteHook { .. } => text::DO_DELETE_HOOK.get(),
        Command::NewGithubSecret => text::DO_GITHUB_SECRET.get(),
        Command::LoadDeliveries { .. } => text::DO_LOAD_DELIVERIES.get(),
        Command::ReplayDelivery { .. } => text::DO_REPLAY.get(),
    }
}

/// Why a machine did not answer a look or a command.
fn why_unanswered(error: &Error) -> String {
    let code = match error {
        Error::Api { code, .. } => code.as_str(),
        _ => "",
    };
    match code {
        "host_offline" => text::HOST_AWAY.get().to_owned(),
        "host_silent" => text::HOST_SILENT.get().to_owned(),
        // A Worker from before there were looks, or commands.
        "not_found" => text::HUB_TOO_OLD.get().to_owned(),
        _ => why(error),
    }
}

fn why(error: &Error) -> String {
    match error {
        Error::Offline => text::WHY_OFFLINE.get().to_owned(),
        Error::Unauthorized => text::WHY_UNAUTHORIZED.get().to_owned(),
        Error::Busy { retry_after } => text::why_busy(retry_after.map(|after| after.as_secs())),
        // The hub's own words name the cause.
        Error::Conflict { message, .. } | Error::Api { message, .. } => message.clone(),
        Error::Decode(_) => text::WHY_UNREADABLE.get().to_owned(),
    }
}

fn content_type(name: &str) -> &'static str {
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("pdf") => "application/pdf",
        Some("json") => "application/json",
        Some("txt" | "md" | "log") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// The address with a scheme and without a trailing slash. An address typed
/// without one is `https`, except this machine's.
pub fn normalize_url(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    if url.contains("://") {
        url.to_owned()
    } else if url.starts_with("localhost") || url.starts_with("127.") {
        format!("http://{url}")
    } else {
        format!("https://{url}")
    }
}

/// `niumad` next to the app, in `~/.local/bin` or on the `PATH`.
pub fn find_daemon() -> Option<PathBuf> {
    let name = format!("niumad{}", std::env::consts::EXE_SUFFIX);
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.to_owned()));
    let local = std::env::home_dir().map(|home| home.join(".local").join("bin"));
    let path = std::env::var_os("PATH");
    beside
        .into_iter()
        .chain(local)
        .chain(path.iter().flat_map(std::env::split_paths))
        .map(|folder| folder.join(&name))
        .find(|daemon| daemon.is_file())
}

/// The hub's address and a session, as `niumad app-session` prints them on a
/// machine that has joined.
async fn app_session(daemon: &Path) -> Result<(String, String), String> {
    #[derive(Deserialize)]
    struct Granted {
        url: String,
        session: String,
    }
    let mut command = tokio::process::Command::new(daemon);
    command
        .arg("app-session")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    // Without this a console window flashes.
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let output = tokio::time::timeout(DAEMON_TIMEOUT, command.output())
        .await
        .map_err(|elapsed| elapsed.to_string())?
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    let granted: Granted =
        serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    Ok((granted.url, granted.session))
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, Mutex, mpsc as channel},
        thread,
        time::{Duration, Instant},
    };

    use futures_util::{SinkExt as _, StreamExt as _};
    use niuma_core::{EventKind, HubEvent, Settings, Status};
    use serde_json::{Value, json};
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::{TcpListener, TcpStream},
    };
    use tokio_tungstenite::tungstenite;

    use super::*;
    use crate::state::Store;

    const PATIENCE: Duration = Duration::from_secs(10);

    /// What the hub answers: a status, a body and how long it takes.
    type Route = dyn Fn(&str, &str) -> (u16, Value, u64) + Send + Sync;

    /// A hub on a port of its own.
    struct Server {
        url: String,
        /// Every request but the stream's: `METHOD /path?query body`.
        requests: Arc<Mutex<Vec<String>>>,
        /// The open sockets, newest last: what to send, or none to close.
        sockets: channel::Receiver<UnboundedSender<Option<String>>>,
        _runtime: Runtime,
    }

    impl Server {
        fn new(route: impl Fn(&str, &str) -> (u16, Value, u64) + Send + Sync + 'static) -> Self {
            let runtime = Runtime::new().expect("a runtime");
            let listener = runtime
                .block_on(TcpListener::bind("127.0.0.1:0"))
                .expect("a port");
            let url = format!("http://{}", listener.local_addr().expect("bound"));
            let requests = Arc::<Mutex<Vec<String>>>::default();
            let (opened, sockets) = channel::channel();
            let route: Arc<Route> = Arc::new(route);
            let log = Arc::clone(&requests);
            runtime.spawn(async move {
                while let Ok((socket, _)) = listener.accept().await {
                    tokio::spawn(serve(
                        socket,
                        Arc::clone(&route),
                        Arc::clone(&log),
                        opened.clone(),
                    ));
                }
            });
            Self {
                url,
                requests,
                sockets,
                _runtime: runtime,
            }
        }
    }

    async fn serve(
        mut socket: TcpStream,
        route: Arc<Route>,
        log: Arc<Mutex<Vec<String>>>,
        opened: channel::Sender<UnboundedSender<Option<String>>>,
    ) {
        const STREAM: &[u8] = b"GET /api/stream";
        let mut start = [0; STREAM.len()];
        loop {
            match socket.peek(&mut start).await {
                Ok(0) | Err(_) => return,
                Ok(read) if read == start.len() => break,
                Ok(_) => tokio::task::yield_now().await,
            }
        }
        if start == STREAM {
            let (status, _, _) = route("GET", "/api/stream");
            if status == 200 {
                let Ok(mut ws) = tokio_tungstenite::accept_async(socket).await else {
                    return;
                };
                let (send, mut frames) = mpsc::unbounded_channel::<Option<String>>();
                let _ = opened.send(send);
                loop {
                    tokio::select! {
                        frame = frames.recv() => match frame.flatten() {
                            Some(text) => {
                                if ws.send(tungstenite::Message::text(text)).await.is_err() {
                                    return;
                                }
                            }
                            None => {
                                let _ = ws.close(None).await;
                                return;
                            }
                        },
                        message = ws.next() => if !matches!(message, Some(Ok(_))) {
                            return;
                        },
                    }
                }
            }
        }
        let mut request = Vec::new();
        let (head, body) = loop {
            let mut chunk = [0; 4096];
            let Ok(read @ 1..) = socket.read(&mut chunk).await else {
                return;
            };
            request.extend_from_slice(&chunk[..read]);
            let text = String::from_utf8_lossy(&request).into_owned();
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            let length = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= length {
                break (head.to_owned(), body.to_owned());
            }
        };
        let mut words = head.split(' ');
        let (method, path) = (
            words.next().unwrap_or_default(),
            words.next().unwrap_or_default(),
        );
        log.lock()
            .expect("the log")
            .push(format!("{method} {path} {body}"));
        let (status, answer, delay) = route(method, path);
        tokio::time::sleep(Duration::from_millis(delay)).await;
        let answer = answer.to_string();
        let response = format!(
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
            answer.len()
        );
        let _ = socket.write_all(response.as_bytes()).await;
    }

    /// Here rustls has every crypto provider the app's dependencies enable.
    #[test]
    fn a_stream_over_tls_reports_a_failed_handshake() {
        let event = Runtime::new().expect("a runtime").block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
            let url = format!("https://{}", listener.local_addr().expect("bound"));
            tokio::spawn(async move { while listener.accept().await.is_ok() {} });
            let mut stream = owner_stream(Hub::new(&url, None));
            tokio::time::timeout(PATIENCE, stream.recv()).await
        });
        assert!(
            matches!(event, Ok(Some(StreamEvent::Disconnected(_)))),
            "{event:?}"
        );
    }

    fn event(id: &str, second: i64, project: Option<&str>) -> HubEvent {
        HubEvent {
            id: id.to_owned(),
            client_id: None,
            ts: Timestamp::from_second(1_800_000_000 + second).expect("in range"),
            from: "lead".to_owned(),
            kind: EventKind::Notice,
            text: id.to_owned(),
            reference: None,
            project: project.map(str::to_owned),
            thread: false,
            options: Vec::new(),
            recommendation: None,
            attachments: Vec::new(),
            withdrawn: None,
            answered: None,
        }
    }

    fn project() -> Value {
        json!({
            "slug": "tern", "name": "Tern", "goal": "", "color": 0, "repos": [],
            "folders": {}, "member": null, "runtimes": [], "checks": [],
            "webhooks": niuma_core::WebhookPolicy::default(), "rest": null,
            "max_parallel": null, "order": 1, "archived": false,
            "created": "2026-01-01T00:00:00Z",
        })
    }

    /// The routes a connecting app reads. `all` is the feed of every channel.
    fn hub(all: Arc<Mutex<Vec<HubEvent>>>, method: &str, path: &str) -> (u16, Value, u64) {
        let answer = match (method, path.split('?').next().unwrap_or_default()) {
            ("GET", "/api/status") => json!(Status::default()),
            ("GET", "/api/projects") => json!({ "projects": [project()] }),
            ("GET", "/api/settings") => json!(Settings::default()),
            ("GET", "/api/feed") => {
                let channel = path
                    .split_once("project=")
                    .map(|(_, rest)| rest.split('&').next().unwrap_or_default().to_owned());
                let events: Vec<HubEvent> = all
                    .lock()
                    .expect("the feed")
                    .iter()
                    .filter(|e| {
                        channel
                            .as_deref()
                            .is_none_or(|c| e.project.as_deref().unwrap_or("") == c)
                    })
                    .cloned()
                    .collect();
                json!({ "events": events })
            }
            _ => json!({}),
        };
        (200, answer, 0)
    }

    /// The app's side: a `Remote` with a saved session, and what it was told.
    struct App {
        remote: Remote,
        store: Store,
        /// Every message so far, in short.
        told: Vec<String>,
        file: PathBuf,
    }

    impl App {
        fn open(name: &str, server: &Server) -> Self {
            let file = std::env::temp_dir()
                .join(format!("niuma-app-{}-{name}", std::process::id()))
                .join("app.json");
            Saved {
                url: Some(server.url.clone()),
                session: Some("session".to_owned()),
                signed_out: false,
            }
            .save(&file)
            .expect("saved");
            let remote = Remote::new(Config {
                url: None,
                file: Some(file.clone()),
                daemon: None,
            })
            .expect("a runtime");
            Self {
                remote,
                store: Store::default(),
                told: Vec::new(),
                file,
            }
        }

        fn take(&mut self) {
            for message in self.remote.poll(0.0) {
                self.told.push(match &message {
                    Message::Connection(c) => format!("{c:?}"),
                    Message::Settings(s) => format!("settings {}", s.owner.name),
                    Message::SignedOut => "signed out".to_owned(),
                    Message::Failed(words) => words.clone(),
                    Message::LoginStarted(delivery) => format!("code by {delivery:?}"),
                    _ => String::new(),
                });
                self.store.apply(message);
            }
        }

        fn wait(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
            let until = Instant::now() + PATIENCE;
            loop {
                self.take();
                if done(self) {
                    return;
                }
                assert!(Instant::now() < until, "no {what}: {:?}", self.told);
                thread::sleep(Duration::from_millis(5));
            }
        }

        fn ids(&self, channel: &str) -> Vec<&str> {
            self.store
                .feeds
                .get(channel)
                .map(|feed| feed.iter().map(|e| e.id.as_str()).collect())
                .unwrap_or_default()
        }
    }

    impl Drop for App {
        fn drop(&mut self) {
            if let Some(folder) = self.file.parent() {
                let _ = std::fs::remove_dir_all(folder);
            }
        }
    }

    #[test]
    fn connecting_loads_every_channel_and_then_follows_the_stream() {
        let feed = Arc::new(Mutex::new(vec![
            event("general", 1, None),
            event("in-tern", 2, Some("tern")),
        ]));
        let server = Server::new(move |method, path| hub(Arc::clone(&feed), method, path));
        let mut app = App::open("start", &server);
        let socket = server.sockets.recv_timeout(PATIENCE).expect("a stream");
        app.wait("first load", |app| {
            app.store.connection == Connection::Live
                && app.ids("") == ["general"]
                && app.ids("tern") == ["in-tern"]
        });
        assert_eq!(app.store.projects[0].name, "Tern");
        assert!(app.store.loaded(crate::state::Changes::SETTINGS));

        let frame = json!({ "type": "event", "data": event("new", 3, None) });
        socket.send(Some(frame.to_string())).expect("open");
        app.wait("the new event", |app| app.ids("") == ["general", "new"]);
    }

    #[test]
    fn a_reconnect_brings_what_was_missed_once() {
        let feed = Arc::new(Mutex::new(vec![event("before", 1, None)]));
        let served = Arc::clone(&feed);
        let server = Server::new(move |method, path| hub(Arc::clone(&served), method, path));
        let mut app = App::open("reconnect", &server);
        let socket = server.sockets.recv_timeout(PATIENCE).expect("a stream");
        app.wait("first load", |app| {
            app.store.connection == Connection::Live && app.ids("") == ["before"]
        });

        socket.send(None).expect("open");
        app.wait("offline", |app| app.store.connection == Connection::Offline);
        // The stream waits before it connects again: what is posted now is
        // missed by it.
        feed.lock()
            .expect("the feed")
            .push(event("missed", 2, None));
        let _socket = server
            .sockets
            .recv_timeout(PATIENCE)
            .expect("a second stream");
        app.wait("the missed event", |app| {
            app.store.connection == Connection::Live && app.ids("") == ["before", "missed"]
        });
    }

    #[test]
    fn a_second_save_does_not_overtake_the_first() {
        let slow = Arc::new(Mutex::new(true));
        let server = Server::new(move |method, path| {
            let (status, body, _) = hub(Arc::default(), method, path);
            // Only the first save is slow.
            let delay = if method == "PUT" && std::mem::take(&mut *slow.lock().expect("a flag")) {
                300
            } else {
                0
            };
            (status, body, delay)
        });
        let mut app = App::open("saves", &server);
        app.wait("first load", |app| app.store.connection == Connection::Live);
        for name in ["first", "second"] {
            let mut settings = Settings::default();
            settings.owner.name = name.to_owned();
            app.remote.send(Command::SaveSettings(Box::new(settings)));
        }
        app.wait("both answers", |app| {
            app.told.iter().any(|t| t == "settings second")
                && app.told.iter().any(|t| t == "settings first")
        });
        assert_eq!(app.store.settings.owner.name, "second");
        let saved: Vec<String> = server
            .requests
            .lock()
            .expect("the log")
            .iter()
            .filter(|r| r.starts_with("PUT /api/settings"))
            .cloned()
            .collect();
        assert_eq!(saved.len(), 2);
        assert!(saved[0].contains("\"first\""), "{saved:?}");
    }

    #[test]
    fn a_late_answer_of_the_last_hub_is_not_taken_for_the_new_one() {
        let login = |delivery: &'static str, delay| {
            Server::new(move |_, path| {
                if path == "/api/auth/start" {
                    (200, json!({ "delivery": delivery }), delay)
                } else {
                    (401, json!({ "error": "unauthorized" }), 0)
                }
            })
        };
        let (last, new) = (login("email", 300), login("cli", 0));
        let mut app = App::open("late", &last);
        app.wait("the sign out", |app| {
            app.store.connection == Connection::SignedOut
        });
        let start = || Command::StartLogin {
            email: "a@b.co".to_owned(),
        };
        app.remote.send(start());
        app.wait("the first request", |_| {
            let requests = last.requests.lock().expect("the log");
            requests.iter().any(|r| r.contains("/api/auth/start"))
        });
        app.remote.send(Command::UseHub {
            url: new.url.clone(),
        });
        app.remote.send(start());
        app.wait("the new hub's answer", |app| app.store.login.is_some());
        thread::sleep(Duration::from_millis(400));
        app.take();
        let codes: Vec<&String> = app
            .told
            .iter()
            .filter(|t| t.starts_with("code by"))
            .collect();
        assert_eq!(codes, ["code by Cli"]);
    }

    #[test]
    fn an_expired_session_signs_out_once_and_is_forgotten() {
        let server = Server::new(|_, _| (401, json!({ "error": "unauthorized" }), 0));
        let mut app = App::open("expired", &server);
        app.wait("the sign out", |app| {
            app.store.connection == Connection::SignedOut
        });
        app.remote.send(Command::LoadStatus);
        thread::sleep(Duration::from_millis(200));
        app.take();
        let signed_out = app.told.iter().filter(|t| *t == "signed out").count();
        assert_eq!(signed_out, 1, "{:?}", app.told);
        assert!(app.told.iter().any(|t| t == text::SESSION_EXPIRED.get()));
        assert_eq!(Saved::load(&app.file).expect("kept").session, None);
    }
}
