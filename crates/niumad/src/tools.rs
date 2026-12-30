//! The tools a run gets: the MCP server `niuma`. The daemon serves them on
//! loopback with a token per run; `niumad mcp`, which the runtime starts, speaks
//! MCP over stdio and forwards to it.

use std::{
    borrow::Cow,
    collections::HashMap,
    io,
    net::Ipv4Addr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::{Context as _, Result};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::{FutureExt as _, future, future::BoxFuture};
use jiff::Timestamp;
use niuma_core::{
    gates::{self, Gate},
    model::{RunResult, RunStatus},
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt as _,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool as McpTool,
    },
    service::RequestContext,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    task::AbortHandle,
    time::timeout,
};

/// The largest request body the loopback server takes.
const MAX_BODY: usize = 1024 * 1024;
const MAX_HEAD: usize = 16 * 1024;
/// How long a caller may take to send its request.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// How much of a refused request is still read, so that the caller gets the
/// answer and not a reset connection.
const MAX_DRAIN: u64 = 8 * MAX_BODY as u64;
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// What a runtime is told about a tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// The JSON schema of the arguments, an object.
    pub schema: Value,
}

/// One tool. `Ok` and `Err` are both text for the agent; `Err` marks the call
/// as failed.
pub trait Tool: Send + Sync {
    fn def(&self) -> ToolDef;
    fn call(&self, arguments: Value) -> BoxFuture<'_, Result<String, String>>;
}

/// The tools of one run.
pub trait Tools: Send + Sync {
    fn list(&self) -> Vec<ToolDef>;
    fn call(&self, name: &str, arguments: Value) -> BoxFuture<'_, Result<String, String>>;
}

/// Tools found by their names.
pub struct ToolBox(pub Vec<Box<dyn Tool>>);

impl Tools for ToolBox {
    fn list(&self) -> Vec<ToolDef> {
        self.0.iter().map(|tool| tool.def()).collect()
    }

    fn call(&self, name: &str, arguments: Value) -> BoxFuture<'_, Result<String, String>> {
        match self.0.iter().find(|tool| tool.def().name == name) {
            Some(tool) => tool.call(arguments),
            None => future::ready(Err(format!("there is no tool `{name}`"))).boxed(),
        }
    }
}

type Keys = Arc<Mutex<HashMap<String, Arc<dyn Tools>>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// HTTP on 127.0.0.1: `GET /tools` and `POST /call`, for the holder of a run's
/// token.
pub struct Loopback {
    url: String,
    keys: Keys,
    server: AbortHandle,
}

