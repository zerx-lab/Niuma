//! `niumad doctor`: one line per part of this machine's setup, with the next
//! step for whatever fails.

use std::{fmt::Display, process::ExitCode, sync::Arc, time::Duration};

use anyhow::{Context as _, Result};
use jiff::Timestamp;
use niuma_acp::{Agent, AgentInfo, Protocol, StartOptions, catalog};
use niuma_core::{AccountState, Project, ProtocolChoice};
use niuma_hub::{Error as HubError, Hub};
use serde_json::Value;
use tokio::sync::mpsc;

use super::{GH_ADD_WORKFLOW, GH_LOGIN, RUNTIME_HINT, daemon, gh_api, gh_lacks_workflow, machine};
use crate::{
    accounts::Pick,
    ctx::Ctx,
    home::{Home, Local},
    runtimes,
};

/// Seconds the clocks may differ before it is worth a word, and before
/// sign-in codes and rest hours go wrong.
const SKEW_WARN: i64 = 60;
const SKEW_FAIL: i64 = 300;
/// An adapter is installed on first use, and `auto` may start a runtime twice.
const PROBE_LIMIT: Duration = Duration::from_secs(180);

#[derive(Default)]
struct Report {
    failed: bool,
}

impl Report {
    fn ok(&self, part: &str, detail: impl Display) {
        println!("[正常] {part}：{detail}");
    }

    fn warn(&self, part: &str, detail: impl Display, next: impl Display) {
        println!("[注意] {part}：{detail}\n       下一步：{next}");
    }

    fn fail(&mut self, part: &str, detail: impl Display, next: impl Display) {
        self.failed = true;
        println!("[失败] {part}：{detail}\n       下一步：{next}");
    }

    fn exit(&self) -> ExitCode {
        if self.failed {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        }
    }
}

pub(super) async fn doctor() -> Result<ExitCode> {
    let mut report = Report::default();
    let home = Home::open()?;
    let local = match Local::load(&home) {
        Ok(Some(local)) => local,
        Ok(None) => {
            report.fail("配置", "还没加入团队", "niumad init 或 niumad join <url>");
            return Ok(report.exit());
        }
        Err(error) => {
            report.fail("配置", format!("{error:#}"), "修好或删掉 niuma.toml");
            return Ok(report.exit());
        }
    };
    let role = if local.primary { "主机" } else { "协作机" };
    report.ok("配置", format!("{}（{role}）", local.host));

    let client = worker(&mut report, &local).await;

    if daemon::running(&home)? {
        report.ok("服务", "niumad 在运行");
    } else {
        report.fail(
            "服务",
            "niumad 没有运行",
            "niumad service install（已安装则 niumad service start）",
        );
    }

    let ctx = match Ctx::open(home, local.clone(), machine(&local)).await {
        Ok(ctx) => Some(ctx),
        Err(error) => {
            report.fail(
                "数据目录",
                format!("{error:#}"),
                "看 ~/.niuma/data 和 sync.json",
            );
            None
        }
    };
    let projects = match &client {
        Some(client) => client.projects().await.ok(),
        None => None,
    };
    let projects = projects
        .or_else(|| ctx.as_ref().map(|ctx| ctx.projects()))
        .unwrap_or_default();

    if let Some(ctx) = &ctx {
        check_runtimes(&mut report, ctx).await;
        check_accounts(&mut report, ctx);
    }
    github(&mut report, client.as_ref(), &projects).await;
    if let Some(ctx) = &ctx {
        disk(&mut report, ctx);
    }
    if let Some(client) = &client
        && let Err(error) = client.logout().await
    {
        tracing::warn!("cannot end the session: {error}");
    }
    Ok(report.exit())
}

