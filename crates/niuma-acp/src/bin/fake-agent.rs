//! A scriptable ACP agent for the tests of this crate and of the daemon. It
//! speaks v1 or v2 over stdio.
//!
//! Its environment:
//!
//! - `FAKE_PROTOCOLS`: `1`, `2` or `1,2` (the default).
//! - `FAKE_SCRIPT`: a JSON file holding a list of turns, each a list of steps.
//!   A session's turns take them in order; after the last it repeats. Steps:
//!   `{"message": "text"}`, `{"thought": "text"}`,
//!   `{"tool": {"title", "kind"?, "command"?, "output"?, "status"?}}`,
//!   `{"plan": [{"content", "status"?}]}`, `{"permission": {"command"}}`,
//!   `{"sleep_ms": 10}`, `{"run": {"command"}}`,
//!   `{"mcp_call": {"server", "tool", "arguments"?}}`, `{"exit": {"code"}}`,
//!   `{"error": {"message"}}`, `{"stop": {"reason"}}`.
//! - `FAKE_LOG`: gets one JSON line `{"method", "params"}` per request and
//!   notification received.
//! - `FAKE_STATE`: a folder keeping the sessions, so another process can
//!   resume them.
//! - `FAKE_AUTH`: `1` or `data` refuses sessions for lack of authentication;
//!   with `data` the methods are named only in the error.
//! - `FAKE_V1_SESSION`: which of `resume,load,close` v1 advertises (all).

use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{BufRead as _, BufReader, Write as _},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    Message(String),
    Thought(String),
    Tool(Tool),
    Plan(Vec<Entry>),
    Permission {
        command: String,
    },
    SleepMs(u64),
    Run {
        command: String,
    },
    McpCall {
        server: String,
        tool: String,
        #[serde(default)]
        arguments: Value,
    },
    Exit {
        code: i32,
    },
    Error {
        message: String,
    },
    Stop {
        reason: String,
    },
}

#[derive(Clone, Deserialize)]
struct Tool {
    title: String,
    kind: Option<String>,
    command: Option<String>,
    output: Option<String>,
    status: Option<String>,
}

#[derive(Clone, Deserialize)]
struct Entry {
    content: String,
    status: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Session {
    cwd: String,
    mcp_servers: Vec<Value>,
    mode: String,
    model: String,
    turns: usize,
    /// The `update` objects a replay sends again.
    history: Vec<Value>,
}

struct Fake {
    v1: bool,
    v2: bool,
    script: Vec<Vec<Step>>,
    log: Option<PathBuf>,
    state: Option<PathBuf>,
    auth: Option<String>,
    v1_session: String,
    /// The version agreed at initialize.
    version: AtomicU64,
    next: AtomicU64,
    out: Mutex<std::io::Stdout>,
    sessions: Mutex<HashMap<String, Session>>,
    /// Requests of ours that wait for an answer.
    waiting: Mutex<HashMap<u64, mpsc::Sender<Value>>>,
    /// The cancel flag of each session's running turn.
    cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Fake {
    fn from_env() -> Result<Self, String> {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let protocols = var("FAKE_PROTOCOLS").unwrap_or_else(|| "1,2".into());
        let script = match var("FAKE_SCRIPT") {
            Some(path) => {
                let text = fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
                serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?
            }
            None => vec![vec![Step::Message("ok".into())]],
        };
        let state = var("FAKE_STATE").map(PathBuf::from);
        if let Some(folder) = &state {
            fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        }
        Ok(Self {
            v1: protocols.split(',').any(|version| version.trim() == "1"),
            v2: protocols.split(',').any(|version| version.trim() == "2"),
            script,
            log: var("FAKE_LOG").map(PathBuf::from),
            state,
            auth: var("FAKE_AUTH"),
            v1_session: var("FAKE_V1_SESSION").unwrap_or_else(|| "resume,load,close".into()),
            version: AtomicU64::new(1),
            next: AtomicU64::new(1),
            out: Mutex::new(std::io::stdout()),
            sessions: Mutex::default(),
            waiting: Mutex::default(),
            cancels: Mutex::default(),
        })
    }

    fn send(&self, message: &Value) {
        let mut out = lock(&self.out);
        // A client that went away is seen as the end of stdin.
        let _ = writeln!(out, "{message}");
        let _ = out.flush();
    }

    fn respond(&self, id: &Value, result: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn refuse(&self, id: &Value, code: i64, message: &str, data: Option<Value>) {
        let mut error = json!({ "code": code, "message": message });
        if let Some(data) = data {
            error["data"] = data;
        }
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "error": error }));
    }

