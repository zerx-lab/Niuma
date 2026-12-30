//! What a caller sees of a runtime, the same for both protocol versions: the
//! process it runs in, its sessions and turns, and the state its updates are
//! merged into. `v1` and `v2` translate the wire into it.

use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    ffi::OsString,
    fmt,
    future::Future,
    path::PathBuf,
    pin::Pin,
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    task::{Context, Poll},
    time::Duration,
};

use agent_client_protocol as acp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt as _, BufReader},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot, watch},
    time::timeout,
};
use tokio_util::{
    compat::{Compat, TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _},
    sync::CancellationToken,
};

use crate::{catalog::Launch, v1, v2};

const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a cancelled turn may take to settle before it is given up.
const CANCEL_GRACE: Duration = Duration::from_secs(10);
/// How long a runtime may take to exit once its stdin is closed.
const EXIT_GRACE: Duration = Duration::from_secs(3);
/// How long output still in the pipes may take to arrive after an exit.
const SETTLE: Duration = Duration::from_secs(1);
const STDERR_LINES: usize = 40;
/// How much of a terminal's output is kept, from its end.
const TERMINAL_BYTES: usize = 64 * 1024;

/// Which protocol version to speak.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Protocol {
    /// Offer v2; a runtime that answers v1 or does not initialize is started
    /// again with v1.
    #[default]
    Auto,
    V1,
    V2,
}

/// How to start a runtime.
#[derive(Debug)]
pub struct StartOptions {
    pub launch: Launch,
    pub cwd: PathBuf,
    pub protocol: Protocol,
    /// A folder put in front of `PATH`.
    pub path_prefix: Option<PathBuf>,
    /// Added on top of the launch's environment.
    pub env: Vec<(String, String)>,
    /// Where the runtime's permission requests go. With the receiver dropped
    /// every request is answered `cancelled`.
    pub permissions: mpsc::Sender<PermissionRequest>,
}

/// What a runtime said about itself when it initialized.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentInfo {
    pub name: String,
    pub version: String,
    /// The negotiated protocol version, 1 or 2.
    pub protocol: u16,
    pub auth_methods: Vec<AuthMethod>,
    pub can_resume: bool,
    pub can_load: bool,
    pub mcp_http: bool,
    pub images: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

/// An MCP server the runtime is to connect a session to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpServer {
    Stdio {
        name: String,
        command: PathBuf,
        args: Vec<String>,
        env: Vec<(String, String)>,
    },
    Http {
        name: String,
        url: String,
        headers: Vec<(String, String)>,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionOptions {
    pub cwd: PathBuf,
    pub mcp_servers: Vec<McpServer>,
    /// Sent as `_meta`.
    pub meta: Option<Value>,
}

/// Something of a session the owner can pick: a config option, a mode or a
/// model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    /// `mode`, `model`, `thought_level`, …
    pub category: Option<String>,
    pub current: String,
    pub values: Vec<ConfigValue>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigValue {
    pub value: String,
    pub name: String,
}

/// One part of a prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptBlock {
    Text(String),
    /// `data` is base64.
    Image {
        mime: String,
        data: String,
    },
    ResourceLink {
        name: String,
        uri: String,
    },
}

/// The text of a message or a thought: more of it, or all of it anew.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Text {
    Delta(String),
    Replace(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    #[default]
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolStatus {
    #[default]
    Pending,
    Running,
    Done,
    Failed,
    Cancelled,
}

/// A file a tool call touches.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Location {
    pub path: PathBuf,
    #[serde(default)]
    pub line: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanPriority {
    High,
    Medium,
    Low,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanItem {
    pub content: String,
    pub priority: PlanPriority,
    pub status: PlanStatus,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cost {
    pub amount: f64,
    pub currency: String,
}

/// Something that happened in a session.
#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    Message {
        id: String,
        text: Text,
    },
    Thought {
        id: String,
        text: Text,
    },
    /// A tool call as it is now, with every patch so far merged in.
    Tool {
        id: String,
        title: String,
        kind: ToolKind,
        status: ToolStatus,
        /// Its text, diffs and terminal output.
        output: String,
        locations: Vec<Location>,
        raw_input: Option<Value>,
    },
    /// The whole plan.
    Plan(Vec<PlanItem>),
    Usage {
        /// Tokens in the context.
        used: u64,
        /// The context window's size.
        size: u64,
        /// What the session has cost so far.
        cost: Option<Cost>,
    },
    Options(Vec<ConfigOption>),
    Notice(String),
    Title(String),
    /// Anything else the runtime reported.
    Other,
}

/// Why a turn ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurns,
    Refusal,
    Cancelled,
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot start {}: {source}", .program.display())]
    Spawn {
        program: PathBuf,
        source: std::io::Error,
    },
    #[error("the runtime did not initialize: {message}{}", trailer(.stderr))]
    Initialize {
        message: String,
        stderr: Vec<String>,
    },
    #[error("the runtime requires authentication")]
    AuthRequired { methods: Vec<AuthMethod> },
    #[error("the runtime cannot resume sessions")]
    CannotResume,
    #[error("the runtime does not know the session")]
    SessionNotFound,
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("the runtime closed{}{}", exit(.status), trailer(.stderr))]
    Closed {
        status: Option<ExitStatus>,
        stderr: Vec<String>,
    },
}

fn exit(status: &Option<ExitStatus>) -> String {
    status.map_or_else(String::new, |status| format!(" ({status})"))
}