/// Reaches the Worker and compares clocks. The client is for the app's routes.
async fn worker(report: &mut Report, local: &Local) -> Option<Hub> {
    let client = match machine(local).host_session("niumad doctor").await {
        Ok(session) => {
            report.ok("Worker", &local.hub);
            Some(Hub::new(&local.hub, Some(session)))
        }
        Err(HubError::Unauthorized) => {
            report.fail(
                "Worker",
                "token 被拒绝",
                "主机运行 niumad cloud deploy；其他机器删掉 niuma.toml 后重新 niumad join",
            );
            None
        }
        Err(error) => {
            report.fail(
                "Worker",
                format!("{}：{error}", local.hub),
                "检查网络、代理和地址，或在主机上 niumad cloud deploy",
            );
            return None;
        }
    };
    match skew(&local.hub).await {
        Ok(seconds) if seconds >= SKEW_FAIL => report.fail(
            "时钟",
            format!("和 Worker 差 {seconds} 秒"),
            "打开系统的自动对时",
        ),
        Ok(seconds) if seconds >= SKEW_WARN => report.warn(
            "时钟",
            format!("和 Worker 差 {seconds} 秒"),
            "打开系统的自动对时",
        ),
        Ok(seconds) => report.ok("时钟", format!("和 Worker 差 {seconds} 秒以内")),
        Err(error) => report.warn("时钟", format!("比不了：{error:#}"), "稍后再试"),
    }
    client
}

/// How far this clock is from the `Date` header of the Worker's answer.
async fn skew(url: &str) -> Result<i64> {
    let response = reqwest::Client::new()
        .get(url)
        .timeout(Duration::from_secs(20))
        .send()
        .await?;
    let date = response
        .headers()
        .get(reqwest::header::DATE)
        .context("Worker 的回应里没有时间")?
        .to_str()?;
    let server = jiff::fmt::rfc2822::parse(date)?.timestamp();
    Ok(Timestamp::now().duration_since(server).as_secs().abs())
}

async fn check_runtimes(report: &mut Report, ctx: &Arc<Ctx>) {
    let settings = ctx.settings();
    let ids = runtimes::available(ctx);
    let mut working = 0;
    for id in &ids {
        let name = runtimes::name(&settings, id);
        match probe(ctx, id).await {
            Ok(info) => {
                working += 1;
                report.ok(
                    &name,
                    format!("{} {}，ACP v{}", info.name, info.version, info.protocol),
                );
            }
            Err(error) => report.warn(
                &name,
                format!("启动不了：{error:#}"),
                "在终端里单独运行它，确认装好并已登录",
            ),
        }
    }
    if working == 0 {
        let detail = if ids.is_empty() {
            "没有装任何运行时"
        } else {
            "装了的运行时都启动不了"
        };
        report.fail("运行时", detail, RUNTIME_HINT);
    }
}

/// Starts the runtime and lets it initialize.
async fn probe(ctx: &Arc<Ctx>, id: &str) -> Result<AgentInfo> {
    let protocol = match ctx.settings().runtimes.get(id).map(|own| own.protocol) {
        None | Some(ProtocolChoice::Auto) => Protocol::Auto,
        Some(ProtocolChoice::V1) => Protocol::V1,
        Some(ProtocolChoice::V2) => Protocol::V2,
    };
    let env = match ctx.accounts.pick(ctx, id) {
        Pick::Use(account) => ctx.accounts.env(ctx, &account)?,
        Pick::Wait(_) => Vec::new(),
    };
    // Nothing is prompted, so nothing asks for permission.
    let (permissions, _) = mpsc::channel(1);
    let start = async {
        let launch = runtimes::launch(ctx, id).await?;
        let agent = Agent::start(StartOptions {
            launch,
            cwd: ctx.home.path("work"),
            protocol,
            path_prefix: None,
            env,
            permissions,
        })
        .await?;
        anyhow::Ok(agent)
    };
    let agent = tokio::time::timeout(PROBE_LIMIT, start)
        .await
        .context("超时")??;
    Ok(agent.info().clone())
}