    fn update(&self, session: &str, update: &Value) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": { "sessionId": session, "update": update },
        }));
    }

    fn is_v2(&self) -> bool {
        self.version.load(Ordering::SeqCst) == 2
    }

    fn session(&self, id: &str) -> Option<Session> {
        if let Some(session) = lock(&self.sessions).get(id) {
            return Some(session.clone());
        }
        let file = self.state.as_ref()?.join(format!("{id}.json"));
        serde_json::from_str(&fs::read_to_string(file).ok()?).ok()
    }

    fn store(&self, id: &str, session: Session) {
        if let Some(folder) = &self.state
            && let Ok(text) = serde_json::to_string(&session)
            && let Err(error) = fs::write(folder.join(format!("{id}.json")), text)
        {
            eprintln!("fake agent: cannot keep {id}: {error}");
        }
        lock(&self.sessions).insert(id.to_owned(), session);
    }

    fn record(&self, method: &str, params: &Value) {
        let Some(path) = &self.log else {
            return;
        };
        let line = format!("{}\n", json!({ "method": method, "params": params }));
        let written = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| file.write_all(line.as_bytes()));
        if let Err(error) = written {
            eprintln!("fake agent: cannot log: {error}");
        }
    }

    fn receive(self: &Arc<Self>, mut message: Value) {
        let id = message["id"].take();
        let params = message["params"].take();
        let Some(method) = message["method"].as_str() else {
            // An answer to a request of ours.
            if let Some(waiting) = id.as_u64().and_then(|id| lock(&self.waiting).remove(&id)) {
                let _ = waiting.send(message);
            }
            return;
        };
        self.record(method, &params);
        if id.is_null() {
            if method == "session/cancel"
                && let Some(session) = params["sessionId"].as_str()
                && let Some(cancelled) = lock(&self.cancels).get(session)
            {
                cancelled.store(true, Ordering::SeqCst);
            }
            return;
        }
        match method {
            "initialize" => self.initialize(&id, &params),
            "session/new" => self.new_session(&id, &params),
            "session/load" | "session/resume" => self.reopen(&id, method, &params),
            "session/set_mode" | "session/set_model" | "session/set_config_option" => {
                self.set(&id, method, &params);
            }
            "session/close" => self.respond(&id, json!({})),
            "session/prompt" => {
                let session = params["sessionId"].as_str().unwrap_or_default().to_owned();
                // Registered here, so a cancel right behind the prompt finds it.
                let cancelled = Arc::new(AtomicBool::new(false));
                lock(&self.cancels).insert(session.clone(), cancelled.clone());
                let fake = self.clone();
                thread::spawn(move || fake.turn(&id, session, &params["prompt"], &cancelled));
            }
            _ => self.refuse(&id, -32601, "Method not found", None),
        }
    }

    fn auth_methods(&self) -> Value {
        if self.is_v2() {
            json!([{ "type": "agent", "methodId": "login", "name": "Log in" }])
        } else {
            json!([{ "id": "login", "name": "Log in" }])
        }
    }

    fn initialize(&self, id: &Value, params: &Value) {
        let requested = params["protocolVersion"].as_u64().unwrap_or(1);
        let version = if requested >= 2 && self.v2 {
            2
        } else if self.v1 {
            1
        } else {
            let data = json!({ "requested": requested, "supported": [2] });
            return self.refuse(id, -32022, "Unsupported protocol version", Some(data));
        };
        self.version.store(version, Ordering::SeqCst);
        let info = json!({ "name": "fake-agent", "version": "1.0.0" });
        let mut result = if version == 2 {
            json!({
                "protocolVersion": 2,
                "info": info,
                "capabilities": {
                    "session": { "prompt": { "image": {} }, "mcp": { "stdio": {}, "http": {} } },
                },
            })
        } else {
            let offers = |name: &str| self.v1_session.split(',').any(|part| part.trim() == name);
            let mut session = json!({});
            for name in ["resume", "close"] {
                if offers(name) {
                    session[name] = json!({});
                }
            }
            json!({
                "protocolVersion": 1,
                "agentInfo": info,
                "agentCapabilities": {
                    "loadSession": offers("load"),
                    "promptCapabilities": { "image": true },
                    "mcpCapabilities": { "http": true },
                    "sessionCapabilities": session,
                },
            })
        };
        if self.auth.as_deref() == Some("1") {
            result["authMethods"] = self.auth_methods();
        }
        self.respond(id, result);
    }

    /// Refuses and returns true when sessions need authentication.
    fn unauthenticated(&self, id: &Value) -> bool {
        let Some(auth) = &self.auth else {
            return false;
        };
        let data = (auth == "data").then(|| json!({ "authMethods": self.auth_methods() }));
        self.refuse(id, -32000, "Authentication required", data);
        true
    }

    /// The modes and models of a session, as the agreed version names them.
    fn options(&self, session: &Session) -> Value {
        if self.is_v2() {
            let select = |id: &str, name: &str, current: &str, values: [(&str, &str); 2]| {
                let values: Vec<Value> = values
                    .iter()
                    .map(|(value, name)| json!({ "value": value, "name": name }))
                    .collect();
                json!({
                    "configId": id,
                    "name": name,
                    "category": id,
                    "type": "select",
                    "currentValue": current,
                    "options": values,
                })
            };
            json!({ "configOptions": [
                select("mode", "Mode", &session.mode, [("default", "Default"), ("plan", "Plan")]),
                select("model", "Model", &session.model, [("fast", "Fast"), ("smart", "Smart")]),
            ] })
        } else {
            json!({
                "modes": {
                    "currentModeId": session.mode,
                    "availableModes": [
                        { "id": "default", "name": "Default" },
                        { "id": "plan", "name": "Plan" },
                    ],
                },
                "models": {
                    "currentModelId": session.model,
                    "availableModels": [
                        { "modelId": "fast", "name": "Fast" },
                        { "modelId": "smart", "name": "Smart" },
                    ],
                },
            })
        }
    }

    fn new_session(&self, id: &Value, params: &Value) {
        if self.unauthenticated(id) {
            return;
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let session_id = format!(
            "fake-{}-{nanos}-{}",
            std::process::id(),
            self.next.fetch_add(1, Ordering::SeqCst)
        );
        let session = Session {
            cwd: params["cwd"].as_str().unwrap_or(".").to_owned(),
            mcp_servers: params["mcpServers"].as_array().cloned().unwrap_or_default(),
            mode: "default".into(),
            model: "fast".into(),
            turns: 0,
            history: Vec::new(),
        };
        let mut result = self.options(&session);
        result["sessionId"] = session_id.as_str().into();
        self.store(&session_id, session);
        self.respond(id, result);
    }

    fn reopen(&self, id: &Value, method: &str, params: &Value) {
        if self.unauthenticated(id) {
            return;
        }
        let session_id = params["sessionId"].as_str().unwrap_or_default();
        let Some(mut session) = self.session(session_id) else {
            return self.refuse(id, -32002, "Session not found", None);
        };
        if let Some(servers) = params["mcpServers"].as_array() {
            session.mcp_servers.clone_from(servers);
        }
        let replay = method == "session/load" || params["replayFrom"].is_object();
        if replay {
            for update in &session.history {
                self.update(session_id, update);
            }
        }
        if self.is_v2() {
            if replay {
                self.update(session_id, &json!({ "sessionUpdate": "replay_complete" }));
            }
            let idle = json!({ "sessionUpdate": "state_update", "state": "idle" });
            self.update(session_id, &idle);
        }
        let result = self.options(&session);
        self.store(session_id, session);
        self.respond(id, result);
    }

    fn set(&self, id: &Value, method: &str, params: &Value) {
        let session_id = params["sessionId"].as_str().unwrap_or_default();
        let Some(mut session) = self.session(session_id) else {
            return self.refuse(id, -32002, "Session not found", None);
        };
        let (option, value) = match method {
            "session/set_mode" => ("mode", &params["modeId"]),
            "session/set_model" => ("model", &params["modelId"]),
            _ => (
                params["configId"].as_str().unwrap_or_default(),
                &params["value"],
            ),
        };
        let value = value.as_str().unwrap_or_default().to_owned();
        match option {
            "mode" => session.mode = value,
            "model" => session.model = value,
            _ => return self.refuse(id, -32602, "Unknown option", None),
        }
        let result = if method == "session/set_config_option" {
            self.options(&session)
        } else {
            json!({})
        };
        self.store(session_id, session);
        self.respond(id, result);
    }

    fn turn(&self, id: &Value, session_id: String, prompt: &Value, cancelled: &AtomicBool) {
        let Some(mut session) = self.session(&session_id) else {
            return self.refuse(id, -32002, "Session not found", None);
        };
        let steps = self
            .script
            .get(session.turns)
            .or_else(|| self.script.last())
            .cloned()
            .unwrap_or_default();
        session.turns += 1;
        let mut turn = Turn {
            fake: self,
            number: session.turns,
            made: 0,
            v2: self.is_v2(),
            cwd: session.cwd.clone(),
            mcp_servers: session.mcp_servers.clone(),
            history: Vec::new(),
            session: session_id,
            cancelled,
        };
        self.store(&turn.session, session);
        if turn.v2 {
            let message = format!("user-{}", turn.number);
            self.respond(id, json!({ "messageId": message }));
            turn.report(json!({
                "sessionUpdate": "user_message",
                "messageId": message,
                "content": prompt,
            }));
            turn.state(json!({ "state": "running" }));
        } else {
            // v1 keeps the prompt for replay without echoing it.
            for block in prompt.as_array().into_iter().flatten() {
                turn.history
                    .push(json!({ "sessionUpdate": "user_message_chunk", "content": block }));
            }
        }

        let mut end = Flow::Continue;
        for step in steps {
            if turn.is_cancelled() {
                break;
            }
            end = turn.step(step);
            if !matches!(end, Flow::Continue) {
                break;
            }
        }
        if let Some(mut session) = self.session(&turn.session) {
            session.history.append(&mut turn.history);
            self.store(&turn.session, session);
        }
        let reason = match end {
            _ if turn.is_cancelled() => "cancelled".to_owned(),
            Flow::Continue => "end_turn".to_owned(),
            Flow::Stop(reason) => reason,
            Flow::Fail(message) => {
                if turn.v2 {
                    turn.state(json!({
                        "state": "idle",
                        "stopReason": "error",
                        "error": { "code": -32603, "message": message },
                    }));
                } else {
                    self.refuse(id, -32603, &message, None);
                }
                return;
            }
        };
        if turn.v2 {
            turn.state(json!({ "state": "idle", "stopReason": reason }));
        } else {
            self.respond(id, json!({ "stopReason": reason }));
        }
    }
}

