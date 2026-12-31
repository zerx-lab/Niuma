//! One answer from a model, through ACP, without tools. Also the way an agent
//! is started and talked to, which runs share and tests replace.

use std::{
    collections::BTreeSet,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use futures_util::{FutureExt as _, future::BoxFuture};
use niuma_acp::{
    Agent, Answer, ConfigOption, McpServer, PermissionRequest, PromptBlock, Protocol, Session,
    SessionOptions, StartOptions, StopReason, Update, catalog,
};
use niuma_core::model::{Language, ModelChoice, ProtocolChoice, RunSettings, Settings};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep, sleep_until, timeout},
};

use crate::{
    accounts::{AccountId, Fault, Pick},
    ctx::Ctx,
    run::{Limits, live},
    runtimes::{self, Probe},
};

/// Other accounts and runtimes tried at once after a quota or login fault.
pub(crate) const MAX_HOPS: usize = 4;
/// How long a session may take to open. An adapter is installed on first use.
const OPEN_LIMIT: Duration = Duration::from_secs(180);
/// How long a cancelled turn may take to end.
const CANCEL_WAIT: Duration = Duration::from_secs(15);
const CLOSE_WAIT: Duration = Duration::from_secs(15);
/// How often newly installed runtimes are looked for.
const MODELS_EVERY: Duration = Duration::from_secs(600);

/// A turn under way. It ends only once its updates were taken.
pub(crate) type Turn = BoxFuture<'static, Result<StopReason, niuma_acp::Error>>;

/// What a session is opened with.
pub(crate) struct Opening {
    /// Also names the runtime.
    pub account: AccountId,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    /// A folder put in front of `PATH`.
    pub path_prefix: Option<PathBuf>,
    pub mcp_servers: Vec<McpServer>,
    pub permissions: mpsc::Sender<PermissionRequest>,
    /// A session to go on with; a runtime that does not know it starts anew.
    pub resume: Option<String>,
    pub model: Option<String>,
    /// How hard it thinks, as the runtime names the level.
    pub effort: Option<String>,
    /// Work nobody watches; else the session is only asked something.
    pub unattended: bool,
}

/// One session of a started agent.
pub(crate) trait Conversation: Send + Sync {
    fn id(&self) -> &str;
    fn resumed(&self) -> bool;
    fn model(&self) -> Option<&str>;
    /// How hard it thinks, as the runtime names the level.
    fn effort(&self) -> Option<&str>;
    /// Goes on with another model or thinking level; none keeps the one it has.
    fn switch<'a>(&'a self, model: Option<&'a str>, effort: Option<&'a str>) -> BoxFuture<'a, ()>;
    fn prompt(&self, text: String, updates: mpsc::Sender<Update>) -> Turn;
    fn cancel(&self) -> BoxFuture<'_, ()>;
    fn close(self: Box<Self>) -> BoxFuture<'static, ()>;
}

/// Where sessions come from.
pub(crate) trait Agents: Send + Sync {
    /// The runtimes that can be started on this machine.
    fn runtimes(&self, ctx: &Ctx) -> Vec<String>;

    fn open<'a>(
        &'a self,
        ctx: &'a Ctx,
        opening: Opening,
    ) -> BoxFuture<'a, Result<Box<dyn Conversation>>>;

    fn limits(&self, run: &RunSettings) -> Limits {
        Limits::of(run)
    }
}

/// The runtimes on this machine, over ACP.
pub(crate) struct Acp;

impl Agents for Acp {
    fn runtimes(&self, ctx: &Ctx) -> Vec<String> {
        runtimes::available(ctx)
    }

    fn open<'a>(
        &'a self,
        ctx: &'a Ctx,
        opening: Opening,
    ) -> BoxFuture<'a, Result<Box<dyn Conversation>>> {
        connect(ctx, opening).boxed()
    }
}

struct Connected {
    agent: Agent,
    session: Session,
    resumed: bool,
    model: Option<String>,
    effort: Option<String>,
}

