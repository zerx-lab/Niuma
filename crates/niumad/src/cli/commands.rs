//! The small commands that go through the Worker: sign-in, projects, tasks,
//! rest hours and status.

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use jiff::{
    SignedDuration, Timestamp,
    civil::{self, Time},
    tz::TimeZone,
};
use niuma_core::{
    Hold, NewTask, Op, Priority, Project, RestMode, RestOverride, RestState, Status, TaskState,
    TaskView, WebhookPolicy, rest::state, schedule::zone, store::slugify,
};
use serde_json::json;

use super::{ProjectCommand, RestCommand, TaskCommand, joined, machine, repository, with_session};
use crate::home::Home;

/// When `rest now` ends, the app's "rest until morning".
const MORNING: Time = civil::time(9, 0, 0, 0);
/// A machine reports every five minutes.
const OFFLINE_AFTER: SignedDuration = SignedDuration::from_mins(11);

pub(super) async fn login() -> Result<()> {
    let local = joined(&Home::open()?)?;
    let code = machine(&local)
        .login_code()
        .await
        .with_context(|| format!("向 Worker 要验证码失败：{}", local.hub))?;
    println!("验证码：{code}");
    println!(
        "在 app 里填 Worker 地址 {} 和这个验证码登录，它只能用一次。",
        local.hub
    );
    Ok(())
}

pub(super) async fn app_session() -> Result<()> {
    let local = joined(&Home::open()?)?;
    let session = machine(&local)
        .host_session(&format!("app@{}", local.host))
        .await
        .with_context(|| format!("向 Worker 要会话失败：{}", local.hub))?;
    println!("{}", json!({ "url": local.hub, "session": session }));
    Ok(())
}

/// A project with the defaults, placed after the others.
pub(super) fn new_project(
    slug: String,
    name: String,
    repos: Vec<String>,
    others: &[Project],
    now: Timestamp,
) -> Project {
    Project {
        slug,
        name,
        goal: String::new(),
        color: (others.len() % 6) as u8,
        repos,
        folders: BTreeMap::new(),
        member: None,
        runtimes: Vec::new(),
        checks: Vec::new(),
        webhooks: WebhookPolicy::default(),
        rest: None,
        max_parallel: None,
        order: others
            .iter()
            .map(|project| project.order)
            .max()
            .map_or(0, |order| order.saturating_add(1)),
        archived: false,
        created: now,
    }
}

pub(super) async fn project(command: ProjectCommand) -> Result<()> {
    let local = joined(&Home::open()?)?;
    match command {
        ProjectCommand::List { json } => {
            let projects =
                with_session(&local, async |client| Ok(client.projects().await?)).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&projects)?);
                return Ok(());
            }
            if projects.is_empty() {
                println!("还没有项目。niumad project add <名称> --repo owner/repo");
            }
            for project in projects {
                let archived = if project.archived {
                    "（已归档）"
                } else {
                    ""
                };
                println!(
                    "{}  {}{archived}  {}",
                    project.slug,
                    project.name,
                    project.repos.join(" ")
                );
            }
        }
        ProjectCommand::Add {
            name,
            repos,
            folder,
        } => {
            let repos = repos
                .iter()
                .map(|repo| repository(repo))
                .collect::<Result<Vec<_>>>()?;
            let folder = folder.map(existing_folder).transpose()?;
            with_session(&local, async |client| {
                let projects = client.projects().await?;
                for repo in &repos {
                    if let Some(owner) = projects.iter().find(|other| other.repos.contains(repo)) {
                        bail!("{repo} 已经在项目 {} 里", owner.slug);
                    }
                }
                let slug = slugify(&name, &projects);
                let mut project = new_project(slug, name, repos, &projects, Timestamp::now());
                if let Some(folder) = folder {
                    project.folders.insert(local.host.clone(), folder);
                }
                client.put_project(&project).await?;
                println!("建好了项目 {}（{}）。", project.name, project.slug);
                Ok(())
            })
            .await?;
        }
    }
    Ok(())
}

/// The absolute path of a folder that is there.
fn existing_folder(folder: PathBuf) -> Result<String> {
    let path = std::path::absolute(&folder)?;
    ensure!(path.is_dir(), "没有这个目录：{}", folder.display());
    path.into_os_string()
        .into_string()
        .ok()
        .context("目录的路径不是 UTF-8")
}

pub(super) async fn task(command: TaskCommand) -> Result<()> {
    let TaskCommand::Add {
        title,
        project,
        priority,
        details,
        json,
    } = command;
    let local = joined(&Home::open()?)?;
    let queued = with_session(&local, async |client| {
        if let Some(slug) = &project {
            let projects = client.projects().await?;
            ensure!(
                projects.iter().any(|project| project.slug == *slug),
                "没有项目 {slug}，用 niumad project list 看有哪些"
            );
        }
        let new = NewTask {
            title,
            details: details.unwrap_or_default(),
            project,
            priority: priority.unwrap_or_default(),
            ..NewTask::default()
        };
        Ok(client.act(&Op::CreateTask(new)).await?)
    })
    .await?;
    if json {
        println!("{}", json!({ "host_online": queued.host_online }));
    } else if queued.host_online {
        println!("已提交，主机在线，马上处理。");
    } else {
        println!("已提交。主机现在离线，上线后处理。");
    }
    Ok(())
}

