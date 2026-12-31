//! Flows: a routine whose script finds the work. `flows/<name>/` in the data
//! folder holds `flow.ts` and one `<stage>.md` per kind of work. The script
//! lists what there is to do, without a model; each item becomes one task with
//! the stage's instructions; and what a task may change through the script goes
//! through the `flow` tool, so the script's own rules decide it, not an agent.
//! See the Flows section of `docs/architecture.md`.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::OsString,
    fs,
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use futures_util::future::BoxFuture;
use jiff::{SignedDuration, Timestamp};
use niuma_acp::catalog;
use niuma_core::{
    doc,
    model::{EventKind, HubEvent, NewTask, Priority, Routine, Source, Task, TaskState, Trust},
    schedule::Every,
    store::Store,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{io::AsyncWriteExt as _, process::Command};

use crate::{
    ctx::Ctx,
    events,
    github::tools::{audit, secret_in},
    tasks::{self, Draft, tr},
    tools::{Tool, ToolDef},
};

const SCAN_LIMIT: Duration = Duration::from_secs(3 * 60);
/// A command may build a pull request before it merges it.
const COMMAND_LIMIT: Duration = Duration::from_secs(15 * 60);
/// An item that is still listed this long after its task ended is tried again.
const RETRY: SignedDuration = SignedDuration::from_hours(6);
/// Failed scans in a row before the owner hears of it.
const FAILURES: u32 = 3;
/// How much of a script's output is kept.
const OUTPUT: usize = 64 * 1024;
const KEY_LIMIT: usize = 200;
/// On a task: `<flow>/<stage>`.
const FLOW: &str = "flow";
/// On a task that was dropped because its item was gone, not refused.
const GONE: &str = "gone";

/// The scans of this machine.
#[derive(Default)]
pub struct Flows {
    state: Mutex<State>,
    /// One script of a flow at a time: they share its state files.
    locks: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

#[derive(Default)]
struct State {
    /// Routines to scan at the next tick, whatever their schedule.
    wanted: BTreeSet<String>,
    scanning: BTreeSet<String>,
    failures: BTreeMap<String, u32>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Flows {
    pub(crate) fn take_wanted(&self) -> BTreeSet<String> {
        std::mem::take(&mut lock(&self.state).wanted)
    }

    fn turn(&self, flow: &str) -> Arc<tokio::sync::Mutex<()>> {
        lock(&self.locks)
            .entry(flow.to_owned())
            .or_default()
            .clone()
    }
}

/// One line of what `flow.ts scan` prints.
#[derive(Clone, Debug, Deserialize)]
struct Item {
    stage: String,
    /// Names the work and the state it is in, like `12@<sha>`: the same key is
    /// the same work.
    key: String,
    title: String,
    #[serde(default)]
    details: String,
    /// Default: the project's repository, when it has one.
    #[serde(default)]
    repo: Option<String>,
    /// The branch to work on; default: a new one.
    #[serde(default)]
    branch: Option<String>,
}

/// The front matter of `<stage>.md`; its body is the instructions.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Stage {
    /// Default: the routine's member.
    member: Option<String>,
    priority: Priority,
    /// Never tried again for the same key once it is done.
    once: bool,
    heavy: bool,
    /// Needs no approval, and gets no push and no writes with `gh`.
    readonly: bool,
    /// What the task may run of the script, by first argument.
    commands: Vec<String>,
    #[serde(skip)]
    prompt: String,
}

fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn stage(store: &Store, flow: &str, name: &str) -> Result<Stage> {
    ensure!(is_name(name), "`{name}` is not a stage's name");
    let path = format!("flows/{flow}/{name}.md");
    let text = store
        .read(&path)?
        .with_context(|| format!("{path} is missing"))?;
    let (mut stage, prompt) = doc::parse::<Stage>(&text).with_context(|| path.clone())?;
    ensure!(!prompt.trim().is_empty(), "{path} has no instructions");
    stage.prompt = prompt;
    Ok(stage)
}

fn items(output: &str) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    for line in output.lines().filter(|line| !line.trim().is_empty()) {
        let item: Item =
            serde_json::from_str(line).with_context(|| format!("not an item: {line}"))?;
        ensure!(
            !item.key.trim().is_empty() && item.key.chars().count() <= KEY_LIMIT,
            "an item needs a key of up to {KEY_LIMIT} characters: {line}"
        );
        items.push(item);
    }
    Ok(items)
}

/// Something happened in `repo`: the flows that watch it look at the next
/// tick. One with a fixed hour keeps it.
pub fn wake(ctx: &Ctx, repo: &str) {
    let settings = ctx.settings();
    let projects = ctx.projects();
    let Some(project) = projects.iter().find(|project| {
        project
            .repos
            .iter()
            .any(|one| one.eq_ignore_ascii_case(repo))
    }) else {
        return;
    };
    let watching = settings.routines.iter().filter(|(_, routine)| {
        routine.flow.is_some()
            && !routine.disabled
            && routine.project.as_ref() == Some(&project.slug)
            && matches!(routine.every.parse(), Ok(Every::Interval(_)))
    });
    lock(&ctx.flows.state)
        .wanted
        .extend(watching.map(|(name, _)| name.clone()));
}

/// Leaves the list of scans, also when a scan panics.
struct Scanning {
    ctx: Arc<Ctx>,
    name: String,
}

impl Drop for Scanning {
    fn drop(&mut self) {
        lock(&self.ctx.flows.state).scanning.remove(&self.name);
    }
}

/// Scans for the routine `name` in the background. While one is under way,
/// another follows it.
pub fn scan(ctx: &Arc<Ctx>, name: &str) {
    {
        let mut state = lock(&ctx.flows.state);
        if !state.scanning.insert(name.to_owned()) {
            state.wanted.insert(name.to_owned());
            return;
        }
    }
    let scanning = Scanning {
        ctx: ctx.clone(),
        name: name.to_owned(),
    };
    tokio::spawn(async move {
        let (ctx, name) = (&scanning.ctx, &scanning.name);
        match scan_now(ctx, name).await {
            Ok(created) => {
                lock(&ctx.flows.state).failures.remove(name);
                if created > 0 {
                    ctx.nudge();
                }
            }
            Err(error) => {
                tracing::warn!(routine = name, "the scan failed: {error:#}");
                let failures = {
                    let mut state = lock(&ctx.flows.state);
                    let count = state.failures.entry(name.clone()).or_default();
                    *count += 1;
                    *count
                };
                if failures == FAILURES {
                    tell(ctx, name, &error).await;
                }
            }
        }
    });
}

async fn tell(ctx: &Ctx, name: &str, error: &anyhow::Error) {
    let settings = ctx.settings();
    let error = format!("{error:#}");
    let mut text = tr!(
        settings,
        "流程 {} 连续 {} 次查不到要做的事：{}",
        "The flow {} could not look for work {} times in a row: {}",
        name,
        FAILURES,
        error
    );
    // GitHub's words when a push changes `.github/workflows`.
    if error.contains("without `workflow` scope") {
        text.push_str(&tr!(
            settings,
            "\n\ngh 的登录缺少 workflow 权限，在 {} 上运行 `gh auth refresh -h github.com -s workflow`",
            "\n\nThe login of gh lacks the workflow scope. On {}, run `gh auth refresh -h github.com -s workflow`",
            ctx.local.host
        ));
    }
    let project = settings
        .routines
        .get(name)
        .and_then(|routine| routine.project.as_deref());
    let event = events::say(EventKind::Notice, "hub", text)
        .project(project)
        .build(ctx.now());
    ctx.post(vec![event]).await;
}

/// Runs the script and makes the tasks; returns how many are new.
async fn scan_now(ctx: &Ctx, name: &str) -> Result<usize> {
    let settings = ctx.settings();
    let routine = settings.routines.get(name).context("no such routine")?;
    let flow = routine.flow.as_deref().context("not a flow")?;
    let output = run(
        ctx,
        flow,
        &["scan".to_owned()],
        None,
        Vec::new(),
        SCAN_LIMIT,
    )
    .await?;
    let items = items(&output)?;
    let mut stages = HashMap::new();
    for item in &items {
        if !stages.contains_key(&item.stage) {
            stages.insert(item.stage.clone(), stage(ctx.store(), flow, &item.stage)?);
        }
    }
    let (tag, now) = (ctx.local.tag, ctx.now());
    ctx.edit(&format!("flow {flow}"), |store| {
        apply(store, name, routine, flow, &items, &stages, tag, now)
    })
    .await
}

/// Makes a task for each item that has none, and drops the tasks that have not
/// started and whose item is gone.
#[expect(clippy::too_many_arguments, reason = "one caller besides the tests")]
fn apply(
    store: &Store,
    name: &str,
    routine: &Routine,
    flow: &str,
    items: &[Item],
    stages: &HashMap<String, Stage>,
    tag: Option<char>,
    now: Timestamp,
) -> Result<(usize, Vec<HubEvent>)> {
    let prefix = format!("flow:{flow}/");
    let key_of = |item: &Item| format!("{prefix}{}:{}", item.stage, item.key);
    let wanted: BTreeSet<String> = items.iter().map(key_of).collect();
    // The open task of a key, else the newest closed one.
    let mut known: HashMap<String, Task> = HashMap::new();
    let mut events = Vec::new();
    for state in TaskState::ALL {
        for task in store.tasks(state)?.0 {
            let Some(key) = task.meta.thread_key.clone() else {
                continue;
            };
            if !key.starts_with(&prefix) {
                continue;
            }
            let fresh = matches!(state, TaskState::Proposed | TaskState::Inbox)
                && task.meta.session.is_none()
                && task.meta.started.is_none();
            if fresh && !wanted.contains(&key) {
                events.extend(tasks::cancel(store, &task.meta.id, false, now)?.1);
                if let Some(mut task) = store.task(&task.meta.id)? {
                    task.meta.extra.insert(GONE.to_owned(), true.into());
                    store.put_task(&task)?;
                }
                continue;
            }
            let newer = known.get(&key).is_none_or(|held| {
                (!state.closed(), task.meta.created) > (!held.state.closed(), held.meta.created)
            });
            if newer {
                known.insert(key, task);
            }
        }
    }

    let repo = store
        .projects()?
        .0
        .into_iter()
        .find(|project| Some(&project.slug) == routine.project.as_ref())
        .and_then(|project| match project.repos.as_slice() {
            [repo] => Some(repo.clone()),
            _ => None,
        });
    let mut created = 0;
    let mut made = BTreeSet::new();
    for item in items {
        let stage = stages
            .get(&item.stage)
            .with_context(|| format!("no stage `{}`", item.stage))?;
        let key = key_of(item);
        if known
            .get(&key)
            .is_some_and(|task| settled(task, stage, now))
            || !made.insert(key.clone())
        {
            continue;
        }
        let mut details = format!(
            "{}\n\n## Item\n\n`{}`: {}",
            stage.prompt.trim(),
            item.key,
            item.title
        );
        if !item.details.trim().is_empty() {
            details.push_str("\n\n");
            details.push_str(item.details.trim());
        }
        let draft = Draft {
            new: NewTask {
                title: item.title.clone(),
                details,
                project: routine.project.clone(),
                member: Some(stage.member.as_ref().unwrap_or(&routine.member).clone()),
                priority: stage.priority,
                repo: item.repo.clone().or_else(|| repo.clone()),
                ..NewTask::default()
            },
            source: Source::Routine(name.to_owned()),
            trust: Trust::Owner,
            parent: None,
            depth: 0,
            thread_key: Some(key),
            branch: item.branch.clone(),
            requires: Vec::new(),
            heavy: stage.heavy || routine.heavy,
            readonly: stage.readonly || routine.readonly || routine.auto,
        };
        let mut task = tasks::create(store, draft, tag, now)?;
        let extra = &mut task.meta.extra;
        extra.insert(FLOW.to_owned(), format!("{flow}/{}", item.stage).into());
        if stage.readonly {
            extra.insert(tasks::READONLY.to_owned(), true.into());
        }
        store.put_task(&task)?;
        created += 1;
    }
    Ok((created, events))
}

/// Whether the item needs no new task: it has an open one, the owner refused
/// it, or it was done not long ago.
fn settled(task: &Task, stage: &Stage, now: Timestamp) -> bool {
    let meta = &task.meta;
    match task.state {
        TaskState::Rejected => !meta.extra.contains_key(GONE),
        TaskState::Done if stage.once => true,
        TaskState::Done | TaskState::Failed => {
            now.duration_since(meta.finished.unwrap_or(meta.updated)) < RETRY
        }
        _ => true,
    }
}

/// Runs `flow.ts` with `args` and returns what it printed. `Err` is what it
/// said when it failed.
async fn run(
    ctx: &Ctx,
    flow: &str,
    args: &[String],
    input: Option<String>,
    env: Vec<(&str, String)>,
    limit: Duration,
) -> Result<String> {
    ensure!(is_name(flow), "`{flow}` is not a flow's name");
    let turn = ctx.flows.turn(flow);
    let _turn = turn.lock().await;
    let folder = ctx.store().root().join("flows").join(flow);
    ensure!(
        folder.join("flow.ts").is_file(),
        "{} is missing",
        folder.join("flow.ts").display()
    );
    let state = ctx.home.path(&format!("flows/{flow}"));
    fs::create_dir_all(&state).with_context(|| format!("cannot create {}", state.display()))?;
    let bun = catalog::locate(if cfg!(windows) { "bun.exe" } else { "bun" })
        .context("flows need Bun (https://bun.sh)")?;
    let mut command = Command::new(bun);
    command
        .arg("flow.ts")
        .args(args)
        .current_dir(&folder)
        .env("PATH", catalog::service_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("NIUMA_DATA", ctx.store().root())
        .env("NIUMA_FLOW_STATE", &state)
        .envs(
            env.into_iter()
                .map(|(name, value)| (name, OsString::from(value))),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Its own group, so a timeout ends what the script started too.
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().context("cannot start bun")?;
    #[cfg(unix)]
    let group = child.id().and_then(|id| i32::try_from(id).ok());
    if let Some(mut stdin) = child.stdin.take() {
        // A script that does not read it closes the pipe.
        tokio::spawn(async move {
            let _ = stdin.write_all(input.unwrap_or_default().as_bytes()).await;
        });
    }
    let output = child.wait_with_output();
    tokio::pin!(output);
    let Ok(output) = tokio::time::timeout(limit, &mut output).await else {
        #[cfg(unix)]
        if let Some(group) = group {
            // SAFETY: `killpg` only sends a signal; the child is not reaped
            // yet, so its group id cannot belong to another process.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
        bail!("no answer within {} s", limit.as_secs());
    };
    let output = output?;
    let text = |bytes: &[u8]| {
        let kept = &bytes[..bytes.len().min(OUTPUT)];
        String::from_utf8_lossy(kept).trim().to_owned()
    };
    if output.status.success() {
        ensure!(output.stdout.len() <= OUTPUT, "it printed over 64 KB");
        return Ok(text(&output.stdout));
    }
    let said = [text(&output.stderr), text(&output.stdout)]
        .into_iter()
        .find(|said| !said.is_empty());
    bail!(said.unwrap_or_else(|| output.status.to_string()))
}

/// The `flow` tool of a task a flow made, when its stage names commands.
pub fn tools(ctx: &Arc<Ctx>, task: &Task) -> Vec<Box<dyn Tool>> {
    let Some((flow, name)) = task
        .meta
        .extra
        .get(FLOW)
        .and_then(Value::as_str)
        .and_then(|from| from.split_once('/'))
    else {
        return Vec::new();
    };
    match stage(ctx.store(), flow, name) {
        Ok(stage) if stage.commands.is_empty() => Vec::new(),
        Ok(stage) => vec![Box::new(FlowTool {
            ctx: ctx.clone(),
            task: task.meta.id.clone(),
            flow: flow.to_owned(),
            commands: stage.commands,
        })],
        Err(error) => {
            tracing::warn!(task = task.meta.id, "no flow tool: {error:#}");
            Vec::new()
        }
    }
}

struct FlowTool {
    ctx: Arc<Ctx>,
    task: String,
    flow: String,
    commands: Vec<String>,
}

#[derive(Deserialize)]
struct Arguments {
    args: Vec<String>,
    #[serde(default)]
    input: Option<String>,
}

impl FlowTool {
    async fn run(&self, arguments: Value) -> Result<String> {
        let Arguments { args, input } =
            serde_json::from_value(arguments).context("wrong arguments")?;
        let command = args.first().context("`args` is empty")?;
        ensure!(
            self.commands.contains(command),
            "this task may only use: {}",
            self.commands.join(", ")
        );
        let secrets = self.ctx.secrets();
        for text in args.iter().chain(&input) {
            if let Some(what) = secret_in(text, &secrets) {
                bail!("refused: the text holds {what}; remove it");
            }
        }
        let store = self.ctx.store();
        let task = store.task(&self.task)?.context("the task is gone")?;
        let key = task.meta.thread_key.as_deref().unwrap_or_default();
        let key = key.split_once(':').map_or("", |(_, key)| key);
        let item = key.split_once(':').map_or("", |(_, item)| item);
        let mut env = vec![
            ("NIUMA_TASK", self.task.clone()),
            ("NIUMA_ITEM", item.to_owned()),
        ];
        // Only the owner's yes sets it; the agent cannot claim one.
        if let Some(id) = &task.meta.gate_override
            && let Some(answer) = store.decision(id)?.and_then(|card| card.meta.answer)
        {
            env.push(("NIUMA_ANSWER", answer));
        }
        run(&self.ctx, &self.flow, &args, input, env, COMMAND_LIMIT).await
    }
}

impl Tool for FlowTool {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "flow".to_owned(),
            description: format!(
                "Run the script of the flow this task belongs to. It checks its own rules and \
                 refuses what they forbid; never do the same another way. Commands: {}",
                self.commands.join(", ")
            ),
            schema: json!({
                "type": "object",
                "properties": {
                    "args": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "The command and its arguments",
                    },
                    "input": {
                        "type": "string",
                        "description": "Text the command reads, such as a review or a comment",
                    },
                },
                "required": ["args"],
            }),
        }
    }

    fn call(&self, arguments: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let result = self
                .run(arguments.clone())
                .await
                .map_err(|error| format!("{error:#}"));
            audit(&self.ctx, &self.task, "flow", &arguments, &result);
            result
        })
    }
}