impl Conversation for Connected {
    fn id(&self) -> &str {
        self.session.id()
    }

    fn resumed(&self) -> bool {
        self.resumed
    }

    fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    fn effort(&self) -> Option<&str> {
        self.effort.as_deref()
    }

    fn switch<'a>(&'a self, model: Option<&'a str>, effort: Option<&'a str>) -> BoxFuture<'a, ()> {
        async move {
            if let Some(model) = model {
                choose_in(&self.session, "model", model).await;
            }
            if let Some(effort) = effort {
                choose_in(&self.session, "thought_level", effort).await;
            }
        }
        .boxed()
    }

    fn prompt(&self, text: String, updates: mpsc::Sender<Update>) -> Turn {
        let blocks = vec![PromptBlock::Text(text)];
        self.session.prompt(blocks, updates).boxed()
    }

    fn cancel(&self) -> BoxFuture<'_, ()> {
        async {
            if let Err(error) = self.session.cancel().await {
                tracing::warn!(%error, "cannot cancel the turn");
            }
        }
        .boxed()
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, ()> {
        async {
            if let Err(error) = self.session.close().await {
                tracing::debug!(%error, "the session did not close");
            }
            self.agent.shutdown().await;
        }
        .boxed()
    }
}

/// The runtimes found to speak only v1, so they are started with it at once.
static V1_ONLY: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