pub(super) async fn rest(action: Option<RestCommand>, json: bool) -> Result<()> {
    let local = joined(&Home::open()?)?;
    let (state, zone) = with_session(&local, async |client| {
        let mut settings = client.settings().await?;
        let zone = zone(&settings.owner.timezone);
        let now = Timestamp::now();
        let resting = |until| {
            Some(RestOverride {
                mode: RestMode::Rest,
                until,
            })
        };
        let changed = match action {
            None | Some(RestCommand::Status) => false,
            Some(RestCommand::Now) => {
                settings.rest.manual = resting(next_time(now, &zone, MORNING)?);
                true
            }
            Some(RestCommand::Until { time }) => {
                settings.rest.manual = resting(next_time(now, &zone, time)?);
                true
            }
            Some(RestCommand::Off) => {
                settings.rest.manual = None;
                let scheduled = state(&settings, None, now);
                // Inside the rest hours it takes a switch to work until they end.
                settings.rest.manual = scheduled.resting.then(|| RestOverride {
                    mode: RestMode::Work,
                    until: scheduled
                        .until
                        .filter(|&until| until != Timestamp::MAX)
                        .unwrap_or_else(|| now + SignedDuration::from_hours(24)),
                });
                true
            }
        };
        if changed {
            client.put_settings(&settings).await?;
        }
        Ok((state(&settings, None, now), zone))
    })
    .await?;
    if json {
        println!("{}", serde_json::to_string(&state)?);
    } else {
        println!("团队{}", describe_rest(&state, &zone));
    }
    Ok(())
}

/// The next time it is `at` in the owner's zone.
fn next_time(now: Timestamp, zone: &TimeZone, at: Time) -> Result<Timestamp> {
    let local = now.to_zoned_datetime(zone.clone()).datetime();
    let mut next = local.date().to_datetime(at);
    if next <= local {
        next = local.date().tomorrow()?.to_datetime(at);
    }
    Ok(zone.to_timestamp(next)?)
}

fn when(at: Timestamp, zone: &TimeZone) -> String {
    at.to_zoned_datetime(zone.clone())
        .strftime("%m-%d %H:%M")
        .to_string()
}

fn describe_rest(rest: &RestState, zone: &TimeZone) -> String {
    let until = rest.until.filter(|&until| until != Timestamp::MAX);
    let mut text = match (rest.resting, until) {
        (true, Some(until)) => format!("在休息，{} 开工", when(until, zone)),
        (true, None) => "在休息，直到你让它开工".to_owned(),
        (false, Some(until)) => format!("在工作，{} 开始休息", when(until, zone)),
        (false, None) => "在工作".to_owned(),
    };
    if rest.manual {
        text.push_str("（手动）");
    }
    text
}

pub(super) async fn status(json: bool) -> Result<()> {
    let local = joined(&Home::open()?)?;
    let (status, zone) = with_session(&local, async |client| {
        let status = client.status().await?;
        let settings = client.settings().await?;
        Ok((status, zone(&settings.owner.timezone)))
    })
    .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        print_status(&status, &zone, Timestamp::now());
    }
    Ok(())
}

fn print_status(status: &Status, zone: &TimeZone, now: Timestamp) {
    println!("团队{}", describe_rest(&status.rest, zone));
    println!("机器：");
    if status.hosts.is_empty() {
        println!("  还没有机器上报过。在机器上运行 niumad service install");
    }
    for host in &status.hosts {
        let role = if host.primary { "（主机）" } else { "" };
        let seen = if now.duration_since(host.seen) < OFFLINE_AFTER {
            "在线".to_owned()
        } else {
            format!("离线，最后在线 {}", when(host.seen, zone))
        };
        let running = if host.running.is_empty() {
            String::new()
        } else {
            format!("，在跑 {}", host.running.join("、"))
        };
        println!("  {}{role}  {seen}{running}", host.name);
    }
    let groups = [
        (TaskState::Active, "进行中"),
        (TaskState::Inbox, "排队"),
        (TaskState::Waiting, "等待中"),
        (TaskState::Blocked, "等你回答"),
        (TaskState::Proposed, "待批准"),
    ];
    for (state, heading) in groups {
        let mut tasks = status
            .tasks
            .iter()
            .filter(|task| task.state == state)
            .peekable();
        if tasks.peek().is_some() {
            println!("{heading}：");
        }
        for task in tasks {
            println!("  {}", task_line(task, zone));
        }
    }
    if !status.decisions.is_empty() {
        println!("要你决定：");
        for card in &status.decisions {
            println!("  {}  {}", card.id, card.question);
        }
    }
}

fn task_line(task: &TaskView, zone: &TimeZone) -> String {
    let mut line = format!("{}  ", task.id);
    let priority = match task.priority {
        Priority::Urgent => "[紧急] ",
        Priority::High => "[高] ",
        Priority::Normal => "",
        Priority::Low => "[低] ",
    };
    line.push_str(priority);
    line.push_str(&task.title);
    if let Some(project) = &task.project {
        line.push_str(&format!("（{project}）"));
    }
    if let Some(activity) = &task.activity {
        line.push_str(&format!(" — {}", activity.step));
    }
    if let Some(hold) = &task.hold {
        let reason = match hold {
            Hold::Rest { until } => format!("休息到 {}", when(*until, zone)),
            Hold::NoHost { needs } => format!("没有机器具备 {}", needs.join("、")),
            Hold::NoAccount { until: Some(until) } => {
                format!("账号额度用完，{} 恢复", when(*until, zone))
            }
            Hold::NoAccount { until: None } => "没有可用的账号".to_owned(),
            Hold::Retry { until } => format!("{} 重试", when(*until, zone)),
            Hold::Archived => "项目已归档".to_owned(),
            Hold::Planning => "正在安排".to_owned(),
        };
        line.push_str(&format!(" — {reason}"));
    }
    line
}