#[cfg(test)]
mod tests {
    use niuma_core::{Autonomy, model::Project};

    use super::*;
    use crate::{queue::listed, routines, testing};

    fn at(text: &str) -> Timestamp {
        text.parse().expect("test time")
    }

    const SCRIPT: &str = r#"
import { readFileSync } from "node:fs";
const [command, ...rest] = process.argv.slice(2);
if (command === "scan") console.log(readFileSync(`${process.env.NIUMA_FLOW_STATE}/items`, "utf8"));
else if (command === "fail") { console.error("rule 7 forbids it"); process.exit(1); }
else console.log([command, ...rest, await Bun.stdin.text(), process.env.NIUMA_TASK, process.env.NIUMA_ITEM, process.env.NIUMA_ANSWER ?? "no answer"].join("|"));
"#;

    /// A project `app` with the flow `prs`, scanned every 15 minutes, by day.
    async fn flow(ctx: &Arc<Ctx>, auto: bool) {
        ctx.set_now(at("2026-12-28T04:00:00Z"));
        let project: Project = serde_json::from_value(json!({
            "slug": "app", "name": "App", "repos": ["o/app"], "created": ctx.now(),
        }))
        .expect("a project");
        let mut settings = ctx.settings();
        settings.autonomy = Autonomy::Onboarding;
        settings.routines.clear();
        settings.routines.insert(
            "pull-requests".to_owned(),
            Routine {
                project: Some("app".to_owned()),
                every: "15m".to_owned(),
                member: "lead".to_owned(),
                flow: Some("prs".to_owned()),
                auto,
                ..Routine::default()
            },
        );
        ctx.edit("set up", |store| {
            store.save_settings(&settings)?;
            store.save_project(&project)?;
            for member in ["lead", "reviewer"] {
                store.put_profile(member, member, "", "")?;
            }
            store.write("flows/prs/flow.ts", SCRIPT)?;
            store.write(
                "flows/prs/review.md",
                "---\nmember: reviewer\nreadonly: true\ncommands: [\"verdict\", \"fail\"]\n---\n\nReview it.\n",
            )?;
            store.write("flows/prs/ask.md", "---\nonce: true\n---\n\nAsk the owner.\n")?;
            Ok(((), Vec::new()))
        })
        .await
        .expect("saves");
    }