async fn connect(ctx: &Ctx, opening: Opening) -> Result<Box<dyn Conversation>> {
    let runtime = opening.account.runtime;
    let launch = runtimes::launch(ctx, &runtime).await?;
    let settings = ctx.settings();
    let configured = settings.runtimes.get(&runtime);
    let v1_only = || {
        V1_ONLY
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&runtime)
    };
    let protocol = match configured.map(|configured| configured.protocol) {
        Some(ProtocolChoice::V1) => Protocol::V1,
        Some(ProtocolChoice::V2) => Protocol::V2,
        Some(ProtocolChoice::Auto) | None if v1_only() => Protocol::V1,
        Some(ProtocolChoice::Auto) | None => Protocol::Auto,
    };
    let agent = Agent::start(StartOptions {
        launch,
        cwd: opening.cwd.clone(),
        protocol,
        path_prefix: opening.path_prefix,
        env: opening.env,
        permissions: opening.permissions,
    })
    .await?;
    let info = agent.info().clone();
    if protocol == Protocol::Auto && info.protocol == 1 {
        V1_ONLY
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(runtime.clone());
    }
    let mut mcp_servers = opening.mcp_servers;
    mcp_servers.retain(|server| info.mcp_http || !matches!(server, McpServer::Http { .. }));
    let options = SessionOptions {
        cwd: opening.cwd,
        mcp_servers,
        meta: catalog::session_meta(&runtime),
    };
    let mut resumed = None;
    if let Some(id) = &opening.resume {
        match agent.resume_session(id, options.clone(), false).await {
            Ok(session) => resumed = Some(session),
            Err(niuma_acp::Error::SessionNotFound | niuma_acp::Error::CannotResume) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let (session, resumed) = match resumed {
        Some(session) => (session, true),
        None => (agent.new_session(options).await?, false),
    };

    let wanted: &[&str] = if opening.unattended {
        catalog::unattended_mode(&runtime).map_or(&[][..], |(_, values)| values)
    } else {
        &["plan", "read-only", "default"]
    };
    let offered = session.options();
    let default_model = current(&offered, "model");
    let mode = wanted.iter().find_map(|value| {
        offered
            .iter()
            .find(|option| is(option, "mode") && option.values.iter().any(|v| v.value == *value))
            .map(|option| (option, *value))
    });
    if let Some((option, value)) = mode
        && option.current != value
    {
        choose(&session, &option.id, value).await;
    }
    if let Some(model) = &opening.model {
        choose_in(&session, "model", model).await;
    }
    for (id, value) in configured.into_iter().flat_map(|runtime| &runtime.options) {
        choose(&session, id, value).await;
    }
    // The level a session has before one is asked for.
    let default_effort = current(&session.options(), "thought_level");
    // After the model, which decides the levels there are.
    if let Some(effort) = &opening.effort {
        choose_in(&session, "thought_level", effort).await;
    }

    let offered = session.options();
    let effort = current(&offered, "thought_level");
    // A session that goes on has the choices of its own task.
    let (default_model, default_effort) = if resumed {
        let known = runtimes::probes(ctx).remove(&runtime).unwrap_or_default();
        (known.model, known.effort)
    } else {
        (default_model, default_effort)
    };
    let probe = Probe {
        protocol: Some(info.protocol),
        version: Some(info.version).filter(|version| !version.is_empty()),
        models: values(&offered, "model"),
        efforts: values(&offered, "thought_level"),
        model: default_model,
        effort: default_effort,
    };
    if let Err(error) = runtimes::record(ctx, &runtime, probe) {
        tracing::warn!("{error:#}");
    }
    let model = current(&offered, "model").or(opening.model);
    Ok(Box::new(Connected {
        agent,
        session,
        resumed,
        model,
        effort,
    }))
}

/// What the option of `category` is set to.
fn current(offered: &[ConfigOption], category: &str) -> Option<String> {
    offered
        .iter()
        .find(|option| is(option, category))
        .map(|option| option.current.clone())
        .filter(|value| !value.is_empty())
}

/// The values of the option of `category`: id and name.
fn values(offered: &[ConfigOption], category: &str) -> Vec<(String, String)> {
    offered
        .iter()
        .filter(|option| is(option, category))
        .flat_map(|option| &option.values)
        .map(|value| (value.value.clone(), value.name.clone()))
        .collect()
}

fn is(option: &ConfigOption, category: &str) -> bool {
    option.category.as_deref() == Some(category)
}

/// Sets the option of `category`, whatever the runtime calls it.
async fn choose_in(session: &Session, category: &str, value: &str) {
    let offered = session.options();
    match offered.iter().find(|option| is(option, category)) {
        Some(option) if option.current == value => {}
        Some(option) => choose(session, &option.id, value).await,
        None => tracing::warn!(category, value, "the runtime offers no such choice"),
    }
}

/// A choice the runtime refuses leaves its default.
async fn choose(session: &Session, id: &str, value: &str) {
    if let Err(error) = session.set_option(id, value).await {
        tracing::warn!(option = id, value, %error, "cannot set");
    }
}

/// Where a session's permission requests go: each is answered by `decide`.
pub(crate) fn answering(
    decide: impl Fn(&PermissionRequest) -> Answer + Send + 'static,
) -> mpsc::Sender<PermissionRequest> {
    let (sender, mut requests) = mpsc::channel::<PermissionRequest>(16);
    tokio::spawn(async move {
        while let Some(request) = requests.recv().await {
            let answer = decide(&request);
            request.answer(answer);
        }
    });
    sender
}

/// Cancels `turn` and waits for it to end, still taking its updates.
pub(crate) async fn cancel(
    conversation: &dyn Conversation,
    turn: &mut Turn,
    updates: &mut mpsc::Receiver<Update>,
    mut take: impl FnMut(Update),
) {
    let mut cancelling = conversation.cancel();
    let both = async {
        let (mut cancelled, mut ended) = (false, false);
        while !(cancelled && ended) {
            tokio::select! {
                () = &mut cancelling, if !cancelled => cancelled = true,
                _ = &mut *turn, if !ended => ended = true,
                Some(update) = updates.recv() => take(update),
            }
        }
        while let Ok(update) = updates.try_recv() {
            take(update);
        }
    };
    if timeout(CANCEL_WAIT, both).await.is_err() {
        tracing::warn!("a cancelled turn did not end");
    }
}

pub(crate) async fn close(conversation: Box<dyn Conversation>) {
    if timeout(CLOSE_WAIT, conversation.close()).await.is_err() {
        tracing::warn!("a session did not close");
    }
}

/// Parks the account when `error` is its fault and tells the owner once.
pub(crate) async fn report(ctx: &Ctx, account: &AccountId, error: &str) -> Option<Fault> {
    let (fault, events) = ctx.accounts.report(ctx, account, error);
    if !events.is_empty() {
        ctx.post(events).await;
    }
    fault
}

/// The text of an error as the accounts classify it.
pub(crate) fn error_text(error: &anyhow::Error) -> String {
    match error.downcast_ref::<niuma_acp::Error>() {
        Some(niuma_acp::Error::AuthRequired { .. }) => "authentication required".to_owned(),
        _ => format!("{error:#}"),
    }
}

/// One answer to `prompt`, without tools: every permission is refused.
pub async fn ask(
    ctx: &Ctx,
    choice: &ModelChoice,
    system: &str,
    prompt: &str,
    limit: Duration,
) -> Result<String> {
    let mut chat = Chat {
        agents: Arc::new(Acp),
        choice: choice.clone(),
        system: system.to_owned(),
        ready: None,
        said: Vec::new(),
    };
    let answer = chat.send(ctx, prompt, limit).await;
    chat.close().await;
    answer
}

/// One started agent with a session ready, so that the chat answers fast. It is
/// replaced after each use and when the settings change.
#[derive(Clone)]
pub struct Warm {
    agents: Arc<dyn Agents>,
    spare: Arc<tokio::sync::Mutex<Option<Spare>>>,
}

impl Default for Warm {
    fn default() -> Self {
        Self {
            agents: Arc::new(Acp),
            spare: Arc::default(),
        }
    }
}

struct Spare {
    ready: Ready,
    key: Key,
}

/// What a spare was started for.
#[derive(PartialEq)]
struct Key {
    home: PathBuf,
    choice: ModelChoice,
    settings: Settings,
}

impl Key {
    fn now(ctx: &Ctx, choice: &ModelChoice) -> Self {
        Self {
            home: ctx.home.path(""),
            choice: choice.clone(),
            settings: ctx.settings(),
        }
    }
}

impl Warm {
    /// A conversation for `choice`, on the ready agent when it fits. The next
    /// one is started in the background.
    pub async fn open(&self, ctx: &Arc<Ctx>, choice: &ModelChoice, system: &str) -> Result<Chat> {
        let spare = self.spare.lock().await.take();
        let ready = match spare {
            Some(spare) if spare.key == Key::now(ctx, choice) => spare.ready,
            stale => {
                if let Some(spare) = stale {
                    tokio::spawn(spare.ready.close());
                }
                start(ctx, &*self.agents, choice, &mut Vec::new()).await?
            }
        };
        let (warm, next, wanted) = (self.clone(), ctx.clone(), choice.clone());
        tokio::spawn(async move { warm.prepare(&next, &wanted).await });
        Ok(Chat {
            agents: self.agents.clone(),
            choice: choice.clone(),
            system: system.to_owned(),
            ready: Some(ready),
            said: Vec::new(),
        })
    }

    /// Starts the agent for `choice` ahead of the next question.
    pub async fn prepare(&self, ctx: &Ctx, choice: &ModelChoice) {
        let mut spare = self.spare.lock().await;
        let key = Key::now(ctx, choice);
        if ctx.stopping() || spare.as_ref().is_some_and(|spare| spare.key == key) {
            return;
        }
        if let Some(old) = spare.take() {
            tokio::spawn(old.ready.close());
        }
        match start(ctx, &*self.agents, choice, &mut Vec::new()).await {
            Ok(mut ready) => {
                ready.spare = true;
                *spare = Some(Spare { ready, key });
            }
            Err(error) => tracing::warn!("cannot start an agent ahead: {error:#}"),
        }
    }
}

/// A conversation without tools. Dropping it ends the agent.
pub struct Chat {
    agents: Arc<dyn Agents>,
    choice: ModelChoice,
    system: String,
    ready: Option<Ready>,
    /// Questions and answers, for a session that has to start over.
    said: Vec<(String, String)>,
}

struct Ready {
    conversation: Box<dyn Conversation>,
    account: AccountId,
    folder: Folder,
    /// The session has had a question.
    asked: bool,
    /// It waited for its question.
    spare: bool,
}

impl Ready {
    async fn close(self) {
        close(self.conversation).await;
        drop(self.folder);
    }
}

/// An empty folder, removed with the value.
struct Folder(PathBuf);

impl Folder {
    fn new(ctx: &Ctx) -> Result<Self> {
        let name = format!("work/_ask/{:016x}", rand::random::<u64>());
        let path = ctx.home.path(&name);
        fs::create_dir_all(&path).with_context(|| format!("cannot create {}", path.display()))?;
        Ok(Self(path))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            tracing::debug!(%error, "cannot remove {}", self.0.display());
        }
    }
}