impl Loopback {
    pub async fn start() -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .context("cannot listen on 127.0.0.1")?;
        let url = format!("http://{}", listener.local_addr()?);
        let keys = Keys::default();
        let server = tokio::spawn(accept(listener, keys.clone())).abort_handle();
        Ok(Self { url, keys, server })
    }

    /// Serves `bindings` to whoever has the returned token, until it is dropped.
    pub fn open(&self, bindings: Arc<dyn Tools>) -> RunKey {
        let token = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        lock(&self.keys).insert(token.clone(), bindings);
        RunKey {
            url: self.url.clone(),
            token,
            keys: self.keys.clone(),
        }
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// A run's way to its tools; as JSON, the value of `NIUMA_RUN`. Dropping it
/// refuses further calls, and calls under way finish.
#[derive(Serialize)]
pub struct RunKey {
    pub url: String,
    pub token: String,
    #[serde(skip)]
    keys: Keys,
}

impl Drop for RunKey {
    fn drop(&mut self) {
        lock(&self.keys).remove(&self.token);
    }
}

async fn accept(listener: TcpListener, keys: Keys) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let keys = keys.clone();
                tokio::spawn(async move {
                    if let Err(error) = serve(stream, &keys).await {
                        tracing::debug!(%error, "a tool request was not answered");
                    }
                });
            }
            Err(error) => {
                tracing::warn!(%error, "cannot accept a tool connection");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

/// The body of `POST /call`.
#[derive(Serialize, Deserialize)]
struct Call {
    name: Cow<'static, str>,
    #[serde(default)]
    arguments: Value,
}

struct Request {
    method: String,
    path: String,
    tools: Arc<dyn Tools>,
    body: Vec<u8>,
}

/// One request per connection.
async fn serve(mut stream: TcpStream, keys: &Keys) -> io::Result<()> {
    let request = timeout(READ_TIMEOUT, read_request(&mut stream, keys)).await??;
    let (status, body) = match request {
        Ok(request) => respond(request).await,
        Err(status) => (status, Vec::new()),
    };
    let mut response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    response.extend(body);
    stream.write_all(&response).await?;
    stream.shutdown().await?;
    let mut rest = stream.take(MAX_DRAIN);
    let _ = timeout(
        DRAIN_TIMEOUT,
        tokio::io::copy(&mut rest, &mut tokio::io::sink()),
    )
    .await;
    Ok(())
}

/// The request, or the status line that refuses it. The token is checked before
/// the body is read.
async fn read_request(
    stream: &mut TcpStream,
    keys: &Keys,
) -> io::Result<Result<Request, &'static str>> {
    const BAD: &str = "400 Bad Request";
    let mut buffer = Vec::with_capacity(1024);
    let end = loop {
        if let Some(at) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break at;
        }
        if buffer.len() > MAX_HEAD {
            return Ok(Err("431 Request Header Fields Too Large"));
        }
        if stream.read_buf(&mut buffer).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    };
    let Ok(head) = std::str::from_utf8(&buffer[..end]) else {
        return Ok(Err(BAD));
    };
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let method = first.next().unwrap_or_default().to_owned();
    let path = first.next().unwrap_or_default().to_owned();
    let mut length = 0;
    let mut token = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let Ok(value) = value.parse::<usize>() else {
                return Ok(Err(BAD));
            };
            length = value;
        } else if name.eq_ignore_ascii_case("authorization") {
            token = value.strip_prefix("Bearer ");
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Ok(Err("411 Length Required"));
        }
    }
    let Some(tools) = token.and_then(|token| lock(keys).get(token).cloned()) else {
        return Ok(Err("401 Unauthorized"));
    };
    if length > MAX_BODY {
        return Ok(Err("413 Content Too Large"));
    }
    let mut body = buffer.split_off(end + 4);
    let read = body.len().min(length);
    body.resize(length, 0);
    stream.read_exact(&mut body[read..]).await?;
    Ok(Ok(Request {
        method,
        path,
        tools,
        body,
    }))
}

async fn respond(request: Request) -> (&'static str, Vec<u8>) {
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/tools") => ok(&request.tools.list()),
        ("POST", "/call") => match serde_json::from_slice::<Call>(&request.body) {
            Ok(call) => ok(&request.tools.call(&call.name, call.arguments).await),
            Err(_) => ("400 Bad Request", Vec::new()),
        },
        _ => ("404 Not Found", Vec::new()),
    }
}

fn ok(value: &impl Serialize) -> (&'static str, Vec<u8>) {
    match serde_json::to_vec(value) {
        Ok(body) => ("200 OK", body),
        Err(_) => ("500 Internal Server Error", Vec::new()),
    }
}

/// The MCP server over stdio: it has no tools of its own and forwards to the
/// daemon.
struct Proxy {
    http: reqwest::Client,
    url: String,
    token: String,
}

fn unreachable_daemon(error: reqwest::Error) -> String {
    format!(
        "niuma: the Niuma daemon is not reachable ({error}). Its tools are unavailable; end your turn."
    )
}

