//! The client against the scripted agent, over both protocol versions.

use std::{
    fs,
    future::Future,
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

use niuma_acp::{
    Agent, Answer, AuthMethod, Error, PermissionKind, PermissionOption, PermissionOutcome,
    PermissionRequest, PermissionTool, PlanItem, PlanPriority, PlanStatus, PromptBlock, Protocol,
    Session, SessionOptions, StartOptions, StopReason, Text, ToolKind, ToolStatus, Update,
    catalog::Launch,
};
use serde_json::{Value, json};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

const VERSIONS: [(Protocol, u16); 2] = [(Protocol::V1, 1), (Protocol::V2, 2)];

/// One scripted agent's files; the folder is also its working directory.
struct Fake {
    folder: PathBuf,
    env: Vec<(String, String)>,
}

impl Fake {
    fn new(protocols: &str, script: Value) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let folder = std::env::temp_dir().join(format!(
            "niuma-acp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&folder).expect("a temporary folder");
        fs::write(folder.join("script.json"), script.to_string()).expect("the script");
        let path = |name: &str| folder.join(name).to_string_lossy().into_owned();
        let env = vec![
            ("FAKE_PROTOCOLS".into(), protocols.into()),
            ("FAKE_SCRIPT".into(), path("script.json")),
            ("FAKE_LOG".into(), path("log.jsonl")),
            ("FAKE_STATE".into(), path("state")),
        ];
        Self { folder, env }
    }

    fn set(&mut self, key: &str, value: &str) {
        self.env.retain(|(known, _)| known != key);
        self.env.push((key.into(), value.into()));
    }

    async fn start(&self, protocol: Protocol) -> (Agent, mpsc::Receiver<PermissionRequest>) {
        let (permissions, asked) = mpsc::channel(8);
        let started = Agent::start(StartOptions {
            launch: Launch {
                program: env!("CARGO_BIN_EXE_fake-agent").into(),
                args: Vec::new(),
                env: self.env.clone(),
            },
            cwd: self.folder.clone(),
            protocol,
            path_prefix: None,
            env: Vec::new(),
            permissions,
        });
        (within(started).await.expect("the agent starts"), asked)
    }

    fn options(&self) -> SessionOptions {
        SessionOptions {
            cwd: self.folder.clone(),
            ..SessionOptions::default()
        }
    }

    async fn session(&self, agent: &Agent) -> Session {
        within(agent.new_session(self.options()))
            .await
            .expect("a session")
    }

    /// The parameters of every `method` the agent received, in order.
    fn received(&self, method: &str) -> Vec<Value> {
        fs::read_to_string(self.folder.join("log.jsonl"))
            .expect("the log")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("a JSON line"))
            .filter(|line| line["method"] == method)
            .map(|mut line| line["params"].take())
            .collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(30), future)
        .await
        .expect("done in time")
}

fn prompt() -> Vec<PromptBlock> {
    vec![PromptBlock::Text("go".into())]
}

/// Runs one turn and collects everything it reported.
async fn run(session: &Session) -> (Vec<Update>, Result<StopReason, Error>) {
    let (sender, mut receiver) = mpsc::channel(4);
    let turn = session.prompt(prompt(), sender);
    let collect = async {
        let mut updates = Vec::new();
        while let Some(update) = receiver.recv().await {
            updates.push(update);
        }
        updates
    };
    let (stop, updates) = within(async { tokio::join!(turn, collect) }).await;
    (updates, stop)
}

/// The agent's messages, put together.
fn said(updates: &[Update]) -> String {
    updates
        .iter()
        .filter_map(|update| match update {
            Update::Message {
                text: Text::Delta(text),
                ..
            } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn auto_settles_on_the_version_each_agent_speaks() {
    for (protocols, negotiated, offered) in [
        ("1", 1, &[2, 1][..]),
        ("2", 2, &[2][..]),
        ("1,2", 2, &[2][..]),
    ] {
        let fake = Fake::new(protocols, json!([[{ "message": "ok" }]]));
        let (agent, _) = fake.start(Protocol::Auto).await;
        assert_eq!(
            agent.info().protocol,
            negotiated,
            "agent speaking {protocols}"
        );
        assert_eq!(agent.info().name, "fake-agent");

        let session = fake.session(&agent).await;
        let (updates, stop) = run(&session).await;
        assert_eq!(stop.expect("a turn"), StopReason::EndTurn);
        assert_eq!(said(&updates), "ok");

        let versions: Vec<u64> = fake
            .received("initialize")
            .iter()
            .filter_map(|params| params["protocolVersion"].as_u64())
            .collect();
        assert_eq!(versions, offered, "agent speaking {protocols}");
        within(agent.shutdown()).await;
    }
}

#[tokio::test]
async fn a_turn_reports_each_tool_call_whole() {
    for (protocol, version) in VERSIONS {
        let fake = Fake::new(
            "1,2",
            json!([[
                { "thought": "hm" },
                { "tool": { "title": "List files", "kind": "execute", "command": "ls", "output": "a.txt" } },
                { "plan": [{ "content": "look", "status": "completed" }] },
                { "message": "done" },
            ]]),
        );
        let (agent, _) = fake.start(protocol).await;
        assert_eq!(agent.info().protocol, version);
        let session = fake.session(&agent).await;

        let options: Vec<(String, Option<String>, String)> = session
            .options()
            .into_iter()
            .map(|option| (option.id, option.category, option.current))
            .collect();
        let option = |id: &str, current: &str| -> (String, Option<String>, String) {
            (id.into(), Some(id.into()), current.into())
        };
        assert_eq!(
            options,
            [option("mode", "default"), option("model", "fast")]
        );

        let (updates, stop) = run(&session).await;
        assert_eq!(stop.expect("a turn"), StopReason::EndTurn);

        let tools: Vec<&Update> = updates
            .iter()
            .filter(|update| matches!(update, Update::Tool { .. }))
            .collect();
        let mut ids = Vec::new();
        let mut statuses = Vec::new();
        for tool in &tools {
            let Update::Tool {
                id,
                title,
                kind,
                status,
                raw_input,
                ..
            } = tool
            else {
                unreachable!("filtered to tools");
            };
            // The patches name only what changed.
            assert_eq!(title, "List files", "v{version}");
            assert_eq!(*kind, ToolKind::Execute, "v{version}");
            assert_eq!(*raw_input, Some(json!({ "command": "ls" })), "v{version}");
            ids.push(id);
            statuses.push(*status);
        }
        ids.dedup();
        assert_eq!(ids.len(), 1, "v{version}");
        assert_eq!(statuses.first(), Some(&ToolStatus::Pending), "v{version}");
        assert!(statuses.contains(&ToolStatus::Running), "v{version}");
        assert_eq!(statuses.last(), Some(&ToolStatus::Done), "v{version}");
        let Some(Update::Tool { output, .. }) = tools.last() else {
            panic!("no tool call in v{version}");
        };
        assert_eq!(output, "a.txt", "v{version}");

        assert!(updates.iter().any(|update| matches!(
            update,
            Update::Thought { text: Text::Delta(text), .. } if text == "hm"
        )));
        assert!(updates.contains(&Update::Plan(vec![PlanItem {
            content: "look".into(),
            priority: PlanPriority::Medium,
            status: PlanStatus::Completed,
        }])));
        assert_eq!(said(&updates), "done");
        within(agent.shutdown()).await;
    }
}

#[tokio::test]
async fn a_permission_is_allowed_or_rejected() {
    for (protocol, version) in VERSIONS {
        let fake = Fake::new(
            "1,2",
            json!([[{ "permission": { "command": "rm -rf build" } }]]),
        );
        let (agent, mut asked) = fake.start(protocol).await;
        let session = fake.session(&agent).await;
        for (answer, verdict, ended) in [
            (Answer::Allow, "permission allowed", ToolStatus::Done),
            (Answer::Reject, "permission rejected", ToolStatus::Failed),
        ] {
            let answering = async {
                let request = within(asked.recv()).await.expect("a permission request");
                assert_eq!(request.session, session.id());
                assert_eq!(request.tool.kind, ToolKind::Execute, "v{version}");
                assert_eq!(request.tool.command.as_deref(), Some("rm -rf build"));
                request.answer(answer);
            };
            let ((), (updates, stop)) = tokio::join!(answering, run(&session));
            assert_eq!(stop.expect("a turn"), StopReason::EndTurn);
            assert_eq!(said(&updates), verdict, "v{version}");
            let last = updates.iter().rev().find_map(|update| match update {
                Update::Tool { status, .. } => Some(*status),
                _ => None,
            });
            assert_eq!(last, Some(ended), "v{version}");
        }
        within(agent.shutdown()).await;
    }
}

#[test]
fn an_answer_prefers_this_time_over_always() {
    let option = |id: &str, kind| PermissionOption {
        id: id.into(),
        name: id.into(),
        kind,
    };
    let answered = |options: Vec<PermissionOption>, answer| {
        let (reply, mut decision) = oneshot::channel();
        let request = PermissionRequest {
            session: "s".into(),
            tool: PermissionTool {
                title: String::new(),
                kind: ToolKind::Execute,
                raw_input: None,
                command: None,
            },
            options,
            reply,
        };
        request.answer(answer);
        decision.try_recv().expect("an outcome")
    };
    let all = vec![
        option("always", PermissionKind::AllowAlways),
        option("once", PermissionKind::AllowOnce),
        option("never", PermissionKind::RejectAlways),
    ];
    let selected = |id: &str| PermissionOutcome::Selected(id.into());
    assert_eq!(answered(all.clone(), Answer::Allow), selected("once"));
    assert_eq!(answered(all, Answer::Reject), selected("never"));
    assert_eq!(
        answered(
            vec![option("once", PermissionKind::AllowOnce)],
            Answer::Reject
        ),
        PermissionOutcome::Cancelled
    );
}

#[tokio::test]
async fn cancel_ends_the_turn_and_withdraws_its_permission() {
    for (protocol, version) in VERSIONS {
        let fake = Fake::new(
            "1,2",
            json!([
                [{ "message": "working" }, { "sleep_ms": 60_000 }],
                [{ "permission": { "command": "make" } }],
                [{ "message": "after" }],
            ]),
        );
        let (agent, mut asked) = fake.start(protocol).await;
        let session = fake.session(&agent).await;
        // Shorter than the ten seconds after which a turn is given up, so the
        // runtime has to have settled it.
        let cancel = || async {
            timeout(Duration::from_secs(8), session.cancel())
                .await
                .expect("the runtime settles the turn")
                .expect("cancelled");
        };

        let (sender, mut receiver) = mpsc::channel(64);
        let turn = session.prompt(prompt(), sender);
        while !matches!(
            within(receiver.recv()).await.expect("an update"),
            Update::Message { .. }
        ) {}
        cancel().await;
        assert_eq!(
            within(turn).await.expect("a turn"),
            StopReason::Cancelled,
            "v{version}"
        );

        let (sender, _receiver) = mpsc::channel(64);
        let turn = session.prompt(prompt(), sender);
        let mut request = within(asked.recv()).await.expect("a permission request");
        cancel().await;
        within(request.reply.closed()).await;
        assert_eq!(
            within(turn).await.expect("a turn"),
            StopReason::Cancelled,
            "v{version}"
        );

        let (updates, stop) = run(&session).await;
        assert_eq!(stop.expect("a turn"), StopReason::EndTurn);
        assert_eq!(said(&updates), "after", "v{version}");
        assert_eq!(fake.received("session/cancel").len(), 2);
        within(agent.shutdown()).await;
    }
}

#[tokio::test]
async fn a_session_resumes_in_another_process() {
    for (protocol, version) in VERSIONS {
        let fake = Fake::new(
            "1,2",
            json!([
                [{ "message": "first" }],
                [{ "message": "second" }],
                [{ "message": "third" }],
            ]),
        );
        let (agent, _) = fake.start(protocol).await;
        let session = fake.session(&agent).await;
        let id = session.id().to_owned();
        let (updates, _) = run(&session).await;
        assert_eq!(said(&updates), "first");
        within(agent.shutdown()).await;

        let (agent, _) = fake.start(protocol).await;
        let mut session = within(agent.resume_session(&id, fake.options(), false))
            .await
            .expect("resumed");
        assert_eq!(session.id(), id);
        assert!(session.take_replay().is_empty(), "v{version}");
        let (updates, _) = run(&session).await;
        assert_eq!(said(&updates), "second", "v{version}");
        within(agent.shutdown()).await;

        let (agent, _) = fake.start(protocol).await;
        let mut session = within(agent.resume_session(&id, fake.options(), true))
            .await
            .expect("resumed");
        assert_eq!(said(&session.take_replay()), "firstsecond", "v{version}");
        assert!(session.take_replay().is_empty(), "v{version}");
        let (updates, _) = run(&session).await;
        assert_eq!(said(&updates), "third", "v{version}");

        let missing = within(agent.resume_session("missing", fake.options(), false)).await;
        assert!(
            matches!(missing, Err(Error::SessionNotFound)),
            "v{version}: {missing:?}"
        );
        within(agent.shutdown()).await;

        // v1 has a method each; v2 asks for the replay on the one.
        let loads = fake.received("session/load").len();
        let replays = fake
            .received("session/resume")
            .iter()
            .filter(|params| !params["replayFrom"].is_null())
            .count();
        let expected = if version == 1 { (1, 0) } else { (0, 1) };
        assert_eq!((loads, replays), expected, "v{version}");
    }
}

#[tokio::test]
async fn v1_resumes_with_whichever_method_is_offered() {
    let mut fake = Fake::new("1", json!([[{ "message": "first" }]]));
    let (agent, _) = fake.start(Protocol::V1).await;
    let session = fake.session(&agent).await;
    let id = session.id().to_owned();
    run(&session).await.1.expect("a turn");
    within(agent.shutdown()).await;

    // Only `session/load`: the replay it forces is not handed on.
    fake.set("FAKE_V1_SESSION", "load");
    let (agent, _) = fake.start(Protocol::V1).await;
    let mut session = within(agent.resume_session(&id, fake.options(), false))
        .await
        .expect("resumed");
    assert!(session.take_replay().is_empty());
    assert_eq!(fake.received("session/load").len(), 1);
    within(agent.shutdown()).await;

    fake.set("FAKE_V1_SESSION", "close");
    let (agent, _) = fake.start(Protocol::V1).await;
    let refused = within(agent.resume_session(&id, fake.options(), true)).await;
    assert!(matches!(refused, Err(Error::CannotResume)), "{refused:?}");
    within(agent.shutdown()).await;
}

#[tokio::test]
async fn an_agent_that_dies_mid_turn_is_reported_with_its_stderr() {
    for (protocol, version) in VERSIONS {
        let fake = Fake::new(
            "1,2",
            json!([[{ "message": "bye" }, { "exit": { "code": 3 } }]]),
        );
        let (agent, _) = fake.start(protocol).await;
        let session = fake.session(&agent).await;
        let (updates, stop) = run(&session).await;
        assert_eq!(said(&updates), "bye", "v{version}");
        let Err(Error::Closed { status, stderr }) = stop else {
            panic!("v{version}: {stop:?}");
        };
        assert_eq!(status.and_then(|status| status.code()), Some(3));
        assert!(
            stderr
                .iter()
                .any(|line| line.contains("exiting with code 3")),
            "v{version}: {stderr:?}"
        );
        let after = within(agent.new_session(fake.options())).await;
        assert!(
            matches!(after, Err(Error::Closed { .. })),
            "v{version}: {after:?}"
        );
    }
}

#[tokio::test]
async fn a_session_that_needs_authentication_names_the_methods() {
    for (protocol, version) in VERSIONS {
        // Named at initialize, or only in the error.
        for auth in ["1", "data"] {
            let mut fake = Fake::new("1,2", json!([[{ "message": "never" }]]));
            fake.set("FAKE_AUTH", auth);
            let (agent, _) = fake.start(protocol).await;
            let refused = within(agent.new_session(fake.options())).await;
            let Err(Error::AuthRequired { methods }) = refused else {
                panic!("v{version}, {auth}: {refused:?}");
            };
            assert_eq!(
                methods,
                [AuthMethod {
                    id: "login".into(),
                    name: "Log in".into(),
                    description: None,
                }],
                "v{version}, {auth}"
            );
            within(agent.shutdown()).await;
        }
    }
}