struct Failure {
    message: String,
    /// The agent's process is gone.
    closed: bool,
}

impl Failure {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            closed: false,
        }
    }
}

impl Chat {
    /// Asks the next question of the conversation; `limit` is for this turn.
    pub async fn send(&mut self, ctx: &Ctx, prompt: &str, limit: Duration) -> Result<String> {
        let mut excluded = Vec::new();
        let mut hops = 0;
        loop {
            let mut ready = match self.ready.take() {
                Some(ready) => ready,
                None => start(ctx, &*self.agents, &self.choice, &mut excluded).await?,
            };
            let text = if ready.asked {
                prompt.to_owned()
            } else {
                self.opening(prompt)
            };
            match say(&*ready.conversation, text, limit).await {
                Ok(answer) => {
                    ctx.accounts.clear(ctx, &ready.account);
                    ready.asked = true;
                    self.said.push((prompt.to_owned(), answer.clone()));
                    self.ready = Some(ready);
                    return Ok(answer);
                }
                Err(failure) => {
                    let account = ready.account.clone();
                    // An agent may die while it waits for its question.
                    let died_waiting = ready.spare && !ready.asked && failure.closed;
                    ready.close().await;
                    match report(ctx, &account, &failure.message).await {
                        Some(Fault::Quota { .. } | Fault::Login) => excluded.push(account),
                        _ if died_waiting => {}
                        _ => return Err(anyhow!(failure.message)),
                    }
                    hops += 1;
                    if hops > MAX_HOPS {
                        return Err(anyhow!(failure.message));
                    }
                }
            }
        }
    }