impl Proxy {
    /// `run` is the value of `NIUMA_RUN`.
    fn new(run: &str) -> Result<Self> {
        #[derive(Deserialize)]
        struct Run {
            url: String,
            token: String,
        }
        let Run { url, token } =
            serde_json::from_str(run).context("NIUMA_RUN is not the JSON `{url, token}`")?;
        // A proxy from the environment must not see loopback calls.
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self { http, url, token })
    }

    // No time limit: a call may run a project's checks first.
    async fn send<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, String> {
        let response = request
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(unreachable_daemon)?;
        match response.status() {
            reqwest::StatusCode::OK => response.json().await.map_err(unreachable_daemon),
            reqwest::StatusCode::UNAUTHORIZED => {
                Err("niuma: this run is over and its tools are closed. End your turn.".to_owned())
            }
            reqwest::StatusCode::PAYLOAD_TOO_LARGE => {
                Err("niuma: the arguments are over 1 MB. Send less text.".to_owned())
            }
            status => Err(format!("niuma: the daemon answered {status}")),
        }
    }
}

impl ServerHandler for Proxy {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("niuma", env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let defs: Vec<ToolDef> = self
            .send(self.http.get(format!("{}/tools", self.url)))
            .await
            .map_err(|error| ErrorData::internal_error(error, None))?;
        let tools = defs
            .into_iter()
            .map(|def| {
                let schema = match def.schema {
                    Value::Object(schema) => schema,
                    _ => serde_json::Map::new(),
                };
                McpTool::new(def.name, def.description, schema)
            })
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let call = Call {
            name: request.name,
            arguments: Value::Object(request.arguments.unwrap_or_default()),
        };
        let answer: Result<Result<String, String>, String> = self
            .send(self.http.post(format!("{}/call", self.url)).json(&call))
            .await;
        let result = match answer.and_then(std::convert::identity) {
            Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
            Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
        };
        Ok(result.into())
    }
}

/// `niumad mcp`: serves the run named by `NIUMA_RUN` until the runtime closes
/// stdin.
pub fn serve_stdio() -> Result<()> {
    let run = std::env::var("NIUMA_RUN")
        .context("NIUMA_RUN is not set: the daemon starts `niumad mcp` inside a run")?;
    let proxy = Proxy::new(&run)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let served = runtime.block_on(async {
        proxy
            .serve(rmcp::transport::stdio())
            .await?
            .waiting()
            .await?;
        anyhow::Ok(())
    });
    // A read of stdin that is still blocked cannot be cancelled.
    runtime.shutdown_background();
    served
}

/// Whether the daemon can act on a result; the error says how to fix it.
pub fn check_result(result: &RunResult, now: Timestamp) -> Result<(), String> {
    let blank = |text: &str| text.trim().is_empty();
    if blank(&result.summary) {
        return Err("`summary` is empty: say in a few sentences what you did and found".into());
    }
    match result.status {
        RunStatus::NeedsDecision => {
            if result.question.as_deref().is_none_or(blank) {
                return Err("needs_decision needs a `question` the owner can answer".into());
            }
            let count = result.options.len();
            if !(2..=9).contains(&count) || result.options.iter().any(|option| blank(option)) {
                return Err(format!(
                    "needs_decision needs 2 to 9 `options`, each with text; got {count}"
                ));
            }
            let Some(recommendation) = &result.recommendation else {
                return Err(
                    "needs_decision needs a `recommendation`: copy the option you would pick"
                        .into(),
                );
            };
            if !result.options.contains(recommendation) {
                return Err(format!(
                    "`recommendation` must be one of `options`, copied exactly; `{recommendation}` is not"
                ));
            }
        }
        RunStatus::Waiting => {
            let Some(wait) = &result.wait else {
                return Err(
                    "waiting needs `wait` with `reason`, `on`, and `until` or `check`".into(),
                );
            };
            if blank(&wait.on) {
                return Err("`wait.on` is empty: say what you are waiting for".into());
            }
            if let Some(until) = wait.until
                && until <= now
            {
                return Err(format!(
                    "`wait.until` {until} is not in the future; it is now {now}"
                ));
            }
            if wait.until.is_none() && wait.check.is_none() {
                return Err(
                    "waiting needs `wait.until` (a time to look again) or `wait.check` (a command that succeeds when the wait is over)"
                        .into(),
                );
            }
        }
        RunStatus::Delegated if result.followups.is_empty() => {
            return Err("delegated needs `followups`: the subtasks you hand over".into());
        }
        RunStatus::Delegated | RunStatus::Done | RunStatus::Failed => {}
    }
    if result
        .followups
        .iter()
        .any(|followup| blank(&followup.title))
    {
        return Err("every followup needs a `title`".into());
    }
    if let Some(check) = result.wait.as_ref().and_then(|wait| wait.check.as_deref()) {
        if blank(check) {
            return Err("`wait.check` is empty: give a command or leave it out".into());
        }
        if let Gate::Approvable(reason) | Gate::Never(reason) = gates::judge(check, None, &[]) {
            return Err(format!(
                "`wait.check` runs unattended and must only read, but {reason}"
            ));
        }
    }
    Ok(())
}