    fn lists(ctx: &Ctx, items: &str) {
        let state = ctx.home.path("flows/prs");
        fs::create_dir_all(&state).expect("creates");
        fs::write(state.join("items"), items).expect("writes");
    }

    async fn scanned(ctx: &Ctx) -> usize {
        scan_now(ctx, "pull-requests").await.expect("scans")
    }

    fn tasks_in(ctx: &Ctx, state: TaskState) -> Vec<Task> {
        listed(ctx.store().tasks(state)).expect("lists")
    }

    async fn close(ctx: &Ctx, id: &str, state: TaskState) {
        let now = ctx.now();
        ctx.edit("close", |store| {
            let mut task = store.task(id)?.expect("exists");
            task.state = state;
            task.meta.finished = Some(now);
            store.put_task(&task)?;
            Ok(((), Vec::new()))
        })
        .await
        .expect("closes");
    }

    const REVIEW: &str = r#"{"stage":"review","key":"1@aa","title":"Review #1"}"#;
    const ASK: &str =
        r#"{"stage":"ask","key":"2@bb","title":"Ask about #2","details":"It is large."}"#;

    #[tokio::test]
    async fn each_item_becomes_one_task_until_it_changes() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        flow(&ctx, true).await;
        lists(&ctx, &format!("{REVIEW}\n{ASK}\n"));
        assert_eq!(scanned(&ctx).await, 2);
        assert_eq!(scanned(&ctx).await, 0, "both are open");
        let tasks = tasks_in(&ctx, TaskState::Inbox);
        let review = tasks
            .iter()
            .find(|t| t.meta.title == "Review #1")
            .expect("made");
        assert_eq!(review.meta.member, "reviewer");
        assert_eq!(review.meta.repo.as_deref(), Some("o/app"));
        assert!(tasks::reads_only(&review.meta));
        assert!(review.body.starts_with("Review it."), "{}", review.body);
        let ask = tasks
            .iter()
            .find(|t| t.meta.title == "Ask about #2")
            .expect("made");
        assert_eq!(ask.meta.member, "lead");
        assert!(ask.body.contains("It is large."));