    pub async fn close(mut self) {
        if let Some(ready) = self.ready.take() {
            ready.close().await;
        }
    }

    /// The first prompt of a session.
    fn opening(&self, prompt: &str) -> String {
        let mut text = self.system.clone();
        if !self.said.is_empty() {
            text.push_str("\n\n# The conversation so far");
            for (asked, answered) in &self.said {
                text.push_str("\n\n## Asked\n\n");
                text.push_str(asked);
                text.push_str("\n\n## Answered\n\n");
                text.push_str(answered);
            }
            text.push_str("\n\n# Now");
        }
        text.push_str("\n\n");
        text.push_str(prompt);
        text
    }
}

/// A session on the first runtime and account that can take one.
async fn start(
    ctx: &Ctx,
    agents: &dyn Agents,
    choice: &ModelChoice,
    excluded: &mut Vec<AccountId>,
) -> Result<Ready> {
    let settings = ctx.settings();
    let installed = agents.runtimes(ctx);
    let mut order: Vec<&String> = Vec::new();
    for id in choice
        .runtime
        .iter()
        .chain(&settings.runtime_order)
        .chain(&installed)
    {
        if installed.contains(id) && !order.contains(&id) {
            order.push(id);
        }
    }
    let preferred = choice.runtime.as_ref().or(order.first().copied());
    let mut reset = None;
    let mut failed = None;
    for runtime in order {
        loop {
            let account = match ctx.accounts.pick(ctx, runtime) {
                Pick::Use(account) if !excluded.contains(&account) => account,
                Pick::Use(_) => break,
                Pick::Wait(until) => {
                    reset = [reset, until].into_iter().flatten().min();
                    break;
                }
            };
            let own = (Some(runtime) == preferred).then_some(choice);
            let model = own
                .and_then(|own| own.model.clone())
                .or_else(|| settings.runtimes.get(runtime)?.model.clone());
            let effort = own.and_then(|own| own.effort.clone());
            match open(ctx, agents, &account, model, effort).await {
                Ok(ready) => return Ok(ready),
                Err(error) => {
                    let fault = report(ctx, &account, &error_text(&error)).await;
                    if !matches!(fault, Some(Fault::Quota { .. } | Fault::Login)) {
                        failed = Some(error);
                        break;
                    }
                    excluded.push(account);
                }
            }
        }
    }
    Err(failed.unwrap_or_else(|| {
        let until = reset.map(|until| until.to_string()).unwrap_or_default();
        match settings.owner.language {
            Language::Zh => anyhow!("现在没有能用的账号 {until}"),
            Language::En => anyhow!("no account can answer now {until}"),
        }
    }))
}