struct Finish {
    slot: Arc<Mutex<Option<RunResult>>>,
}

/// The `finish` tool: the last accepted call is left in `slot`.
pub fn finish_tool(slot: Arc<Mutex<Option<RunResult>>>) -> Box<dyn Tool> {
    Box::new(Finish { slot })
}

impl Tool for Finish {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "finish".into(),
            description: "Report how this run ended. Call it once, as your last step, then end your turn. A later call replaces an earlier one.".into(),
            schema: finish_schema(),
        }
    }

    fn call(&self, arguments: Value) -> BoxFuture<'_, Result<String, String>> {
        let outcome = serde_json::from_value::<RunResult>(arguments)
            .map_err(|error| format!("the arguments do not match the schema: {error}"))
            .and_then(|result| {
                check_result(&result, Timestamp::now())?;
                *lock(&self.slot) = Some(result);
                Ok("Recorded. End your turn now.".to_owned())
            });
        future::ready(outcome).boxed()
    }
}

fn finish_schema() -> Value {
    json!({
        "type": "object",
        "required": ["status", "summary"],
        "properties": {
            "status": {
                "type": "string",
                "enum": ["done", "needs_decision", "failed", "delegated", "waiting"],
                "description": "done: the task is complete. needs_decision: only the owner can settle something; give question, options and recommendation. failed: it cannot be done; say why in summary. delegated: the followups are subtasks and this task goes on when they are done. waiting: nothing to do until something happens; give wait."
            },
            "summary": {
                "type": "string",
                "description": "What you did and found, short and plain, in the owner's language."
            },
            "question": {
                "type": "string",
                "description": "needs_decision only: the one question for the owner."
            },
            "options": {
                "type": "array",
                "items": { "type": "string" },
                "minItems": 2,
                "maxItems": 9,
                "description": "needs_decision only: the answers the owner can pick from, 2 to 4 for a question, up to 9 for a menu of next steps."
            },
            "recommendation": {
                "type": "string",
                "description": "needs_decision only: the option you would pick, copied exactly."
            },
            "wait": {
                "type": "object",
                "required": ["reason", "on"],
                "description": "waiting only. Give until, check, or both.",
                "properties": {
                    "reason": {
                        "type": "string",
                        "enum": ["time", "ci", "person", "tasks"],
                        "description": "time: a moment. ci: checks or a deploy. person: someone has to act. tasks: other tasks."
                    },
                    "on": {
                        "type": "string",
                        "description": "What you wait for, in plain words for the owner."
                    },
                    "until": {
                        "type": "string",
                        "format": "date-time",
                        "description": "When to look again: a future time in RFC 3339, such as 2030-01-31T09:00:00Z."
                    },
                    "check": {
                        "type": "string",
                        "description": "A shell command that only reads and exits 0 once the wait is over, such as `gh pr checks 12 -R owner/repo`."
                    }
                }
            },
            "followups": {
                "type": "array",
                "description": "New tasks. Required for delegated.",
                "items": {
                    "type": "object",
                    "required": ["title"],
                    "properties": {
                        "title": { "type": "string" },
                        "body": {
                            "type": "string",
                            "description": "What to do and how to tell it is done; its reader has not seen this task."
                        },
                        "project": {
                            "type": "string",
                            "description": "The slug of the project it belongs to, when that is not this task's own."
                        },
                        "member": {
                            "type": "string",
                            "description": "The team member it is for; leave out if unsure."
                        },
                        "priority": {
                            "type": "string",
                            "enum": ["urgent", "high", "normal", "low"]
                        },
                        "requires": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Capabilities the machine must have, such as macos."
                        }
                    }
                }
            },
            "lessons": {
                "type": "array",
                "items": { "type": "string" },
                "description": "What to remember next time, one line each."
            },
            "attachments": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Paths of files in the workspace to show the owner."
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use rmcp::model::JsonObject;
    use tokio::sync::{Notify, mpsc};

    use super::*;

    struct Echo;

    impl Tool for Echo {
        fn def(&self) -> ToolDef {
            ToolDef {
                name: "echo".into(),
                description: "Says it back.".into(),
                schema: json!({"type": "object", "properties": {"text": {"type": "string"}}}),
            }
        }

        fn call(&self, arguments: Value) -> BoxFuture<'_, Result<String, String>> {
            let text = arguments["text"].as_str().map(str::to_owned);
            future::ready(text.ok_or_else(|| "no text".to_owned())).boxed()
        }
    }

    /// Stays in its call until released.
    struct Slow {
        entered: mpsc::UnboundedSender<()>,
        release: Arc<Notify>,
    }

    impl Tool for Slow {
        fn def(&self) -> ToolDef {
            ToolDef {
                name: "slow".into(),
                description: String::new(),
                schema: json!({"type": "object"}),
            }
        }

        fn call(&self, _arguments: Value) -> BoxFuture<'_, Result<String, String>> {
            async move {
                let _ = self.entered.send(());
                self.release.notified().await;
                Ok("finished".to_owned())
            }
            .boxed()
        }
    }

    fn echo_box() -> Arc<dyn Tools> {
        Arc::new(ToolBox(vec![Box::new(Echo)]))
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    async fn call(url: &str, token: &str, name: &str, arguments: Value) -> reqwest::Response {
        client()
            .post(format!("{url}/call"))
            .bearer_auth(token)
            .json(&json!({"name": name, "arguments": arguments}))
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn only_an_open_token_gets_in() {
        let loopback = Loopback::start().await.unwrap();
        let key = loopback.open(echo_box());
        let other = loopback.open(Arc::new(ToolBox(Vec::new())));
        assert_ne!(key.token, other.token);
        assert_eq!(URL_SAFE_NO_PAD.decode(&key.token).unwrap().len(), 32);

        let tools: Vec<ToolDef> = client()
            .get(format!("{}/tools", key.url))
            .bearer_auth(&key.token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(tools, [Echo.def()]);

        let answer: Result<String, String> =
            call(&key.url, &key.token, "echo", json!({"text": "hi"}))
                .await
                .json()
                .await
                .unwrap();
        assert_eq!(answer, Ok("hi".to_owned()));
        // Each token reaches its own run's tools only.
        let answer: Result<String, String> =
            call(&key.url, &other.token, "echo", json!({"text": "hi"}))
                .await
                .json()
                .await
                .unwrap();
        assert!(answer.is_err());

        assert_eq!(
            call(&key.url, "guess", "echo", json!({})).await.status(),
            401
        );
        let bare = client()
            .get(format!("{}/tools", key.url))
            .send()
            .await
            .unwrap();
        assert_eq!(bare.status(), 401);

        let (url, token) = (key.url.clone(), key.token.clone());
        drop(key);
        assert_eq!(call(&url, &token, "echo", json!({})).await.status(), 401);
    }

    #[tokio::test]
    async fn a_request_over_the_limit_is_refused() {
        let loopback = Loopback::start().await.unwrap();
        let key = loopback.open(echo_box());

        let text = "x".repeat(MAX_BODY - 100);
        let response = call(&key.url, &key.token, "echo", json!({"text": text})).await;
        assert_eq!(response.status(), 200);

        let address = key.url.strip_prefix("http://").unwrap();
        let mut stream = TcpStream::connect(address).await.unwrap();
        let head = format!(
            "POST /call HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n",
            key.token,
            MAX_BODY + 1
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 413"), "{response}");
    }

    #[tokio::test]
    async fn closing_a_key_lets_a_running_call_finish() {
        let loopback = Loopback::start().await.unwrap();
        let (entered, mut inside) = mpsc::unbounded_channel();
        let release = Arc::new(Notify::new());
        let slow = Slow {
            entered,
            release: release.clone(),
        };
        let key = loopback.open(Arc::new(ToolBox(vec![Box::new(slow)])));
        let (url, token) = (key.url.clone(), key.token.clone());

        let running = tokio::spawn({
            let (url, token) = (url.clone(), token.clone());
            async move {
                call(&url, &token, "slow", json!({}))
                    .await
                    .json::<Result<String, String>>()
                    .await
                    .unwrap()
            }
        });
        inside.recv().await.unwrap();
        drop(key);
        assert_eq!(call(&url, &token, "slow", json!({})).await.status(), 401);
        release.notify_one();
        assert_eq!(running.await.unwrap(), Ok("finished".to_owned()));
    }

    #[test]
    fn finish_is_checked() {
        let now: Timestamp = "2030-01-01T00:00:00Z".parse().unwrap();
        let later = "2030-01-02T00:00:00Z";
        let earlier = "2029-12-31T00:00:00Z";
        let decision = |options: Value, recommendation: &str| {
            json!({"status": "needs_decision", "summary": "s", "question": "q",
                   "options": options, "recommendation": recommendation})
        };
        let waiting = |wait: Value| json!({"status": "waiting", "summary": "s", "wait": wait});
        let ok = None;
        let cases = [
            (json!({"status": "done", "summary": "s"}), ok),
            (json!({"status": "failed", "summary": "s"}), ok),
            (json!({"status": "done", "summary": " "}), Some("summary")),
            (decision(json!(["a", "b"]), "b"), ok),
            (decision(json!(["a"]), "a"), Some("2 to 9")),
            (
                decision(json!(["1", "2", "3", "4", "5", "6", "7", "8", "9"]), "9"),
                ok,
            ),
            (
                decision(
                    json!(["1", "2", "3", "4", "5", "6", "7", "8", "9", "10"]),
                    "1",
                ),
                Some("2 to 9"),
            ),
            (decision(json!(["a", "b"]), "c"), Some("one of `options`")),
            (
                json!({"status": "needs_decision", "summary": "s", "question": "q", "options": ["a", "b"]}),
                Some("recommendation"),
            ),
            (
                json!({"status": "needs_decision", "summary": "s", "options": ["a", "b"], "recommendation": "a"}),
                Some("question"),
            ),
            (
                waiting(json!({"reason": "time", "on": "o", "until": later})),
                ok,
            ),
            (
                waiting(json!({"reason": "ci", "on": "o", "check": "gh pr checks 1 -R o/r"})),
                ok,
            ),
            (json!({"status": "waiting", "summary": "s"}), Some("`wait`")),
            (
                waiting(json!({"reason": "ci", "on": "o"})),
                Some("wait.until"),
            ),
            (
                waiting(json!({"reason": "time", "on": "o", "until": earlier})),
                Some("future"),
            ),
            (
                waiting(json!({"reason": "ci", "on": "o", "check": "gh pr merge 1"})),
                Some("only read"),
            ),
            (
                json!({"status": "delegated", "summary": "s", "followups": [{"title": "t"}]}),
                ok,
            ),
            (
                json!({"status": "delegated", "summary": "s"}),
                Some("followups"),
            ),
            (
                json!({"status": "delegated", "summary": "s", "followups": [{"title": ""}]}),
                Some("title"),
            ),
        ];
        for (arguments, expected) in cases {
            let result: RunResult = serde_json::from_value(arguments.clone()).unwrap();
            match (check_result(&result, now), expected) {
                (Ok(()), None) => {}
                (Err(message), Some(part)) if message.contains(part) => {}
                (outcome, _) => panic!("{arguments}: {outcome:?}, expected {expected:?}"),
            }
        }
    }

    #[tokio::test]
    async fn the_last_accepted_finish_wins() {
        let slot = Arc::new(Mutex::new(None));
        let tool = finish_tool(slot.clone());
        tool.call(json!({"status": "failed", "summary": "first"}))
            .await
            .unwrap();
        tool.call(json!({"status": "done", "summary": "second"}))
            .await
            .unwrap();
        assert!(tool.call(json!({"status": "over"})).await.is_err());
        assert!(
            tool.call(json!({"status": "delegated", "summary": "third"}))
                .await
                .is_err()
        );
        let result = lock(&slot).take().unwrap();
        assert_eq!(result.summary, "second");
        assert_eq!(result.status, RunStatus::Done);
    }

    fn arguments(value: Value) -> JsonObject {
        value.as_object().unwrap().clone()
    }

    fn text(result: &CallToolResult) -> &str {
        &result.content[0].as_text().unwrap().text
    }

    #[tokio::test]
    async fn the_stdio_server_forwards_to_the_loopback() {
        let loopback = Loopback::start().await.unwrap();
        let slot = Arc::new(Mutex::new(None));
        let tools = ToolBox(vec![Box::new(Echo), finish_tool(slot.clone())]);
        let key = loopback.open(Arc::new(tools));
        let proxy = Proxy::new(&serde_json::to_string(&key).unwrap()).unwrap();

        let (near, far) = tokio::io::duplex(1 << 16);
        let server = tokio::spawn(async move { proxy.serve(far).await.unwrap().waiting().await });
        let client = ().serve(near).await.unwrap();

        let listed = client.list_all_tools().await.unwrap();
        let names: Vec<&str> = listed.iter().map(|tool| tool.name.as_ref()).collect();
        assert_eq!(names, ["echo", "finish"]);
        assert_eq!(listed[1].input_schema.get("type"), Some(&json!("object")));

        let echo = |value| CallToolRequestParams::new("echo").with_arguments(arguments(value));
        let said = client.call_tool(echo(json!({"text": "hi"}))).await.unwrap();
        assert_eq!((said.is_error, text(&said)), (Some(false), "hi"));
        let failed = client.call_tool(echo(json!({}))).await.unwrap();
        assert_eq!((failed.is_error, text(&failed)), (Some(true), "no text"));

        let finish = CallToolRequestParams::new("finish")
            .with_arguments(arguments(json!({"status": "done", "summary": "s"})));
        client.call_tool(finish).await.unwrap();
        assert!(lock(&slot).is_some());

        drop(key);
        let closed = client.call_tool(echo(json!({"text": "hi"}))).await.unwrap();
        assert_eq!(closed.is_error, Some(true));
        assert!(text(&closed).contains("run is over"), "{}", text(&closed));

        client.cancel().await.unwrap();
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn without_a_daemon_a_call_says_so() {
        // The port is free again as soon as the listener is dropped.
        let address = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let run = json!({"url": format!("http://{address}"), "token": "t"}).to_string();
        let proxy = Proxy::new(&run).unwrap();
        let (near, far) = tokio::io::duplex(1 << 16);
        let server = tokio::spawn(async move { proxy.serve(far).await.unwrap().waiting().await });
        let client = ().serve(near).await.unwrap();

        assert!(client.list_all_tools().await.is_err());
        let result = client
            .call_tool(CallToolRequestParams::new("echo"))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        assert!(text(&result).contains("not reachable"), "{}", text(&result));

        client.cancel().await.unwrap();
        server.await.unwrap().unwrap();
    }
}