        // A new commit: the review of the old one has not started and goes.
        lists(&ctx, &format!("{}\n{ASK}", REVIEW.replace("aa", "cc")));
        assert_eq!(scanned(&ctx).await, 1);
        assert_eq!(tasks_in(&ctx, TaskState::Rejected).len(), 1);
        // The old one is back, which is not something the owner refused.
        lists(&ctx, &format!("{REVIEW}\n{ASK}"));
        assert_eq!(scanned(&ctx).await, 1);
    }

    #[tokio::test]
    async fn an_item_left_over_is_tried_again_but_not_what_the_owner_refused() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        flow(&ctx, true).await;
        lists(&ctx, &format!("{REVIEW}\n{ASK}\n"));
        scanned(&ctx).await;
        for task in tasks_in(&ctx, TaskState::Inbox) {
            close(&ctx, &task.meta.id, TaskState::Done).await;
        }
        assert_eq!(scanned(&ctx).await, 0);
        ctx.set_now(at("2026-12-28T10:30:00Z"));
        assert_eq!(scanned(&ctx).await, 1, "`ask` is asked once");
        let again = tasks_in(&ctx, TaskState::Inbox).remove(0);
        assert_eq!(again.meta.title, "Review #1");
        close(&ctx, &again.meta.id, TaskState::Rejected).await;
        ctx.set_now(at("2026-12-29T04:00:00Z"));
        assert_eq!(scanned(&ctx).await, 0);
    }

    #[tokio::test]
    async fn only_what_reads_starts_without_the_owner() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        flow(&ctx, false).await;
        lists(&ctx, &format!("{REVIEW}\n{ASK}\n"));
        scanned(&ctx).await;
        assert_eq!(tasks_in(&ctx, TaskState::Inbox)[0].meta.title, "Review #1");
        assert_eq!(
            tasks_in(&ctx, TaskState::Proposed)[0].meta.title,
            "Ask about #2"
        );
    }

    #[tokio::test]
    async fn a_scan_that_prints_nonsense_changes_nothing() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        flow(&ctx, true).await;
        lists(&ctx, REVIEW);
        scanned(&ctx).await;
        for bad in [
            "oops",
            r#"{"stage":"review","key":"","title":"x"}"#,
            r#"{"stage":"nowhere","key":"1","title":"x"}"#,
            r#"{"stage":"../x","key":"1","title":"x"}"#,
        ] {
            lists(&ctx, bad);
            assert!(scan_now(&ctx, "pull-requests").await.is_err(), "{bad}");
        }
        assert_eq!(tasks_in(&ctx, TaskState::Inbox).len(), 1);
    }

    #[tokio::test]
    async fn a_delivery_scans_before_the_interval_is_over() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        flow(&ctx, true).await;
        lists(&ctx, REVIEW);
        let settle = async || {
            routines::run_due(&ctx).await.expect("runs");
            while !lock(&ctx.flows.state).scanning.is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tasks_in(&ctx, TaskState::Inbox).len()
        };
        assert_eq!(settle().await, 0, "a new routine waits its period");
        wake(&ctx, "someone/else");
        assert_eq!(settle().await, 0);
        wake(&ctx, "O/App");
        assert_eq!(settle().await, 1);
        // 23:30 in Shanghai: the project rests.
        ctx.set_now(at("2026-12-28T15:30:00Z"));
        lists(&ctx, &REVIEW.replace("aa", "cc"));
        wake(&ctx, "o/app");
        settle().await;
        let tasks = tasks_in(&ctx, TaskState::Inbox);
        assert!(
            tasks[0]
                .meta
                .thread_key
                .as_ref()
                .is_some_and(|key| key.ends_with("1@aa"))
        );
    }

    #[tokio::test]
    async fn the_tool_runs_only_the_stages_commands_and_knows_the_owners_answer() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        flow(&ctx, true).await;
        lists(&ctx, &format!("{REVIEW}\n{ASK}\n"));
        scanned(&ctx).await;
        let tasks = tasks_in(&ctx, TaskState::Inbox);
        let review = tasks
            .iter()
            .find(|t| t.meta.title == "Review #1")
            .expect("made");
        let ask = tasks
            .iter()
            .find(|t| t.meta.title == "Ask about #2")
            .expect("made");
        assert!(tools(&ctx, ask).is_empty(), "its stage names no command");
        let tool = tools(&ctx, review).remove(0);
        let id = &review.meta.id;
        let said = tool
            .call(json!({ "args": ["verdict", "1", "$(id)"], "input": "Fine.\n" }))
            .await;
        assert_eq!(
            said,
            Ok(format!("verdict|1|$(id)|Fine.\n|{id}|1@aa|no answer"))
        );
        let refused = tool.call(json!({ "args": ["merge", "1"] })).await;
        assert!(refused.is_err_and(|said| said.contains("may only use")));
        let failed = tool.call(json!({ "args": ["fail"] })).await;
        assert_eq!(failed, Err("rule 7 forbids it".to_owned()));
    }
}