async fn open(
    ctx: &Ctx,
    agents: &dyn Agents,
    account: &AccountId,
    model: Option<String>,
    effort: Option<String>,
) -> Result<Ready> {
    let folder = Folder::new(ctx)?;
    let path = catalog::service_path().to_string_lossy().into_owned();
    let mut env = vec![
        ("PATH".to_owned(), path),
        ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
    ];
    env.extend(ctx.accounts.env(ctx, account)?);
    let opening = Opening {
        account: account.clone(),
        cwd: folder.0.clone(),
        env,
        path_prefix: None,
        mcp_servers: Vec::new(),
        permissions: answering(|_| Answer::Reject),
        resume: None,
        model,
        effort,
        unattended: false,
    };
    // Nobody can cancel a question, and the judge asks only a few at once.
    let conversation = timeout(OPEN_LIMIT, agents.open(ctx, opening))
        .await
        .map_err(|_| anyhow!("no session within {} s", OPEN_LIMIT.as_secs()))??;
    Ok(Ready {
        conversation,
        account: account.clone(),
        folder,
        asked: false,
        spare: false,
    })
}

/// Keeps the choice of models current: opens and closes a session once on each
/// installed runtime, and later on those installed since. Nothing is prompted,
/// and a runtime that does not start is no fault of its account.
pub async fn read_models(ctx: &Ctx) {
    let mut read = BTreeSet::new();
    while !ctx.stopping() {
        read_models_of(ctx, &Acp, &mut read).await;
        sleep(MODELS_EVERY).await;
    }
}

/// Reads the models of the runtimes that are not in `read` yet.
async fn read_models_of(ctx: &Ctx, agents: &dyn Agents, read: &mut BTreeSet<String>) {
    for runtime in agents.runtimes(ctx) {
        if ctx.stopping() {
            return;
        }
        if read.contains(&runtime) {
            continue;
        }
        let Pick::Use(account) = ctx.accounts.pick(ctx, &runtime) else {
            continue;
        };
        // Also one that fails: it would only fail again.
        read.insert(runtime.clone());
        match open(ctx, agents, &account, None, None).await {
            Ok(ready) => {
                ready.close().await;
                // The status with the models goes out.
                ctx.nudge();
            }
            Err(error) => tracing::info!(runtime, "cannot read its models: {error:#}"),
        }
    }
}