enum Flow {
    Continue,
    Stop(String),
    Fail(String),
}

struct Turn<'a> {
    fake: &'a Fake,
    session: String,
    number: usize,
    /// Ids handed out in this turn.
    made: usize,
    v2: bool,
    cwd: String,
    mcp_servers: Vec<Value>,
    history: Vec<Value>,
    cancelled: &'a AtomicBool,
}

impl Turn<'_> {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn id(&mut self, prefix: &str) -> String {
        self.made += 1;
        format!("{prefix}-{}-{}", self.number, self.made)
    }

    /// Sends an update that belongs to the conversation.
    fn report(&mut self, update: Value) {
        self.fake.update(&self.session, &update);
        self.history.push(update);
    }

    /// Sends a v2 `state_update`.
    fn state(&self, mut update: Value) {
        update["sessionUpdate"] = "state_update".into();
        self.fake.update(&self.session, &update);
    }

    fn say(&mut self, kind: &str, prefix: &str, text: &str) {
        let id = self.id(prefix);
        self.report(json!({
            "sessionUpdate": kind,
            "messageId": id,
            "content": { "type": "text", "text": text },
        }));
    }

    /// Announces a tool call and sets it running; returns its id.
    fn start_tool(&mut self, title: &str, kind: &str, input: Option<Value>) -> String {
        let id = self.id("call");
        let mut call = json!({
            "sessionUpdate": if self.v2 { "tool_call_update" } else { "tool_call" },
            "toolCallId": id,
            "title": title,
            "kind": kind,
            "status": "pending",
        });
        if let Some(input) = input {
            call["rawInput"] = input;
        }
        self.report(call);
        self.report(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "status": "in_progress",
        }));
        id
    }

    fn end_tool(&mut self, id: &str, output: Option<&str>, status: &str) {
        let mut update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "status": status,
        });
        if let Some(output) = output {
            let content =
                json!({ "type": "content", "content": { "type": "text", "text": output } });
            if self.v2 {
                self.report(json!({
                    "sessionUpdate": "tool_call_content_chunk",
                    "toolCallId": id,
                    "content": content,
                }));
            } else {
                update["content"] = json!([content]);
            }
        }
        self.report(update);
    }

    fn step(&mut self, step: Step) -> Flow {
        match step {
            Step::Message(text) => self.say("agent_message_chunk", "msg", &text),
            Step::Thought(text) => self.say("agent_thought_chunk", "thought", &text),
            Step::Tool(tool) => {
                let input = tool.command.map(|command| json!({ "command": command }));
                let kind = tool.kind.as_deref().unwrap_or("other");
                let id = self.start_tool(&tool.title, kind, input);
                let status = tool.status.as_deref().unwrap_or("completed");
                self.end_tool(&id, tool.output.as_deref(), status);
            }
            Step::Plan(entries) => {
                let entries: Vec<Value> = entries
                    .into_iter()
                    .map(|entry| {
                        json!({
                            "content": entry.content,
                            "priority": "medium",
                            "status": entry.status.as_deref().unwrap_or("pending"),
                        })
                    })
                    .collect();
                self.report(if self.v2 {
                    json!({
                        "sessionUpdate": "plan_update",
                        "plan": { "type": "items", "planId": "plan", "entries": entries },
                    })
                } else {
                    json!({ "sessionUpdate": "plan", "entries": entries })
                });
            }
            Step::Permission { command } => self.permission(&command),
            Step::SleepMs(millis) => {
                let until = Instant::now() + Duration::from_millis(millis);
                while !self.is_cancelled() {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    thread::sleep(left.min(Duration::from_millis(10)));
                }
            }
            Step::Run { command } => {
                let input = json!({ "command": command });
                let id = self.start_tool(&command, "execute", Some(input));
                let ran = Command::new("sh")
                    .args(["-c", &command])
                    .current_dir(&self.cwd)
                    .stdin(Stdio::null())
                    .output();
                let (output, status) = match ran {
                    Ok(ran) => {
                        let mut output = String::from_utf8_lossy(&ran.stdout).into_owned();
                        output.push_str(&String::from_utf8_lossy(&ran.stderr));
                        let status = if ran.status.success() {
                            "completed"
                        } else {
                            "failed"
                        };
                        (output, status)
                    }
                    Err(error) => (error.to_string(), "failed"),
                };
                self.end_tool(&id, Some(&output), status);
            }
            Step::McpCall {
                server,
                tool,
                arguments,
            } => {
                let title = format!("{server}.{tool}");
                let id = self.start_tool(&title, "other", Some(arguments.clone()));
                let called = self
                    .mcp_servers
                    .iter()
                    .find(|known| known["name"] == server.as_str())
                    .ok_or_else(|| format!("no MCP server `{server}`"))
                    .and_then(|known| call_mcp(known, &tool, &arguments));
                match called {
                    Ok(output) => self.end_tool(&id, Some(&output), "completed"),
                    Err(error) => self.end_tool(&id, Some(&error), "failed"),
                }
            }
            Step::Exit { code } => {
                eprintln!("fake agent: exiting with code {code}");
                std::process::exit(code);
            }
            Step::Error { message } => return Flow::Fail(message),
            Step::Stop { reason } => return Flow::Stop(reason),
        }
        Flow::Continue
    }

    fn permission(&mut self, command: &str) {
        let input = json!({ "command": command });
        let call = self.start_tool(command, "execute", Some(input));
        let id = self.fake.next.fetch_add(1, Ordering::SeqCst);
        let (answered, answer) = mpsc::channel();
        lock(&self.fake.waiting).insert(id, answered);
        let options: Vec<Value> = [
            ("allow", "Allow", "allow_once"),
            ("allow-always", "Always allow", "allow_always"),
            ("reject", "Reject", "reject_once"),
            ("reject-always", "Always reject", "reject_always"),
        ]
        .iter()
        .map(|(id, name, kind)| json!({ "optionId": id, "name": name, "kind": kind }))
        .collect();
        let params = if self.v2 {
            self.state(json!({ "state": "requires_action" }));
            json!({
                "sessionId": self.session,
                "title": format!("Run {command}?"),
                "subject": {
                    "type": "command",
                    "command": command,
                    "cwd": self.cwd,
                    "toolCallId": call,
                },
                "options": options,
            })
        } else {
            json!({
                "sessionId": self.session,
                "toolCall": { "toolCallId": call },
                "options": options,
            })
        };
        self.fake.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/request_permission",
            "params": params,
        }));
        let chosen = loop {
            match answer.recv_timeout(Duration::from_millis(10)) {
                Ok(answer) => {
                    let outcome = &answer["result"]["outcome"];
                    break outcome["optionId"].as_str().map(str::to_owned);
                }
                Err(mpsc::RecvTimeoutError::Timeout) if !self.is_cancelled() => {}
                Err(_) => break None,
            }
        };
        if self.v2 {
            self.state(json!({ "state": "running" }));
        }
        let (verdict, status) = match chosen.as_deref() {
            Some(option) if option.starts_with("allow") => ("allowed", "completed"),
            Some(_) => ("rejected", "failed"),
            None => ("cancelled", "failed"),
        };
        self.end_tool(&call, None, status);
        self.say(
            "agent_message_chunk",
            "msg",
            &format!("permission {verdict}"),
        );
    }
}