fn check_accounts(report: &mut Report, ctx: &Arc<Ctx>) {
    let accounts = ctx.accounts.views(ctx);
    for account in &accounts {
        let part = format!("账号 {}/{}", account.runtime, account.id);
        match account.state {
            AccountState::Ok => report.ok(&part, "可用"),
            AccountState::Off => report.ok(&part, "已停用"),
            AccountState::Cooldown => report.warn(
                &part,
                "额度用完，正在冷却",
                "等它恢复，或在设置里再加一个账号",
            ),
            AccountState::NeedsLogin => {
                let login = catalog::runtime(&account.runtime)
                    .and_then(catalog::login_command)
                    .map_or_else(|| account.runtime.clone(), |command| command.join(" "));
                report.warn(&part, "需要重新登录", format!("运行 {login}"));
            }
        }
    }
    if !accounts.is_empty()
        && accounts
            .iter()
            .all(|account| account.state == AccountState::NeedsLogin)
    {
        report.fail("账号", "没有一个账号登录着", "按上面的提示登录");
    }
}

/// `gh`, and the webhook of every repository a project has.
async fn github(report: &mut Report, client: Option<&Hub>, projects: &[Project]) {
    let repos: Vec<&str> = projects
        .iter()
        .filter(|project| !project.archived)
        .flat_map(|project| &project.repos)
        .map(String::as_str)
        .collect();
    let program = std::env::var_os("NIUMA_GH").unwrap_or_else(|| "gh".into());
    let signed_in = std::process::Command::new(program)
        .args(["auth", "status"])
        .stdin(std::process::Stdio::null())
        .output()
        .is_ok_and(|output| output.status.success());
    if signed_in && gh_lacks_workflow() {
        report.warn(
            "gh",
            "登录缺少 workflow 权限，推送改了 .github/workflows 的提交会被 GitHub 拒绝",
            GH_ADD_WORKFLOW,
        );
    } else if signed_in {
        report.ok("gh", "已登录");
    } else if repos.is_empty() {
        report.warn("gh", "没装或没登录", format!("接仓库前运行 {GH_LOGIN}"));
    } else {
        report.fail(
            "gh",
            "没装或没登录",
            format!("装 GitHub CLI 并运行 {GH_LOGIN}"),
        );
    }

    let Some(client) = client else {
        return;
    };
    if repos.is_empty() {
        return;
    }
    let github = match client.hooks().await {
        Ok(hooks) => hooks.github,
        Err(error) => {
            report.warn("webhook", format!("查不到：{error}"), "稍后再试");
            return;
        }
    };
    if !github.configured {
        report.warn(
            "webhook",
            "还没配置",
            format!("niumad webhook setup {}", repos.join(" ")),
        );
        return;
    }
    if !signed_in {
        report.ok("webhook", "secret 已设置");
        return;
    }
    for repo in repos {
        let part = format!("webhook {repo}");
        let hooks: Result<Vec<Value>> =
            gh_api(&[&format!("repos/{repo}/hooks?per_page=100")], None)
                .and_then(|output| Ok(serde_json::from_slice(&output)?));
        match hooks {
            Ok(hooks)
                if hooks
                    .iter()
                    .any(|hook| hook["config"]["url"] == github.url.as_str()) =>
            {
                report.ok(&part, "已配置");
            }
            Ok(_) => report.warn(&part, "仓库上没有", format!("niumad webhook setup {repo}")),
            // A Forgejo repository is unknown to `gh`.
            Err(_) => report.warn(
                &part,
                "用 gh 查不到",
                "Forgejo 仓库按 niumad webhook url 的说明手动配置",
            ),
        }
    }
}

fn disk(report: &mut Report, ctx: &Arc<Ctx>) {
    let free = ctx.governor.sample().disk_free_gb;
    let limits = ctx.settings().resources;
    let detail = format!("剩余 {free:.0} GB");
    let next = "清理磁盘，或在设置里改 disk_min_gb";
    if free < limits.disk_hard_min_gb {
        report.fail("磁盘", detail, next);
    } else if free < limits.disk_min_gb {
        report.warn("磁盘", detail, next);
    } else {
        report.ok("磁盘", detail);
    }
}