/// One turn: everything the agent said in it.
async fn say(
    conversation: &dyn Conversation,
    text: String,
    limit: Duration,
) -> Result<String, Failure> {
    let (sender, mut updates) = mpsc::channel(64);
    let mut turn = conversation.prompt(text, sender);
    let mut messages: Vec<(String, String)> = Vec::new();
    let mut take = |update: Update| {
        let Update::Message { id, text } = update else {
            return;
        };
        let at = messages
            .iter()
            .position(|(known, _)| *known == id)
            .unwrap_or_else(|| {
                messages.push((id, String::new()));
                messages.len() - 1
            });
        live::apply(&mut messages[at].1, &text);
    };
    let deadline = Instant::now() + limit;
    let ended = loop {
        tokio::select! {
            biased;
            ended = &mut turn => break Some(ended),
            () = sleep_until(deadline) => break None,
            Some(update) = updates.recv() => take(update),
        }
    };
    while let Ok(update) = updates.try_recv() {
        take(update);
    }
    match ended {
        None => {
            cancel(conversation, &mut turn, &mut updates, take).await;
            let waited = limit.as_secs();
            Err(Failure::new(format!("no answer within {waited} s")))
        }
        Some(Ok(StopReason::Failed(message))) => Err(Failure::new(message)),
        Some(Ok(StopReason::Refusal)) => Err(Failure::new("the model refused to answer")),
        Some(Ok(_)) => {
            let answer: Vec<&str> = messages.iter().map(|(_, text)| text.trim()).collect();
            let answer = answer.join("\n").trim().to_owned();
            if answer.is_empty() {
                Err(Failure::new("the answer is empty"))
            } else {
                Ok(answer)
            }
        }
        Some(Err(niuma_acp::Error::AuthRequired { .. })) => {
            Err(Failure::new("authentication required"))
        }
        Some(Err(error)) => Err(Failure {
            closed: matches!(error, niuma_acp::Error::Closed { .. }),
            message: error.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    /// A runtime that starts and then never answers.
    struct Silent;

    impl Agents for Silent {
        fn runtimes(&self, _: &Ctx) -> Vec<String> {
            vec!["claude".to_owned()]
        }

        fn open<'a>(
            &'a self,
            _: &'a Ctx,
            _: Opening,
        ) -> BoxFuture<'a, Result<Box<dyn Conversation>>> {
            std::future::pending().boxed()
        }
    }

    /// Notes which runtimes were started; none of them is signed in.
    #[derive(Default)]
    struct SignedOut(Mutex<Vec<String>>);

    impl Agents for SignedOut {
        fn runtimes(&self, _: &Ctx) -> Vec<String> {
            vec!["claude".to_owned(), "codex".to_owned()]
        }

        fn open<'a>(
            &'a self,
            _: &'a Ctx,
            opening: Opening,
        ) -> BoxFuture<'a, Result<Box<dyn Conversation>>> {
            self.0.lock().unwrap().push(opening.account.runtime);
            async { Err(anyhow!("authentication required")) }.boxed()
        }
    }

    #[tokio::test]
    async fn reading_models_starts_each_runtime_once_and_parks_no_account() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        let before = ctx.accounts.pick(&ctx, "codex");
        assert!(matches!(before, Pick::Use(_)));

        let agents = SignedOut::default();
        let mut read = BTreeSet::from(["claude".to_owned()]);
        read_models_of(&ctx, &agents, &mut read).await;
        read_models_of(&ctx, &agents, &mut read).await;

        assert_eq!(*agents.0.lock().unwrap(), ["codex"]);
        assert_eq!(ctx.accounts.pick(&ctx, "codex"), before);
    }

    #[tokio::test]
    async fn a_question_to_a_silent_runtime_ends() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        // From here the clock jumps ahead whenever everything waits.
        tokio::time::pause();
        let (choice, mut excluded) = (ModelChoice::default(), Vec::new());
        let asked = start(&ctx, &Silent, &choice, &mut excluded);
        let error = timeout(OPEN_LIMIT * 2, asked)
            .await
            .expect("it ends by itself")
            .err()
            .expect("no session");
        assert_eq!(error.to_string(), "no session within 180 s");
    }
}