/// Calls one tool of a stdio MCP server and returns its text.
fn call_mcp(server: &Value, tool: &str, arguments: &Value) -> Result<String, String> {
    let command = server["command"].as_str().ok_or("not a stdio server")?;
    let strings = |list: &Value| -> Vec<String> {
        list.as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let env = server["env"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|pair| Some((pair["name"].as_str()?, pair["value"].as_str()?)));
    let mut child = Command::new(command)
        .args(strings(&server["args"]))
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{command}: {e}"))?;
    let mut input = child.stdin.take().ok_or("no stdin")?;
    let output = child.stdout.take().ok_or("no stdout")?;
    let mut lines = BufReader::new(output).lines();
    let mut send = |message: Value| writeln!(input, "{message}").map_err(|e| e.to_string());
    let mut answer = |id: u64| -> Result<Value, String> {
        for line in lines.by_ref() {
            let line = line.map_err(|e| e.to_string())?;
            let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message["id"] == id && message.get("method").is_none() {
                if let Some(error) = message.get("error") {
                    return Err(error["message"].as_str().unwrap_or("MCP error").to_owned());
                }
                return Ok(message["result"].take());
            }
        }
        Err("the MCP server closed".into())
    };
    let called = (|| {
        send(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "fake-agent", "version": "1.0.0" },
            },
        }))?;
        answer(1)?;
        send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))?;
        let arguments = if arguments.is_null() {
            json!({})
        } else {
            arguments.clone()
        };
        send(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": tool, "arguments": arguments },
        }))?;
        answer(2)
    })();
    // The server is ours alone and has nothing left to do.
    let _ = child.kill();
    let _ = child.wait();
    let result: Value = called?;
    let text = result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if result["isError"] == true {
        Err(text)
    } else {
        Ok(text)
    }
}

fn main() {
    let fake = match Fake::from_env() {
        Ok(fake) => Arc::new(fake),
        Err(error) => {
            eprintln!("fake agent: {error}");
            std::process::exit(2);
        }
    };
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else {
            break;
        };
        if let Ok(message) = serde_json::from_str(&line) {
            fake.receive(message);
        }
    }
}
