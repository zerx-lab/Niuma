//! The `niumad` command line. Text for the owner is Chinese.

mod cloud;
mod commands;
mod daemon;
mod doctor;
mod guest;
mod init;
mod service;
mod webhook;

use std::{
    collections::BTreeSet,
    ffi::OsString,
    io::{IsTerminal as _, Write as _},
    path::PathBuf,
    process::{Command as Process, ExitCode, Stdio},
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use clap::{Args, Parser, Subcommand};
use niuma_core::Priority;
use niuma_hub::Hub;
use tracing_subscriber::EnvFilter;

use crate::{
    home::{Home, Local},
    upkeep,
};

#[derive(Parser, Debug)]
#[command(
    name = "niumad",
    version,
    about = "Niuma 的后台程序：在你自己的机器上运行一支 AI 团队"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug, PartialEq)]
enum Command {
    /// 把这台机器设为主机：部署 Worker、写配置、放好初始文件
    Init(InitArgs),
    /// 管理你账号里的 Cloudflare Worker
    Cloud {
        #[command(subcommand)]
        command: CloudCommand,
    },
    /// 把另一台机器加进团队
    Join(JoinArgs),
    /// 生成一个登录 app 用的一次性验证码
    Login,
    /// 给本机的 app 发一个会话（JSON）
    AppSession,
    /// 在前台运行后台程序
    Run,
    /// 更新到最新发布的版本，并重启正在运行的后台程序
    Update,
    /// 管理开机自启的服务
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    /// 配置 GitHub、Forgejo 等的 webhook
    Webhook {
        #[command(subcommand)]
        command: WebhookCommand,
    },
    /// 管理能通过 MCP 查看和沟通任务的外部 agent
    Guest {
        #[command(subcommand)]
        command: GuestCommand,
    },
    /// 查看和新建项目
    Project {
        #[command(subcommand)]
        command: ProjectCommand,
    },
    /// 给团队派任务
    Task {
        #[command(subcommand)]
        command: TaskCommand,
    },
    /// 休息时间开关；不带子命令时显示当前状态
    Rest {
        #[command(subcommand)]
        action: Option<RestCommand>,
        /// 输出 JSON
        #[arg(long, global = true)]
        json: bool,
    },
    /// 看团队现在在干什么
    Status {
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 逐项检查这台机器
    Doctor,
    /// The MCP server of a run; the daemon starts it.
    #[command(hide = true)]
    Mcp,
}

#[derive(Args, Debug, PartialEq)]
struct InitArgs {
    /// 登录 app 用的邮箱
    #[arg(long)]
    email: Option<String>,
    /// 团队怎么称呼你
    #[arg(long)]
    name: Option<String>,
    /// 你的 GitHub 用户名，默认取 gh 当前登录的
    #[arg(long)]
    github: Option<String>,
    /// 不提问，全部用默认值，并安装服务
    #[arg(long, short)]
    yes: bool,
    /// 接管已经部署好的 Worker
    #[arg(long, requires = "token")]
    url: Option<String>,
    /// 那个 Worker 的 HUB_TOKEN
    #[arg(long, requires = "url")]
    token: Option<String>,
    /// 发验证码邮件的 SMTP 配置（JSON）
    #[arg(long, conflicts_with = "url")]
    smtp: Option<String>,
    /// 不用 SMTP，由 Cloudflare 发验证码邮件：发件地址，域名要开启 Email Routing，登录邮箱要是已验证的目标地址
    #[arg(long, conflicts_with_all = ["url", "smtp"])]
    mail_from: Option<String>,
}

#[derive(Subcommand, Debug, PartialEq)]
enum CloudCommand {
    /// 部署或更新 Worker
    Deploy {
        /// 登录 app 用的邮箱
        #[arg(long)]
        email: Option<String>,
        /// 发验证码邮件的 SMTP 配置（JSON）
        #[arg(long)]
        smtp: Option<String>,
        /// 不用 SMTP，由 Cloudflare 发验证码邮件：发件地址，域名要开启 Email Routing，登录邮箱要是已验证的目标地址
        #[arg(long, conflicts_with = "smtp")]
        mail_from: Option<String>,
        /// 换一个新的 HUB_TOKEN（其他机器要重新加入，app 里存的密钥要重新填）
        #[arg(long)]
        rotate_token: bool,
        /// 只说明怎么用 wrangler dev 在本机跑
        #[cfg(debug_assertions)]
        #[arg(long)]
        local: bool,
    },
}

#[derive(Args, Debug, PartialEq)]
struct JoinArgs {
    /// Worker 的地址
    url: String,
    /// 登录邮箱
    #[arg(long)]
    email: Option<String>,
    /// 验证码（在主机上运行 niumad login 得到）
    #[arg(long)]
    code: Option<String>,
    /// 这台机器在团队里的名字，默认用主机名
    #[arg(long)]
    host: Option<String>,
}

#[derive(Subcommand, Debug, PartialEq, Clone, Copy)]
enum ServiceCommand {
    /// 安装并启动
    Install,
    /// 停止并删除
    Uninstall,
    /// 启动
    Start,
    /// 停止
    Stop,
    /// 是否在运行
    Status,
}

#[derive(Subcommand, Debug, PartialEq)]
enum WebhookCommand {
    /// 用 gh 给仓库建或更新 webhook，并检查 ping
    Setup {
        /// owner/repo
        #[arg(required = true)]
        repos: Vec<String>,
        /// 沿用本机保存的 secret，不生成新的
        #[arg(long)]
        keep: bool,
    },
    /// 显示 webhook 地址和手动配置方法
    Url {
        /// 生成并显示一个新的 GitHub / Forgejo secret
        #[arg(long)]
        new_secret: bool,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
enum GuestCommand {
    /// 添加一个外部 agent，显示它的 token
    Add {
        /// 小写字母、数字和短横线
        name: String,
        /// 除查看任务外还允许：steps（完整执行过程）、talk（留言、提问、提任务）、
        /// answer（回答决策卡，不能代你批准）、start（新任务不用你批准，可重开已结束的任务）
        #[arg(long, value_delimiter = ',', value_parser = ["read", "steps", "talk", "answer", "start"])]
        allow: Vec<String>,
        /// 只能看这个项目（slug），可以重复；不写是全部
        #[arg(long = "project")]
        projects: Vec<String>,
        /// 多少天后过期；不写是不过期
        #[arg(long)]
        days: Option<u32>,
    },
    /// 列出外部 agent
    List,
    /// 删除一个外部 agent，它的 token 立即失效
    Remove { name: String },
}

#[derive(Subcommand, Debug, PartialEq)]
enum ProjectCommand {
    /// 列出项目
    List {
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 新建项目
    Add {
        name: String,
        /// 项目的仓库 owner/repo，可以重复
        #[arg(long = "repo")]
        repos: Vec<String>,
        /// 项目在本机的目录
        #[arg(long)]
        folder: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
enum TaskCommand {
    /// 新建任务
    Add {
        title: String,
        /// 项目的 slug
        #[arg(long)]
        project: Option<String>,
        /// urgent、high、normal 或 low
        #[arg(long)]
        priority: Option<Priority>,
        /// 详细说明
        #[arg(long)]
        details: Option<String>,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
enum RestCommand {
    /// 现在开始休息，到明早 9 点
    Now,
    /// 现在开始休息，到指定时间（HH:MM，按你的时区）
    Until {
        #[arg(value_parser = clock)]
        time: jiff::civil::Time,
    },
    /// 现在开工
    Off,
    /// 显示当前状态
    Status,
}

fn clock(text: &str) -> Result<jiff::civil::Time, String> {
    jiff::civil::Time::strptime("%H:%M", text).map_err(|_| "时间要写成 HH:MM".to_owned())
}

#[derive(Debug, PartialEq)]
enum Invocation {
    /// `niumad gate …`: the program and its arguments, untouched.
    Gate(Vec<OsString>),
    Command(Command),
}

fn parse(mut args: Vec<OsString>) -> Result<Invocation, clap::Error> {
    // Before clap, which would take `--help` or `--version` of the gated
    // program for its own.
    if args.get(1).is_some_and(|arg| arg == "gate") {
        args.drain(..2);
        return Ok(Invocation::Gate(args));
    }
    Cli::try_parse_from(args).map(|cli| Invocation::Command(cli.command))
}

pub fn main() -> ExitCode {
    let command = match parse(std::env::args_os().collect()) {
        Ok(Invocation::Gate(args)) => return crate::gate::main(args),
        Ok(Invocation::Command(command)) => command,
        Err(error) => {
            // Nothing to do when the terminal is gone.
            let _ = error.print();
            return u8::try_from(error.exit_code()).map_or(ExitCode::FAILURE, ExitCode::from);
        }
    };
    match dispatch(command) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("错误：{error:#}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(command: Command) -> Result<ExitCode> {
    // The daemon logs to its own files as well.
    if command != Command::Run {
        tracing_subscriber::fmt()
            .with_env_filter(
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
            )
            .with_writer(std::io::stderr)
            .init();
    }
    // It builds its own runtime.
    if command == Command::Mcp {
        crate::tools::serve_stdio()?;
        return Ok(ExitCode::SUCCESS);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    if command == Command::Run {
        let again = runtime.block_on(daemon::run(Home::open()?))?;
        // Ends what is left, agents included: the next daemon starts its own.
        runtime.shutdown_timeout(Duration::from_secs(5));
        return if again {
            daemon::again()
        } else {
            Ok(ExitCode::SUCCESS)
        };
    }
    runtime.block_on(execute(command))
}

async fn update() -> Result<()> {
    let home = Home::open()?;
    let version = upkeep::install(&home, &niuma_core::Settings::default()).await?;
    println!("已更新到 {version}。");
    #[cfg(unix)]
    {
        if daemon::restart(&home)? {
            println!("后台程序正在重启，运行中的任务会在原来的 session 里接着做。");
        }
    }
    #[cfg(not(unix))]
    println!("重启后台程序后生效。");
    Ok(())
}

async fn execute(command: Command) -> Result<ExitCode> {
    match command {
        Command::Init(args) => init::init(&args).await?,
        Command::Join(args) => init::join(&args).await?,
        Command::Cloud {
            command:
                CloudCommand::Deploy {
                    email,
                    smtp,
                    mail_from,
                    rotate_token,
                    #[cfg(debug_assertions)]
                    local,
                },
        } => {
            let home = Home::open()?;
            #[cfg(debug_assertions)]
            {
                if local {
                    cloud::local_dev(&home)?;
                    return Ok(ExitCode::SUCCESS);
                }
            }
            let options = cloud::Deploy {
                email,
                smtp,
                mail_from,
                rotate_token,
            };
            cloud::deploy(&home, &options).await?;
        }
        Command::Login => commands::login().await?,
        Command::AppSession => commands::app_session().await?,
        Command::Update => update().await?,
        Command::Service { command } => return service::command(&Home::open()?, command),
        Command::Webhook { command } => return webhook::command(command).await,
        Command::Guest { command } => guest::command(command).await?,
        Command::Project { command } => commands::project(command).await?,
        Command::Task { command } => commands::task(command).await?,
        Command::Rest { action, json } => commands::rest(action, json).await?,
        Command::Status { json } => commands::status(json).await?,
        Command::Doctor => return doctor::doctor().await,
        Command::Run | Command::Mcp => unreachable!("handled by `dispatch`"),
    }
    Ok(ExitCode::SUCCESS)
}

/// This machine's configuration; it has to have joined.
fn joined(home: &Home) -> Result<Local> {
    Local::load(home)?
        .context("这台机器还没加入团队：主机运行 niumad init，其他机器运行 niumad join <url>")
}

/// The Worker with this machine's token.
fn machine(local: &Local) -> Hub {
    Hub::new(&local.hub, Some(local.token.clone())).with_host(&local.host)
}

/// Runs `work` with a client session of this machine, for the routes the app
/// uses, and signs it out again.
async fn with_session<T>(local: &Local, work: impl AsyncFnOnce(&Hub) -> Result<T>) -> Result<T> {
    let session = machine(local)
        .host_session("niumad cli")
        .await
        .with_context(|| format!("连接 Worker 失败：{}", local.hub))?;
    let client = Hub::new(&local.hub, Some(session));
    let result = work(&client).await;
    if let Err(error) = client.logout().await {
        tracing::warn!("cannot end the session: {error}");
    }
    result
}

/// The answer to `question`. Without a terminal it is the default, and
/// without a default the flag that gives it is named.
fn ask(question: &str, default: Option<&str>, flag: &str) -> Result<String> {
    let default = default.filter(|default| !default.is_empty());
    let missing = || format!("缺少{question}：用 {flag} 给出");
    if !std::io::stdin().is_terminal() {
        return default.map(str::to_owned).with_context(missing);
    }
    match default {
        Some(default) => eprint!("{question}（回车用 {default}）："),
        None => eprint!("{question}："),
    }
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    match line.trim() {
        "" => default.map(str::to_owned).with_context(missing),
        answer => Ok(answer.to_owned()),
    }
}

/// Yes or no, yes being the default. Without a terminal it is no.
fn confirm(question: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        return Ok(false);
    }
    eprint!("{question} [Y/n] ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "" | "y" | "yes"
    ))
}

/// `gh api` with these arguments and `input` on stdin; `NIUMA_GH` names
/// another program than `gh`.
fn gh_api(args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let program = std::env::var_os("NIUMA_GH").unwrap_or_else(|| "gh".into());
    let mut child = Process::new(program)
        .arg("api")
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("运行不了 gh，先装 GitHub CLI 并运行 gh auth login")?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(input)?;
    }
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "gh api {} 失败：{}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

/// Signs `gh` in with all the team needs, and adds what a login lacks.
const GH_LOGIN: &str = "gh auth login -h github.com -s workflow";
const GH_ADD_WORKFLOW: &str = "gh auth refresh -h github.com -s workflow";

/// Whether GitHub refuses this machine's pushes of commits that change
/// workflow files. An old `gh` does not say; that counts as no.
fn gh_lacks_workflow() -> bool {
    let program = std::env::var_os("NIUMA_GH").unwrap_or_else(|| "gh".into());
    Process::new(program)
        .args(["auth", "status", "--active", "--hostname", "github.com"])
        .args(["--json", "hosts"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .and_then(|output| serde_json::from_slice(&output.stdout).ok())
        .is_some_and(|status| lacks_workflow(&status))
}

fn lacks_workflow(status: &serde_json::Value) -> bool {
    status["hosts"]["github.com"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|login| login["active"] == true)
        .filter_map(|login| login["scopes"].as_str())
        // A fine-grained token has permissions, not scopes.
        .any(|scopes| {
            !scopes.is_empty() && scopes.split(',').all(|scope| scope.trim() != "workflow")
        })
}

/// `owner/name` in lowercase, as projects keep repositories.
fn repository(text: &str) -> Result<String> {
    let part = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    };
    match text.split_once('/') {
        Some((owner, name)) if part(owner) && part(name) => Ok(text.to_ascii_lowercase()),
        _ => bail!("仓库要写成 owner/repo：{text}"),
    }
}

/// This computer's name as a machine of the team: `[a-z0-9-]`.
fn machine_name() -> String {
    let name = sysinfo::System::host_name().unwrap_or_default();
    host_name(name.strip_suffix(".local").unwrap_or(&name))
}

fn host_name(text: &str) -> String {
    let mut name = String::with_capacity(text.len().min(40));
    for c in text.chars() {
        if name.len() == 40 {
            break;
        }
        if c.is_ascii_alphanumeric() {
            name.push(c.to_ascii_lowercase());
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
    }
    name.truncate(name.trim_end_matches('-').len());
    if name.is_empty() {
        name.push_str("host");
    }
    name
}

/// `base`, or `base-2`, `base-3`… when that machine exists.
fn unused_name(base: &str, taken: &BTreeSet<&str>) -> String {
    let mut name = base.to_owned();
    let mut number = 1_u32;
    while taken.contains(name.as_str()) {
        number += 1;
        name = format!("{base}-{number}");
    }
    name
}

/// The capabilities a machine starts with: its system.
fn default_caps() -> Vec<String> {
    vec![std::env::consts::OS.to_owned()]
}

/// How to get at least one runtime.
const RUNTIME_HINT: &str = "装一个并登录：
  Claude Code  npm install -g @anthropic-ai/claude-code && claude auth login
  Codex        npm install -g @openai/codex && codex login
  Oh My Pi     bun install -g @oh-my-pi/pi-coding-agent && omp login";

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;

    use super::*;

    #[test]
    fn only_an_active_login_with_scopes_can_lack_one() {
        let lacks = |logins: serde_json::Value| {
            lacks_workflow(&serde_json::json!({ "hosts": { "github.com": logins } }))
        };
        let login =
            |active: bool, scopes: &str| serde_json::json!({ "active": active, "scopes": scopes });
        assert!(lacks(serde_json::json!([login(
            true,
            "gist, read:org, repo"
        )])));
        assert!(!lacks(serde_json::json!([login(
            true,
            "gist, repo, workflow"
        )])));
        assert!(!lacks(serde_json::json!([
            login(false, "repo"),
            login(true, "repo, workflow")
        ])));
        // A fine-grained token, and nobody signed in.
        assert!(!lacks(serde_json::json!([login(true, "")])));
        assert!(!lacks(serde_json::Value::Null));
    }

    fn run(line: &[&str]) -> Result<Invocation, ErrorKind> {
        parse(line.iter().map(OsString::from).collect()).map_err(|error| error.kind())
    }

    #[test]
    fn arguments() {
        let gate = |args: &[&str]| Ok(Invocation::Gate(args.iter().map(OsString::from).collect()));
        let command = |command| Ok(Invocation::Command(command));
        let table: Vec<(&[&str], Result<Invocation, ErrorKind>)> = vec![
            (
                &["niumad", "gate", "git", "push", "--help"],
                gate(&["git", "push", "--help"]),
            ),
            (
                &["niumad", "gate", "gh", "--version"],
                gate(&["gh", "--version"]),
            ),
            (
                &["niumad", "gate", "cargo", "--", "-V"],
                gate(&["cargo", "--", "-V"]),
            ),
            (&["niumad", "gate"], gate(&[])),
            (&["niumad", "--version"], Err(ErrorKind::DisplayVersion)),
            (&["niumad", "--help"], Err(ErrorKind::DisplayHelp)),
            (&["niumad", "run"], command(Command::Run)),
            (&["niumad", "mcp"], command(Command::Mcp)),
            (&["niumad", "app-session"], command(Command::AppSession)),
            (
                &["niumad", "service", "status"],
                command(Command::Service {
                    command: ServiceCommand::Status,
                }),
            ),
            (
                &["niumad", "init", "--url", "https://x.workers.dev"],
                Err(ErrorKind::MissingRequiredArgument),
            ),
            (
                &["niumad", "webhook", "setup", "a/b", "c/d", "--keep"],
                command(Command::Webhook {
                    command: WebhookCommand::Setup {
                        repos: vec!["a/b".to_owned(), "c/d".to_owned()],
                        keep: true,
                    },
                }),
            ),
            (
                &["niumad", "webhook", "setup"],
                Err(ErrorKind::MissingRequiredArgument),
            ),
            (
                &[
                    "niumad",
                    "task",
                    "add",
                    "修登录",
                    "--project",
                    "web",
                    "--priority",
                    "high",
                ],
                command(Command::Task {
                    command: TaskCommand::Add {
                        title: "修登录".to_owned(),
                        project: Some("web".to_owned()),
                        priority: Some(Priority::High),
                        details: None,
                        json: false,
                    },
                }),
            ),
            (
                &["niumad", "task", "add", "x", "--priority", "soon"],
                Err(ErrorKind::ValueValidation),
            ),
            (
                &["niumad", "rest", "until", "08:30", "--json"],
                command(Command::Rest {
                    action: Some(RestCommand::Until {
                        time: jiff::civil::time(8, 30, 0, 0),
                    }),
                    json: true,
                }),
            ),
            (
                &["niumad", "rest"],
                command(Command::Rest {
                    action: None,
                    json: false,
                }),
            ),
            (
                &["niumad", "rest", "until", "25:00"],
                Err(ErrorKind::ValueValidation),
            ),
        ];
        for (line, expected) in table {
            assert_eq!(run(line), expected, "{line:?}");
        }
    }
}