fn trailer(stderr: &[String]) -> String {
    if stderr.is_empty() {
        String::new()
    } else {
        format!(": {}", stderr.join("\n"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionOption {
    pub id: String,
    pub name: String,
    pub kind: PermissionKind,
}

/// What a runtime asks to do.
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionTool {
    pub title: String,
    pub kind: ToolKind,
    pub raw_input: Option<Value>,
    /// The command line it would run, as far as it can be told.
    pub command: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionOutcome {
    /// The id of the chosen option.
    Selected(String),
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Allow,
    Reject,
}

/// A permission the runtime waits for. Dropping `reply` answers `cancelled`;
/// `reply` closes when the runtime no longer waits.
#[derive(Debug)]
pub struct PermissionRequest {
    pub session: String,
    pub tool: PermissionTool,
    pub options: Vec<PermissionOption>,
    pub reply: oneshot::Sender<PermissionOutcome>,
}

impl PermissionRequest {
    /// Picks the option for this time, else the one for always, else answers
    /// `cancelled`.
    pub fn answer(self, answer: Answer) {
        let (once, always) = match answer {
            Answer::Allow => (PermissionKind::AllowOnce, PermissionKind::AllowAlways),
            Answer::Reject => (PermissionKind::RejectOnce, PermissionKind::RejectAlways),
        };
        let pick = |kind| self.options.iter().find(|option| option.kind == kind);
        let outcome = pick(once)
            .or_else(|| pick(always))
            .map_or(PermissionOutcome::Cancelled, |option| {
                PermissionOutcome::Selected(option.id.clone())
            });
        // The runtime may have stopped waiting; there is nobody to tell then.
        let _ = self.reply.send(outcome);
    }
}

/// A running runtime. Dropping it closes the runtime's stdin and, three
/// seconds later, kills its process group.
pub struct Agent {
    link: Arc<Link>,
}

impl Agent {
    pub async fn start(options: StartOptions) -> Result<Self, Error> {
        let link = match options.protocol {
            Protocol::V1 => Link::open(&options, Wire::V1).await?,
            Protocol::V2 => Link::open(&options, Wire::V2).await?,
            Protocol::Auto => match Link::open(&options, Wire::V2).await {
                Ok(link) => link,
                Err(error @ Error::Spawn { .. }) => return Err(error),
                Err(error) => {
                    tracing::debug!(%error, "no protocol v2; starting again with v1");
                    Link::open(&options, Wire::V1).await?
                }
            },
        };
        Ok(Self {
            link: Arc::new(link),
        })
    }

    pub fn info(&self) -> &AgentInfo {
        &self.link.info
    }

    pub async fn new_session(&self, options: SessionOptions) -> Result<Session, Error> {
        let params = session_params(self.link.wire, &options);
        let response = self.link.send("session/new", params).await?;
        let id = response["sessionId"]
            .as_str()
            .ok_or_else(|| Error::Protocol("session/new answered without a sessionId".into()))?
            .to_owned();
        let choices = session_choices(&response, self.link.models.as_ref());
        self.link
            .shared
            .session(&id, |state| state.adopt_choices(choices));
        Ok(Session {
            id,
            link: self.link.clone(),
            replay: Vec::new(),
        })
    }

    /// Takes up an earlier session. With `replay` the runtime is asked to
    /// report the conversation again, which [`Session::take_replay`] returns.
    pub async fn resume_session(
        &self,
        id: &str,
        options: SessionOptions,
        replay: bool,
    ) -> Result<Session, Error> {
        let info = &self.link.info;
        let method = match self.link.wire {
            Wire::V1 if replay && info.can_load => "session/load",
            _ if info.can_resume => "session/resume",
            Wire::V1 if info.can_load => "session/load",
            _ => return Err(Error::CannotResume),
        };
        let mut params = session_params(self.link.wire, &options);
        params["sessionId"] = id.into();
        if replay && self.link.wire == Wire::V2 {
            params["replayFrom"] = json!({ "type": "start" });
        }
        self.link.shared.session(id, |state| {
            state.replay = Some(Vec::new());
            state.chunks.open = None;
        });
        let response = self.link.send(method, params).await;
        let updates = self
            .link
            .shared
            .session(id, |state| state.replay.take())
            .unwrap_or_default();
        let response = response.map_err(|error| match error {
            Error::Protocol(message) if names_a_missing_session(&message) => Error::SessionNotFound,
            error => error,
        })?;
        let choices = session_choices(&response, self.link.models.as_ref());
        self.link
            .shared
            .session(id, |state| state.adopt_choices(choices));
        Ok(Session {
            id: id.to_owned(),
            link: self.link.clone(),
            replay: if replay { updates } else { Vec::new() },
        })
    }

    /// Closes the runtime's stdin and waits until its process group is gone.
    pub async fn shutdown(self) {
        self.link.process.stop.cancel();
        self.link.process.gone().await;
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.link.process.stop.cancel();
    }
}

impl fmt::Debug for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Agent")
            .field("info", &self.link.info)
            .finish_non_exhaustive()
    }
}

fn names_a_missing_session(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("session") && message.contains("not found")
}

/// One conversation with a runtime.
pub struct Session {
    id: String,
    link: Arc<Link>,
    replay: Vec<Update>,
}

impl Session {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn options(&self) -> Vec<ConfigOption> {
        self.link.shared.session(&self.id, |state| state.options())
    }

    /// The conversation so far, as replayed by a resume that asked for it.
    /// None of it happened now; it is returned once.
    pub fn take_replay(&mut self) -> Vec<Update> {
        std::mem::take(&mut self.replay)
    }

    pub async fn set_option(&self, id: &str, value: &str) -> Result<(), Error> {
        let setter = self
            .link
            .shared
            .session(&self.id, |state| {
                state
                    .choices
                    .iter()
                    .find(|choice| choice.option.id == id)
                    .map(|choice| choice.setter)
            })
            .ok_or_else(|| Error::Protocol(format!("the session has no option `{id}`")))?;
        let session = &self.id;
        let (method, params) = match setter {
            Setter::Select => {
                let mut params = json!({ "sessionId": session, "configId": id, "value": value });
                if self.link.wire == Wire::V2 {
                    params["type"] = "id".into();
                }
                ("session/set_config_option", params)
            }
            Setter::Toggle => (
                "session/set_config_option",
                json!({
                    "sessionId": session,
                    "configId": id,
                    "type": "boolean",
                    "value": value == "true",
                }),
            ),
            Setter::Mode => (
                "session/set_mode",
                json!({ "sessionId": session, "modeId": value }),
            ),
            Setter::Model => (
                "session/set_model",
                json!({ "sessionId": session, "modelId": value }),
            ),
        };
        let response = self.link.send(method, params).await?;
        self.link.shared.session(&self.id, |state| {
            if response["configOptions"].is_array() {
                state.set_config(config_choices(&response["configOptions"]));
            } else if let Some(choice) = state.choices.iter_mut().find(|c| c.option.id == id) {
                value.clone_into(&mut choice.option.current);
            }
        });
        Ok(())
    }

    /// Sends a prompt. The turn's updates arrive on `updates`, and the
    /// returned [`Turn`] resolves after the last of them was sent, so
    /// `updates` has to be drained while waiting for it. A session runs one
    /// turn at a time.
    pub fn prompt(&self, blocks: Vec<PromptBlock>, updates: mpsc::Sender<Update>) -> Turn {
        let (done, outcome) = oneshot::channel();
        let (events, queue) = mpsc::unbounded_channel();
        tokio::spawn(pump(queue, updates, done));
        let Some(number) = self
            .link
            .shared
            .session(&self.id, |state| state.begin_turn(events.clone()))
        else {
            let busy = Error::Protocol("a turn is already running".into());
            let _ = events.send(TurnEvent::End(Err(busy)));
            return Turn(outcome);
        };
        let blocks: Vec<Value> = blocks.into_iter().map(PromptBlock::into_json).collect();
        // Sent before returning, so that a `cancel` cannot overtake it.
        let answer = self.link.send(
            "session/prompt",
            json!({ "sessionId": self.id, "prompt": blocks }),
        );
        let (shared, id, wire) = (self.link.shared.clone(), self.id.clone(), self.link.wire);
        tokio::spawn(async move {
            let answer = answer.await;
            shared.session(&id, |state| {
                if state.turn.as_ref().is_none_or(|turn| turn.number != number) {
                    return;
                }
                match wire {
                    Wire::V1 => v1::prompted(state, answer),
                    Wire::V2 => v2::prompted(state, answer),
                }
            });
        });
        Turn(outcome)
    }

    /// Cancels the running turn and waits up to ten seconds for it to settle;
    /// a turn that does not is ended as cancelled.
    pub async fn cancel(&self) -> Result<(), Error> {
        let turn = self
            .link
            .shared
            .session(&self.id, |state| state.cancel_turn());
        let sent = self
            .link
            .notify("session/cancel", json!({ "sessionId": self.id }));
        let Some((done, interrupt)) = turn else {
            return sent;
        };
        // Only now, so the runtime learns of the cancel before its pending
        // permissions are answered and does not carry on with the turn.
        interrupt.cancel();
        sent?;
        if timeout(CANCEL_GRACE, done.cancelled()).await.is_err() {
            self.link.shared.session(&self.id, |state| {
                // Still unsettled, so the running turn is still the cancelled one.
                if !done.is_cancelled() {
                    state.end_turn(Ok(StopReason::Cancelled));
                }
            });
        }
        Ok(())
    }

    /// Cancels what runs and tells the runtime to drop the session.
    pub async fn close(self) -> Result<(), Error> {
        if self
            .link
            .shared
            .session(&self.id, |state| state.turn.is_some())
        {
            self.cancel().await?;
        }
        let closed = if self.link.closes {
            self.link
                .send("session/close", json!({ "sessionId": self.id }))
                .await
                .map(drop)
        } else {
            Ok(())
        };
        self.link.shared.forget(&self.id);
        closed
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// The end of a prompt's turn.
#[derive(Debug)]
pub struct Turn(oneshot::Receiver<Result<StopReason, Error>>);

impl Future for Turn {
    type Output = Result<StopReason, Error>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx).map(|outcome| {
            outcome.unwrap_or_else(|_| Err(Error::Protocol("the turn was dropped".into())))
        })
    }
}

pub(crate) enum TurnEvent {
    Update(Update),
    End(Result<StopReason, Error>),
}

/// Hands a turn's updates to the caller at the caller's pace, then its end.
async fn pump(
    mut queue: mpsc::UnboundedReceiver<TurnEvent>,
    updates: mpsc::Sender<Update>,
    done: oneshot::Sender<Result<StopReason, Error>>,
) {
    let mut updates = Some(updates);
    while let Some(event) = queue.recv().await {
        match event {
            TurnEvent::Update(update) => {
                if let Some(sender) = &updates
                    && sender.send(update).await.is_err()
                {
                    updates = None;
                }
            }
            TurnEvent::End(result) => {
                // Closed before the turn resolves: the caller has it all.
                drop(updates);
                let _ = done.send(result);
                return;
            }
        }
    }
}

impl PromptBlock {
    fn into_json(self) -> Value {
        match self {
            Self::Text(text) => json!({ "type": "text", "text": text }),
            Self::Image { mime, data } => {
                json!({ "type": "image", "mimeType": mime, "data": data })
            }
            Self::ResourceLink { name, uri } => {
                json!({ "type": "resource_link", "name": name, "uri": uri })
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wire {
    V1,
    V2,
}

fn session_params(wire: Wire, options: &SessionOptions) -> Value {
    let pairs = |pairs: &[(String, String)]| -> Vec<Value> {
        pairs
            .iter()
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect()
    };
    let servers: Vec<Value> = options
        .mcp_servers
        .iter()
        .map(|server| match server {
            McpServer::Stdio {
                name,
                command,
                args,
                env,
            } => {
                let mut server = json!({
                    "name": name,
                    "command": command.to_string_lossy(),
                    "args": args,
                    "env": pairs(env),
                });
                // v1 tells stdio apart by the missing tag.
                if wire == Wire::V2 {
                    server["type"] = "stdio".into();
                }
                server
            }
            McpServer::Http { name, url, headers } => {
                json!({ "type": "http", "name": name, "url": url, "headers": pairs(headers) })
            }
        })
        .collect();
    let mut params = json!({ "cwd": options.cwd.to_string_lossy(), "mcpServers": servers });
    if let Some(meta) = &options.meta {
        params["_meta"] = meta.clone();
    }
    params
}

/// The connection to one runtime process.
struct Link {
    cx: Cx,
    shared: Arc<Shared>,
    process: Arc<Process>,
    wire: Wire,
    info: AgentInfo,
    /// Whether `session/close` is offered.
    closes: bool,
    /// A model list announced at initialize, for sessions that name none.
    models: Option<Value>,
}

pub(crate) type Cx = acp::ConnectionTo<acp::Agent>;
pub(crate) type Transport = acp::ByteStreams<Compat<ChildStdin>, Compat<ChildStdout>>;

/// What a version's `initialize` answer says.
pub(crate) struct Handshake {
    pub(crate) info: AgentInfo,
    pub(crate) closes: bool,
    pub(crate) models: Option<Value>,
}

impl Link {
    async fn open(options: &StartOptions, wire: Wire) -> Result<Self, Error> {
        let (process, stdin, stdout) = Process::spawn(options)?;
        // Also covers a caller that gives up on `start` half way.
        let guard = process.stop.clone().drop_guard();
        let shared = Arc::new(Shared::new(options.permissions.clone()));
        let (ready, connected) = oneshot::channel();
        let transport = acp::ByteStreams::new(stdin.compat_write(), stdout.compat());
        tokio::spawn(drive(
            wire,
            transport,
            shared.clone(),
            process.clone(),
            ready,
        ));
        match Self::initialize(wire, connected, shared, process.clone()).await {
            Ok(link) => {
                guard.disarm();
                Ok(link)
            }
            Err(error) => {
                drop(guard);
                // Two processes of one runtime may fight over its files.
                process.gone().await;
                Err(error)
            }
        }
    }

    async fn initialize(
        wire: Wire,
        connected: oneshot::Receiver<Cx>,
        shared: Arc<Shared>,
        process: Arc<Process>,
    ) -> Result<Self, Error> {
        let failed = |message: String, stderr| Error::Initialize { message, stderr };
        let Ok(cx) = connected.await else {
            return Err(failed("the connection did not open".into(), process.tail()));
        };
        let mut link = Self {
            cx,
            shared,
            process,
            wire,
            info: AgentInfo::default(),
            closes: false,
            models: None,
        };
        let (version, params) = match wire {
            Wire::V1 => (1, v1::initialize_params()),
            Wire::V2 => (2, v2::initialize_params()),
        };
        let response = match timeout(INITIALIZE_TIMEOUT, link.send("initialize", params)).await {
            Ok(Ok(response)) => response,
            Ok(Err(error @ Error::AuthRequired { .. })) => return Err(error),
            Ok(Err(Error::Closed { status, stderr })) => {
                return Err(failed(format!("it exited{}", exit(&status)), stderr));
            }
            Ok(Err(error)) => return Err(failed(error.to_string(), link.process.tail())),
            Err(_) => {
                let message = format!("no answer within {} s", INITIALIZE_TIMEOUT.as_secs());
                return Err(failed(message, link.process.tail()));
            }
        };
        if response["protocolVersion"].as_u64() != Some(version) {
            let message = format!(
                "asked for protocol version {version}, got {}",
                response["protocolVersion"]
            );
            return Err(failed(message, link.process.tail()));
        }
        let handshake = match wire {
            Wire::V1 => v1::handshake(&response),
            Wire::V2 => v2::handshake(&response),
        };
        // Set once, here: the cell is new.
        let _ = link.shared.auth.set(handshake.info.auth_methods.clone());
        link.info = handshake.info;
        link.closes = handshake.closes;
        link.models = handshake.models;
        Ok(link)
    }

    /// Sends a request now; the future waits for its answer.
    fn send(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value, Error>> + Send + use<> {
        let sent =
            acp::UntypedMessage::new(method, params).map(|message| self.cx.send_request(message));
        let shared = self.shared.clone();
        let process = self.process.clone();
        async move {
            let sent = sent.map_err(|error| Error::Protocol(error.to_string()))?;
            let answer = tokio::select! {
                biased;
                answer = sent.block_task() => answer,
                () = shared.dead.cancelled() => return Err(process.closed().await),
            };
            match answer {
                Ok(value) => Ok(value),
                Err(error)
                    if acp::is_connection_terminated(&error)
                        || acp::is_incoming_transport_closed(&error)
                        || shared.dead.is_cancelled()
                        || (process.has_exited() && i32::from(error.code) == -32603) =>
                {
                    Err(process.closed().await)
                }
                Err(error) => Err(shared.refused(
                    i32::from(error.code).into(),
                    &error.message,
                    error.data.as_ref(),
                )),
            }
        }
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), Error> {
        acp::UntypedMessage::new(method, params)
            .and_then(|message| self.cx.send_notification(message))
            .map_err(|error| Error::Protocol(error.to_string()))
    }
}

/// Serves the connection until it ends, then ends what was still running.
async fn drive(
    wire: Wire,
    transport: Transport,
    shared: Arc<Shared>,
    process: Arc<Process>,
    ready: oneshot::Sender<Cx>,
) {
    let served = match wire {
        Wire::V1 => v1::serve(transport, shared.clone(), process.clone(), ready).await,
        Wire::V2 => v2::serve(transport, shared.clone(), process.clone(), ready).await,
    };
    if let Err(error) = served {
        tracing::debug!(%error, "the connection to the runtime failed");
    }
    shared.dead.cancel();
    process.stop.cancel();
    if shared.has_turns() {
        let (status, stderr) = process.ending().await;
        shared.end_turns(status, &stderr);
    }
}

/// The body of a connection: publishes it and keeps it open.
pub(crate) async fn hold(cx: Cx, process: &Process, ready: oneshot::Sender<Cx>) {
    if ready.send(cx.clone()).is_err() {
        return;
    }
    // Something the runtime left behind may hold its stdout open.
    let lingering = async {
        process.exited().await;
        tokio::time::sleep(SETTLE).await;
    };
    tokio::select! {
        () = cx.incoming_closed() => {}
        () = process.stop.cancelled() => {}
        () = lingering => {}
    }
}

/// The runtime's process, watched by a task of its own.
pub(crate) struct Process {
    stderr: Arc<Mutex<VecDeque<String>>>,
    stderr_read: CancellationToken,
    /// `Some` once the process was reaped.
    exit: watch::Receiver<Option<Option<ExitStatus>>>,
    /// Cancelled to end the process.
    stop: CancellationToken,
}

impl Process {
    fn spawn(options: &StartOptions) -> Result<(Arc<Self>, ChildStdin, ChildStdout), Error> {
        let launch = &options.launch;
        let failed = |source| Error::Spawn {
            program: launch.program.clone(),
            source,
        };
        let mut command = Command::new(&launch.program);
        command
            .args(&launch.args)
            .current_dir(&options.cwd)
            .envs(launch.env.iter().map(|(key, value)| (key, value)))
            .envs(options.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(prefix) = &options.path_prefix {
            let path = options
                .env
                .iter()
                .rev()
                .chain(launch.env.iter().rev())
                .find(|(key, _)| key == "PATH")
                .map(|(_, value)| OsString::from(value))
                .or_else(|| std::env::var_os("PATH"))
                .unwrap_or_default();
            let folders = std::iter::once(prefix.clone()).chain(std::env::split_paths(&path));
            let path = std::env::join_paths(folders)
                .map_err(|error| failed(std::io::Error::other(error)))?;
            command.env("PATH", path);
        }
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().map_err(failed)?;
        let group = Group(child.id());
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(failed(std::io::Error::other("a pipe is missing")));
        };
        let (reaped, exit) = watch::channel(None);
        let process = Arc::new(Self {
            stderr: Arc::default(),
            stderr_read: CancellationToken::new(),
            exit,
            stop: CancellationToken::new(),
        });
        tokio::spawn(keep_stderr(
            stderr,
            process.stderr.clone(),
            process.stderr_read.clone(),
        ));
        tokio::spawn(supervise(child, group, process.stop.clone(), reaped));
        Ok((process, stdin, stdout))
    }

    async fn exited(&self) -> Option<ExitStatus> {
        let mut exit = self.exit.clone();
        match exit.wait_for(Option::is_some).await {
            Ok(status) => (*status).flatten(),
            Err(_) => None,
        }
    }

    fn has_exited(&self) -> bool {
        self.exit.borrow().is_some()
    }

    /// Waits for a process that was told to stop.
    async fn gone(&self) {
        // The supervisor kills it after the grace, so this ends.
        let _ = timeout(EXIT_GRACE + SETTLE, self.exited()).await;
    }

    fn tail(&self) -> Vec<String> {
        lock(&self.stderr).iter().cloned().collect()
    }

    /// How the process ended and what it last wrote to stderr.
    async fn ending(&self) -> (Option<ExitStatus>, Vec<String>) {
        let status = timeout(SETTLE, self.exited()).await.ok().flatten();
        let _ = timeout(SETTLE, self.stderr_read.cancelled()).await;
        (status, self.tail())
    }

    async fn closed(&self) -> Error {
        let (status, stderr) = self.ending().await;
        Error::Closed { status, stderr }
    }
}

async fn keep_stderr(
    stderr: ChildStderr,
    kept: Arc<Mutex<VecDeque<String>>>,
    read: CancellationToken,
) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    while reader
        .read_until(b'\n', &mut line)
        .await
        .is_ok_and(|read| read > 0)
    {
        let text = String::from_utf8_lossy(&line).trim_end().to_owned();
        tracing::debug!(target: "niuma_acp::stderr", "{text}");
        let mut kept = lock(&kept);
        if kept.len() == STDERR_LINES {
            kept.pop_front();
        }
        kept.push_back(text);
        line.clear();
    }
    read.cancel();
}

/// The process group a runtime leads; killed when dropped.
struct Group(Option<u32>);

impl Group {
    fn kill(&mut self) {
        let Some(leader) = self.0.take() else {
            return;
        };
        #[cfg(unix)]
        if let Ok(group) = libc::pid_t::try_from(leader) {
            // SAFETY: `killpg` only sends a signal. A group that is already
            // gone makes it fail, which is what was wanted.
            unsafe {
                libc::killpg(group, libc::SIGKILL);
            }
        }
        #[cfg(not(unix))]
        let _ = leader;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

async fn supervise(
    mut child: Child,
    mut group: Group,
    stop: CancellationToken,
    reaped: watch::Sender<Option<Option<ExitStatus>>>,
) {
    let status = tokio::select! {
        status = child.wait() => status.ok(),
        () = stop.cancelled() => match timeout(EXIT_GRACE, child.wait()).await {
            Ok(status) => status.ok(),
            Err(_) => {
                group.kill();
                // Where there are no groups, at least the runtime itself.
                let _ = child.start_kill();
                child.wait().await.ok()
            }
        },
    };
    // Whatever it started goes with it.
    group.kill();
    reaped.send_replace(Some(status));
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the connection's handlers and the sessions share.
pub(crate) struct Shared {
    sessions: Mutex<HashMap<String, SessionState>>,
    permissions: mpsc::Sender<PermissionRequest>,
    /// Cancelled when the connection is over.
    dead: CancellationToken,
    auth: OnceLock<Vec<AuthMethod>>,
}

impl Shared {
    fn new(permissions: mpsc::Sender<PermissionRequest>) -> Self {
        Self {
            sessions: Mutex::default(),
            permissions,
            dead: CancellationToken::new(),
            auth: OnceLock::new(),
        }
    }

    /// Runs `f` on a session's state, made on first sight: a runtime may
    /// report on a session before the answer that names it was read.
    pub(crate) fn session<R>(&self, id: &str, f: impl FnOnce(&mut SessionState) -> R) -> R {
        let mut sessions = lock(&self.sessions);
        match sessions.get_mut(id) {
            Some(state) => f(state),
            None => f(sessions.entry(id.to_owned()).or_default()),
        }
    }

    fn forget(&self, id: &str) {
        if let Some(mut state) = lock(&self.sessions).remove(id) {
            state.closed.cancel();
            state.end_turn(Ok(StopReason::Cancelled));
        }
    }

    fn has_turns(&self) -> bool {
        lock(&self.sessions)
            .values()
            .any(|state| state.turn.is_some())
    }

    fn end_turns(&self, status: Option<ExitStatus>, stderr: &[String]) {
        for state in lock(&self.sessions).values_mut() {
            state.end_turn(Err(Error::Closed {
                status,
                stderr: stderr.to_vec(),
            }));
        }
    }

    /// The error for a JSON-RPC error object the runtime sent.
    pub(crate) fn refused(&self, code: i64, message: &str, data: Option<&Value>) -> Error {
        match code {
            -32000 => {
                let mut methods = data
                    .map(|data| auth_methods(&data["authMethods"]))
                    .unwrap_or_default();
                if methods.is_empty() {
                    methods = self.auth.get().cloned().unwrap_or_default();
                }
                Error::AuthRequired { methods }
            }
            -32002 => Error::SessionNotFound,
            _ => Error::Protocol(match data {
                Some(data) => format!("{message} ({code}): {data}"),
                None => format!("{message} ({code})"),
            }),
        }
    }
}

/// Answers a permission request with what the caller decides, or `cancelled`
/// once nobody waits for a decision any more.
pub(crate) fn ask<P: acp::Protocol>(
    shared: &Arc<Shared>,
    session: String,
    tool: PermissionTool,
    options: Vec<PermissionOption>,
    responder: acp::Responder<Value, P>,
) {
    let interrupt = shared.session(&session, |state| state.interrupt());
    let withdrawn = responder.cancellation();
    let shared = shared.clone();
    tokio::spawn(async move {
        let decided = async {
            let (reply, decision) = oneshot::channel();
            let request = PermissionRequest {
                session,
                tool,
                options,
                reply,
            };
            if shared.permissions.send(request).await.is_err() {
                return PermissionOutcome::Cancelled;
            }
            decision.await.unwrap_or(PermissionOutcome::Cancelled)
        };
        let outcome = tokio::select! {
            biased;
            () = interrupt.cancelled() => PermissionOutcome::Cancelled,
            () = withdrawn.cancelled() => PermissionOutcome::Cancelled,
            () = shared.dead.cancelled() => PermissionOutcome::Cancelled,
            outcome = decided => outcome,
        };
        let outcome = match outcome {
            PermissionOutcome::Selected(id) => json!({ "outcome": "selected", "optionId": id }),
            PermissionOutcome::Cancelled => json!({ "outcome": "cancelled" }),
        };
        if let Err(error) = responder.respond(json!({ "outcome": outcome })) {
            tracing::debug!(%error, "a permission answer was not sent");
        }
    });
}

/// Answers every request that is not a permission: nobody is there to fill in
/// a form, and no file system or terminal is offered.
pub(crate) fn other_request<P: acp::Protocol>(method: &str, responder: acp::Responder<Value, P>) {
    let sent = match method {
        "elicitation/create" => responder.respond(json!({ "action": "decline" })),
        _ => responder.respond_with_error(acp::Error::method_not_found()),
    };
    if let Err(error) = sent {
        tracing::debug!(%error, method, "an answer was not sent");
    }
}

#[derive(Default)]
pub(crate) struct SessionState {
    choices: Vec<Choice>,
    pub(crate) tools: HashMap<String, ToolState>,
    pub(crate) terminals: HashMap<String, TerminalState>,
    pub(crate) usage: UsageState,
    pub(crate) chunks: Chunks,
    pub(crate) turn: Option<TurnState>,
    /// Collects updates while a resume is under way.
    replay: Option<Vec<Update>>,
    /// v2: foreground work is under way.
    pub(crate) running: bool,
    closed: CancellationToken,
    turns: u64,
}

pub(crate) struct TurnState {
    number: u64,
    events: mpsc::UnboundedSender<TurnEvent>,
    done: CancellationToken,
    /// Cancels the permission requests of this turn.
    interrupt: CancellationToken,
    pub(crate) cancelled: bool,
    /// v2: work was already under way when the prompt was sent.
    pub(crate) inherited: bool,
    /// v2: the runtime took the prompt into the conversation.
    pub(crate) inserted: bool,
    /// v2: foreground work was seen since the prompt.
    pub(crate) active: bool,
}

impl SessionState {
    pub(crate) fn emit(&mut self, update: Update) {
        if let Some(replay) = &mut self.replay {
            replay.push(update);
        } else if let Some(turn) = &self.turn {
            let _ = turn.events.send(TurnEvent::Update(update));
        }
    }

    fn begin_turn(&mut self, events: mpsc::UnboundedSender<TurnEvent>) -> Option<u64> {
        if self.turn.is_some() {
            return None;
        }
        self.turns += 1;
        self.chunks.open = None;
        self.turn = Some(TurnState {
            number: self.turns,
            events,
            done: CancellationToken::new(),
            interrupt: self.closed.child_token(),
            cancelled: false,
            inherited: self.running,
            inserted: false,
            active: self.running,
        });
        Some(self.turns)
    }

    /// Marks the turn cancelled and returns its settled and interrupt tokens.
    fn cancel_turn(&mut self) -> Option<(CancellationToken, CancellationToken)> {
        let turn = self.turn.as_mut()?;
        turn.cancelled = true;
        Some((turn.done.clone(), turn.interrupt.clone()))
    }

    pub(crate) fn end_turn(&mut self, result: Result<StopReason, Error>) {
        if let Some(turn) = self.turn.take() {
            let _ = turn.events.send(TurnEvent::End(result));
            turn.done.cancel();
        }
    }

    fn interrupt(&self) -> CancellationToken {
        self.turn
            .as_ref()
            .map_or_else(|| self.closed.clone(), |turn| turn.interrupt.clone())
    }

    pub(crate) fn text(&mut self, thought: bool, id: String, text: Text) {
        self.emit(if thought {
            Update::Thought { id, text }
        } else {
            Update::Message { id, text }
        });
    }

    /// A v1 chunk. Without an id, chunks of one kind that follow each other
    /// make one message.
    pub(crate) fn chunk(&mut self, thought: bool, id: Option<String>, delta: String) {
        let id = match (id, &self.chunks.open) {
            (Some(id), _) => id,
            (None, Some((open, id))) if *open == thought => id.clone(),
            (None, _) => {
                self.chunks.made += 1;
                format!("chunk-{}", self.chunks.made)
            }
        };
        self.chunks.open = Some((thought, id.clone()));
        self.text(thought, id, Text::Delta(delta));
    }

    pub(crate) fn emit_tool(&mut self, id: &str) {
        self.chunks.open = None;
        let Some(tool) = self.tools.get(id) else {
            return;
        };
        let update = Update::Tool {
            id: id.to_owned(),
            title: if tool.title.is_empty() {
                tool.name.clone()
            } else {
                tool.title.clone()
            },
            kind: tool.kind,
            status: tool.status,
            output: tool.output(&self.terminals),
            locations: tool.locations.clone(),
            raw_input: tool.raw_input.clone(),
        };
        self.emit(update);
    }

    /// Reports the tool calls that show a terminal whose output changed.
    pub(crate) fn emit_terminal(&mut self, terminal: &str) {
        let showing: Vec<String> = self
            .tools
            .iter()
            .filter(|(_, tool)| {
                tool.content
                    .iter()
                    .any(|piece| matches!(piece, Piece::Terminal(id) if id == terminal))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in showing {
            self.emit_tool(&id);
        }
    }

    pub(crate) fn permission_tool(&self, id: &str) -> PermissionTool {
        let Some(tool) = self.tools.get(id) else {
            return PermissionTool {
                title: String::new(),
                kind: ToolKind::Other,
                raw_input: None,
                command: None,
            };
        };
        let terminal = || {
            tool.content.iter().find_map(|piece| match piece {
                Piece::Terminal(id) => self
                    .terminals
                    .get(id)
                    .map(|terminal| terminal.command.clone())
                    .filter(|command| !command.is_empty()),
                Piece::Text(_) => None,
            })
        };
        let titled = || {
            (tool.kind == ToolKind::Execute)
                .then(|| tool.title.trim_matches('`').to_owned())
                .filter(|title| !title.is_empty())
        };
        PermissionTool {
            title: tool.title.clone(),
            kind: tool.kind,
            raw_input: tool.raw_input.clone(),
            command: command_in(tool.raw_input.as_ref())
                .or_else(terminal)
                .or_else(titled),
        }
    }

    pub(crate) fn options(&self) -> Vec<ConfigOption> {
        self.choices
            .iter()
            .map(|choice| choice.option.clone())
            .collect()
    }

    /// Takes the options of a session answer. One without options leaves what
    /// updates already reported.
    fn adopt_choices(&mut self, choices: Vec<Choice>) {
        if !choices.is_empty() {
            self.choices = choices;
        }
    }

    /// Replaces the config options. Modes and models of the older kind stay
    /// unless a config option covers them.
    pub(crate) fn set_config(&mut self, mut config: Vec<Choice>) {
        let older: Vec<Choice> = self
            .choices
            .drain(..)
            .filter(|choice| matches!(choice.setter, Setter::Mode | Setter::Model))
            .filter(|choice| !covers(&config, &choice.option.id))
            .collect();
        config.extend(older);
        self.choices = config;
    }

    /// A v1 mode change.
    pub(crate) fn set_mode(&mut self, mode: &str) {
        let choice = self.choices.iter_mut().find(|c| c.setter == Setter::Mode);
        if let Some(choice) = choice {
            mode.clone_into(&mut choice.option.current);
            let options = self.options();
            self.emit(Update::Options(options));
        }
    }
}

#[derive(Default)]
pub(crate) struct Chunks {
    /// Whether the message being streamed is a thought, and its id.
    open: Option<(bool, String)>,
    made: u64,
}

impl Chunks {
    pub(crate) fn close(&mut self) {
        self.open = None;
    }
}

#[derive(Default)]
pub(crate) struct UsageState {
    pub(crate) used: Option<u64>,
    pub(crate) size: Option<u64>,
    pub(crate) cost: Option<Cost>,
}

#[derive(Default)]
pub(crate) struct ToolState {
    pub(crate) title: String,
    pub(crate) name: String,
    pub(crate) kind: ToolKind,
    pub(crate) status: ToolStatus,
    pub(crate) content: Vec<Piece>,
    pub(crate) locations: Vec<Location>,
    pub(crate) raw_input: Option<Value>,
    pub(crate) raw_output: Option<Value>,
}

pub(crate) enum Piece {
    Text(String),
    Terminal(String),
}

impl ToolState {
    fn output(&self, terminals: &HashMap<String, TerminalState>) -> String {
        let mut output = String::new();
        for piece in &self.content {
            let text = match piece {
                Piece::Text(text) => Cow::Borrowed(text.as_str()),
                Piece::Terminal(id) => terminals
                    .get(id)
                    .map(|terminal| String::from_utf8_lossy(&terminal.output))
                    .unwrap_or_default(),
            };
            if text.is_empty() {
                continue;
            }
            if !output.is_empty() && !output.ends_with('\n') {
                output.push('\n');
            }
            output.push_str(&text);
        }
        if output.is_empty() {
            match &self.raw_output {
                Some(Value::String(text)) => output.clone_from(text),
                Some(Value::Null) | None => {}
                Some(value) => output = value.to_string(),
            }
        }
        output
    }
}

#[derive(Default)]
pub(crate) struct TerminalState {
    pub(crate) command: String,
    pub(crate) output: Vec<u8>,
}

impl TerminalState {
    pub(crate) fn trim(&mut self) {
        let excess = self.output.len().saturating_sub(TERMINAL_BYTES);
        self.output.drain(..excess);
    }
}

pub(crate) struct Choice {
    option: ConfigOption,
    setter: Setter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setter {
    Select,
    Toggle,
    Mode,
    Model,
}

/// Whether config options already offer what `category` names.
fn covers(config: &[Choice], category: &str) -> bool {
    config.iter().any(|choice| {
        choice.option.id == category || choice.option.category.as_deref() == Some(category)
    })
}

fn string(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// One `{<key>, name}` entry: a config value, a mode or a model.
fn value_of(item: &Value, key: &str) -> Option<ConfigValue> {
    let value = string(item, key)?;
    let name = string(item, "name").unwrap_or_else(|| value.clone());
    Some(ConfigValue { value, name })
}

fn values(list: &Value, key: &str) -> Vec<ConfigValue> {
    items(list)
        .iter()
        .filter_map(|item| value_of(item, key))
        .collect()
}

/// The `configOptions` of either version.
pub(crate) fn config_choices(list: &Value) -> Vec<Choice> {
    items(list)
        .iter()
        .filter_map(|item| {
            // v2 renamed `id` to `configId`.
            let id = string(item, "configId").or_else(|| string(item, "id"))?;
            let (setter, current, values) = match item["type"].as_str()? {
                "select" => {
                    let mut options = Vec::new();
                    for entry in items(&item["options"]) {
                        // Either a value or a named group of them.
                        match entry.get("options") {
                            Some(group) => options.extend(values(group, "value")),
                            None => options.extend(value_of(entry, "value")),
                        }
                    }
                    (Setter::Select, string(item, "currentValue")?, options)
                }
                "boolean" => {
                    let value = |value: &str, name: &str| ConfigValue {
                        value: value.into(),
                        name: name.into(),
                    };
                    (
                        Setter::Toggle,
                        item["currentValue"].as_bool()?.to_string(),
                        vec![value("true", "On"), value("false", "Off")],
                    )
                }
                _ => return None,
            };
            Some(Choice {
                option: ConfigOption {
                    name: string(item, "name").unwrap_or_else(|| id.clone()),
                    category: string(item, "category"),
                    id,
                    current,
                    values,
                },
                setter,
            })
        })
        .collect()
}

/// The v1 `modes` or `models` state as an option.
fn older_choice(setter: Setter, state: &Value) -> Option<Choice> {
    let (id, name, list, key, current) = match setter {
        Setter::Mode => ("mode", "Mode", "availableModes", "id", "currentModeId"),
        _ => (
            "model",
            "Model",
            "availableModels",
            "modelId",
            "currentModelId",
        ),
    };
    let values = values(&state[list], key);
    let current = string(state, current).or_else(|| Some(values.first()?.value.clone()))?;
    (!values.is_empty()).then(|| Choice {
        option: ConfigOption {
            id: id.into(),
            name: name.into(),
            category: Some(id.into()),
            current,
            values,
        },
        setter,
    })
}

fn session_choices(response: &Value, announced_models: Option<&Value>) -> Vec<Choice> {
    let mut choices = config_choices(&response["configOptions"]);
    if !covers(&choices, "mode") {
        choices.extend(older_choice(Setter::Mode, &response["modes"]));
    }
    if !covers(&choices, "model")
        && let Some(models) = response.get("models").or(announced_models)
    {
        choices.extend(older_choice(Setter::Model, models));
    }
    choices
}

pub(crate) fn auth_methods(list: &Value) -> Vec<AuthMethod> {
    items(list)
        .iter()
        .filter_map(|item| {
            let id = string(item, "methodId").or_else(|| string(item, "id"))?;
            Some(AuthMethod {
                name: string(item, "name").unwrap_or_else(|| id.clone()),
                description: string(item, "description"),
                id,
            })
        })
        .collect()
}

/// The command line in a tool call's input, under the keys runtimes use.
pub(crate) fn command_in(input: Option<&Value>) -> Option<String> {
    let input = input?;
    ["command", "cmd"]
        .iter()
        .find_map(|key| match input.get(key)? {
            Value::String(command) => Some(command.clone()),
            Value::Array(words) => Some(
                words
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            _ => None,
        })
}

/// The wire name of a schema enum, the same in both versions.
pub(crate) fn wire_name(value: &impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(name)) => name,
        _ => String::new(),
    }
}

/// Reads a schema list of either version as locations.
pub(crate) fn locations(list: &impl Serialize) -> Vec<Location> {
    serde_json::to_value(list)
        .and_then(serde_json::from_value)
        .unwrap_or_default()
}

/// A file change as text: the path, then the lines that differ.
pub(crate) fn line_diff(path: &str, old: Option<&str>, new: &str) -> String {
    let old: Vec<&str> = old.unwrap_or_default().lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut diff = format!("{path}\n");
    for (sign, lines) in [
        ('-', &old[head..old.len() - tail]),
        ('+', &new[head..new.len() - tail]),
    ] {
        for line in lines {
            diff.push(sign);
            diff.push_str(line);
            diff.push('\n');
        }
    }
    diff
}

impl ToolKind {
    pub(crate) fn from_wire(name: &str) -> Self {
        match name {
            "read" => Self::Read,
            "edit" => Self::Edit,
            "delete" => Self::Delete,
            "move" => Self::Move,
            "search" => Self::Search,
            "execute" => Self::Execute,
            "think" => Self::Think,
            "fetch" => Self::Fetch,
            "switch_mode" => Self::SwitchMode,
            _ => Self::Other,
        }
    }
}

impl ToolStatus {
    /// A status this client does not know counts as running, as v2 asks.
    pub(crate) fn from_wire(name: &str) -> Self {
        match name {
            "pending" => Self::Pending,
            "completed" => Self::Done,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Running,
        }
    }
}

impl PermissionKind {
    pub(crate) fn from_wire(name: &str) -> Self {
        match name {
            "allow_once" => Self::AllowOnce,
            "allow_always" => Self::AllowAlways,
            "reject_once" => Self::RejectOnce,
            "reject_always" => Self::RejectAlways,
            _ => Self::Other,
        }
    }
}

impl PlanItem {
    pub(crate) fn from_wire(content: String, priority: &str, status: &str) -> Self {
        Self {
            content,
            priority: match priority {
                "high" => PlanPriority::High,
                "low" => PlanPriority::Low,
                _ => PlanPriority::Medium,
            },
            status: match status {
                "in_progress" => PlanStatus::InProgress,
                "completed" => PlanStatus::Completed,
                "cancelled" => PlanStatus::Cancelled,
                _ => PlanStatus::Pending,
            },
        }
    }
}

impl StopReason {
    pub(crate) fn from_wire(name: &str, error: Option<&str>) -> Self {
        match name {
            "end_turn" => Self::EndTurn,
            "max_tokens" => Self::MaxTokens,
            "max_turn_requests" => Self::MaxTurns,
            "refusal" => Self::Refusal,
            "cancelled" => Self::Cancelled,
            "error" => Self::Failed(error.unwrap_or("the runtime reported an error").to_owned()),
            other => Self::Failed(format!("the runtime stopped: {other}")),
        }
    }
}
