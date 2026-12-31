//! `niumad cloud deploy`: the Worker's sources, which `niumad` carries,
//! deployed into the owner's Cloudflare account with wrangler. After an update
//! the primary's daemon does that itself when the sources are others.

use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead as _, BufReader, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use include_dir::{Dir, include_dir};
use niuma_acp::catalog;
use niuma_core::model::Upkeep;
use niuma_hub::{Hub, newer};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ask, default_caps, machine_name};
use crate::{
    ctx::Ctx,
    home::{Home, Local, write_atomic},
    sync::sha,
    tasks::tr,
    upkeep::{self, output},
};

static SOURCES: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../../cloud/src");
const FILES: [(&str, &str); 4] = [
    (
        "wrangler.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../cloud/wrangler.toml"
        )),
    ),
    (
        "package.json",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../cloud/package.json"
        )),
    ),
    (
        "bun.lock",
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../cloud/bun.lock")),
    ),
    (
        "tsconfig.json",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../cloud/tsconfig.json"
        )),
    ),
];
/// How long a new secret may take to reach the Worker.
const READY_TRIES: u32 = 30;
const READY_GAP: Duration = Duration::from_secs(2);
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// What this machine deployed last, in `~/.niuma`.
const DEPLOYED: &str = "worker.json";
/// For each step the daemon has wrangler do.
const STEP_LIMIT: Duration = Duration::from_secs(300);
/// How often the daemon looks whether a failed deploy was made up for by hand.
const LOOK_AGAIN: Duration = Duration::from_secs(30);

/// The Worker this machine deployed last. Without it the daemon deploys none:
/// the Worker may be someone else's to update.
#[derive(Serialize, Deserialize)]
struct Deployed {
    hub: String,
    /// Of the sources.
    digest: String,
    /// The `niumad` that carried them.
    version: String,
}

impl Deployed {
    fn load(home: &Home) -> Result<Option<Self>> {
        match fs::read(home.path(DEPLOYED)) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The sources in this program are now what runs at `hub`.
    fn record(home: &Home, hub: &str) -> Result<()> {
        let deployed = Self {
            hub: hub.to_owned(),
            digest: digest(),
            version: VERSION.to_owned(),
        };
        write_atomic(&home.path(DEPLOYED), &serde_json::to_vec_pretty(&deployed)?)?;
        Ok(())
    }

    /// Whether the program of `version` carries newer sources for `hub`. An
    /// older program never takes the Worker back.
    fn outdated(&self, hub: &str, digest: &str, version: &str) -> bool {
        self.hub == hub && self.digest != digest && newer(version, &self.version)
    }
}

/// Of the Worker's sources in this program.
fn digest() -> String {
    let mut files: Vec<(&str, &[u8])> = SOURCES
        .files()
        .filter_map(|file| Some((file.path().to_str()?, file.contents())))
        .chain(FILES.map(|(name, text)| (name, text.as_bytes())))
        .collect();
    files.sort_unstable();
    let mut all = Vec::new();
    for (name, contents) in files {
        all.extend_from_slice(format!("{name}\0{}\0", contents.len()).as_bytes());
        all.extend_from_slice(contents);
    }
    sha(&all)
}

fn due(ctx: &Ctx) -> Result<bool> {
    let deployed = Deployed::load(&ctx.home)?;
    Ok(deployed.is_some_and(|last| last.outdated(&ctx.local.hub, &digest(), VERSION)))
}

/// Deploys the Worker of an updated `niumad`, once this version has reached the
/// hub and so stays. A failed deploy is tried again when the daemon starts.
pub(super) async fn keep_current(ctx: Arc<Ctx>) {
    ctx.upkeep.until_connected().await;
    match due(&ctx) {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            tracing::warn!("cannot tell which Worker is deployed: {error:#}");
            return;
        }
    }
    // A restart that is under way comes back here.
    if !ctx.upkeep.begin(Upkeep::Deploying) {
        return;
    }
    tracing::info!("deploying the Worker of {VERSION}");
    upkeep::report(&ctx).await;
    match upgrade(&ctx).await {
        Ok(()) => {
            tracing::info!("deployed the Worker");
            ctx.upkeep.set(Upkeep::Ready);
        }
        Err(error) => {
            tracing::warn!("cannot deploy the Worker: {error:#}");
            // Wrangler's own words are long; they are in the log.
            let message = error.to_string();
            ctx.upkeep.set(Upkeep::DeployFailed { message });
        }
    }
    upkeep::report(&ctx).await;
    while matches!(ctx.upkeep.view(), Upkeep::DeployFailed { .. }) {
        tokio::time::sleep(LOOK_AGAIN).await;
        if matches!(due(&ctx), Ok(false)) && ctx.upkeep.deployed_by_hand() {
            upkeep::report(&ctx).await;
        }
    }
}

/// Replaces the code of the Worker that is there. Its secrets stay, and
/// nothing is asked: the daemon has no terminal.
async fn upgrade(ctx: &Ctx) -> Result<()> {
    let settings = ctx.settings();
    let dir = unpack(&ctx.home)?;
    let (install, wrangler) = Wrangler::find(&dir)?;
    output(install.into(), STEP_LIMIT).await.with_context(|| {
        tr!(
            settings,
            "装不上 Worker 的依赖",
            "cannot install the Worker's dependencies"
        )
    })?;
    let run = |args: &[&str]| output(wrangler.command(args).into(), STEP_LIMIT);
    run(&["whoami", "--json"]).await.with_context(|| {
        tr!(
            settings,
            "没有登录 Cloudflare",
            "not signed in to Cloudflare"
        )
    })?;
    // Deploying to an account without the Worker would make a second one.
    let missing = || {
        tr!(
            settings,
            "登录的 Cloudflare 账号里找不到这个 Worker",
            "the Cloudflare account signed in to does not have this Worker"
        )
    };
    let secrets = run(SECRET_LIST).await.with_context(missing)?;
    ensure!(secret_names(&secrets)?.contains("HUB_TOKEN"), missing());
    let said = run(&["deploy"])
        .await
        .with_context(|| tr!(settings, "wrangler deploy 失败", "wrangler deploy failed"))?;
    let hub = &ctx.local.hub;
    if let Some(url) = deploy_url(&said)
        && hub.ends_with(".workers.dev")
    {
        ensure!(
            url == *hub,
            tr!(
                settings,
                "部署到了另一个 Worker：{}",
                "another Worker was deployed: {}",
                url
            )
        );
    }
    wait_ready(&ctx.local).await?;
    Deployed::record(&ctx.home, hub)
}

pub(super) struct Deploy {
    /// Who may sign in.
    pub email: Option<String>,
    /// The JSON of the `HUB_SMTP` secret.
    pub smtp: Option<String>,
    /// The sender for Cloudflare's own mail, instead of SMTP.
    pub mail_from: Option<String>,
    /// Replace `HUB_TOKEN` even when one exists.
    pub rotate_token: bool,
}

/// Deploys or updates the Worker and records its address and token in
/// `niuma.toml`; a machine without one becomes the primary.
pub(super) async fn deploy(home: &Home, options: &Deploy) -> Result<Local> {
    if let Some(smtp) = &options.smtp {
        let config: Value = serde_json::from_str(smtp).context("--smtp 要是一段 JSON")?;
        ensure!(config["host"].is_string(), "--smtp 的 JSON 里要有 \"host\"");
    }
    if let Some(from) = &options.mail_from {
        ensure!(
            from.contains('@') && !from.contains(['<', '>', ' ']),
            "--mail-from 要是一个邮箱地址，例如 niuma@example.com"
        );
    }
    let existing = Local::load(home)?;
    // Asked before the slow steps; a second deploy keeps the one it has.
    let mut email = match (&options.email, &existing) {
        (Some(email), _) => Some(email.clone()),
        (None, None) => Some(ask("登录 app 用的邮箱", None, "--email")?),
        (None, Some(_)) => None,
    };

    let dir = unpack(home)?;
    let wrangler = Wrangler::install(&dir)?;
    if !wrangler.succeeds(&["whoami", "--json"])? {
        println!("登录 Cloudflare（浏览器会打开）…");
        wrangler.interactive(&["login"])?;
    }
    println!("部署 Worker…");
    let deployed = wrangler.deploy()?;
    let secrets = wrangler.secret_names()?;

    let token = match &existing {
        Some(local) if !options.rotate_token => local.token.clone(),
        None if secrets.contains("HUB_TOKEN") && !options.rotate_token => bail!(
            "这个 Worker 已经有 HUB_TOKEN，但本机没有记录。其他机器请用 niumad join {deployed}；\
             要让本机当主机，用 niumad init --url {deployed} --token <HUB_TOKEN>；\
             token 丢了就加 --rotate-token 换一个（见 niumad cloud deploy --help）"
        ),
        _ => URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()),
    };
    if email.is_none() && !secrets.contains("HUB_OWNER_EMAIL") {
        email = Some(ask("登录 app 用的邮箱", None, "--email")?);
    }
    // A custom domain the owner uses stays.
    let url = match &existing {
        Some(local)
            if local.hub.starts_with("https://") && !local.hub.ends_with(".workers.dev") =>
        {
            local.hub.clone()
        }
        _ => deployed,
    };
    let local = match existing {
        Some(local) => Local {
            hub: url,
            token,
            ..local
        },
        None => Local {
            hub: url,
            token,
            host: machine_name(),
            primary: true,
            tag: None,
            caps: default_caps(),
        },
    };
    // Before the secrets, so a failed upload is tried again with this token.
    local.save(home)?;

    if let Some(email) = &email {
        wrangler.put_secret("HUB_OWNER_EMAIL", &email.trim().to_lowercase())?;
    }
    if let Some(smtp) = &options.smtp {
        wrangler.put_secret("HUB_SMTP", smtp)?;
    }
    if let Some(from) = &options.mail_from {
        wrangler.put_secret("HUB_MAIL_FROM", from)?;
        // The Worker prefers SMTP.
        if secrets.contains("HUB_SMTP") {
            wrangler.delete_secret("HUB_SMTP")?;
        }
    }
    // Last: until it is set the Worker says it is not set up, and `init` then
    // deploys again.
    wrangler.put_secret("HUB_TOKEN", &local.token)?;
    wait_ready(&local).await?;
    Deployed::record(home, &local.hub)?;
    println!("Worker 就绪：{}", local.hub);
    if options.smtp.is_none()
        && options.mail_from.is_none()
        && !secrets.contains("HUB_SMTP")
        && !secrets.contains("HUB_MAIL_FROM")
    {
        println!("没有配邮件发送，登录验证码在本机用 niumad login 拿。");
    }
    Ok(local)
}

/// Secrets take a moment to reach the running Worker.
async fn wait_ready(local: &Local) -> Result<()> {
    let hub = Hub::new(&local.hub, Some(local.token.clone()));
    let mut tries = 0;
    loop {
        match hub.changes(0).await {
            Ok(_) => return Ok(()),
            Err(error) if tries == READY_TRIES => {
                return Err(error).with_context(|| format!("Worker 一直连不上：{}", local.hub));
            }
            Err(error) => tracing::debug!("the Worker is not ready: {error}"),
        }
        tries += 1;
        tokio::time::sleep(READY_GAP).await;
    }
}

/// Writes the embedded sources to `~/.niuma/cloud`.
fn unpack(home: &Home) -> Result<PathBuf> {
    let dir = home.path("cloud");
    let src = dir.join("src");
    let write = || -> std::io::Result<()> {
        // A file that a new version dropped must not stay.
        match fs::remove_dir_all(&src) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        fs::create_dir_all(&src)?;
        for file in SOURCES.files() {
            fs::write(src.join(file.path()), file.contents())?;
        }
        for (name, text) in FILES {
            fs::write(dir.join(name), text)?;
        }
        Ok(())
    };
    write().with_context(|| format!("写不了 {}", dir.display()))?;
    Ok(dir)
}

const SECRET_LIST: &[&str] = &["secret", "list", "--format", "json"];

/// The names in what [`SECRET_LIST`] prints.
fn secret_names(text: &str) -> Result<BTreeSet<String>> {
    // Wrangler may print notices before the list.
    let start = text.find('[').unwrap_or(0);
    let list: Vec<Value> =
        serde_json::from_str(&text[start..]).context("看不懂 wrangler secret list 的输出")?;
    Ok(list
        .iter()
        .filter_map(|secret| secret["name"].as_str().map(str::to_owned))
        .collect())
}

/// The wrangler of the unpacked folder.
struct Wrangler {
    program: PathBuf,
    /// Arguments before wrangler's own.
    prefix: &'static [&'static str],
    dir: PathBuf,
}

impl Wrangler {
    /// Installs the Worker's dependencies.
    fn install(dir: &Path) -> Result<Self> {
        println!("安装 Worker 的依赖…");
        let (mut install, wrangler) = Self::find(dir)?;
        let status = install
            .status()
            .with_context(|| format!("运行不了 {}", install.get_program().display()))?;
        ensure!(status.success(), "安装依赖失败，见上面的输出");
        Ok(wrangler)
    }

    /// The command that installs the Worker's dependencies, with bun or else
    /// npm, and the wrangler that is there after it.
    fn find(dir: &Path) -> Result<(Command, Self)> {
        let find =
            |name: &str, windows: &str| catalog::locate(if cfg!(windows) { windows } else { name });
        let (program, args, wrangler): (_, &[&str], _) = match find("bun", "bun.exe") {
            Some(bun) => (bun.clone(), &["install"], Some(bun)),
            None => {
                let npm = find("npm", "npm.cmd")
                    .context("需要 Bun 或 Node.js（带 npm）来部署 Worker，装一个再试")?;
                (npm, &["install", "--no-audit", "--no-fund"], None)
            }
        };
        let mut install = Command::new(program);
        install
            .args(args)
            .current_dir(dir)
            .env("PATH", catalog::service_path());
        let wrangler = match wrangler {
            Some(bun) => Self {
                program: bun,
                prefix: &["run", "wrangler"],
                dir: dir.to_owned(),
            },
            None => {
                let name = if cfg!(windows) {
                    "wrangler.cmd"
                } else {
                    "wrangler"
                };
                Self {
                    program: dir.join("node_modules").join(".bin").join(name),
                    prefix: &[],
                    dir: dir.to_owned(),
                }
            }
        };
        Ok((install, wrangler))
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(self.prefix)
            .args(args)
            .current_dir(&self.dir)
            .env("PATH", catalog::service_path())
            // The output is read; colors would split the URL.
            .env("FORCE_COLOR", "0");
        command
    }

    fn succeeds(&self, args: &[&str]) -> Result<bool> {
        let output = self.command(args).stdin(Stdio::null()).output()?;
        Ok(output.status.success())
    }

    fn interactive(&self, args: &[&str]) -> Result<()> {
        let status = self.command(args).status()?;
        ensure!(status.success(), "wrangler {} 失败", args.join(" "));
        Ok(())
    }

    /// Deploys, showing wrangler's output, and returns the Worker's URL.
    fn deploy(&self) -> Result<String> {
        let mut child = self.command(&["deploy"]).stdout(Stdio::piped()).spawn()?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let mut output = String::new();
        for line in BufReader::new(stdout).lines() {
            let line = line?;
            println!("{line}");
            output.push_str(&line);
            output.push('\n');
        }
        ensure!(
            child.wait()?.success(),
            "wrangler deploy 失败，见上面的输出"
        );
        deploy_url(&output).context(
            "wrangler 的输出里没有 Worker 地址；在 Cloudflare 控制台确认 workers.dev 子域名已经注册",
        )
    }

    fn secret_names(&self) -> Result<BTreeSet<String>> {
        let output = self
            .command(SECRET_LIST)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()?;
        ensure!(output.status.success(), "wrangler secret list 失败");
        secret_names(&String::from_utf8_lossy(&output.stdout))
    }

    /// The value goes through stdin, never through arguments.
    fn put_secret(&self, name: &str, value: &str) -> Result<()> {
        let mut child = self
            .command(&["secret", "put", name])
            .stdin(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .expect("stdin is piped")
            .write_all(value.as_bytes())?;
        ensure!(child.wait()?.success(), "wrangler secret put {name} 失败");
        Ok(())
    }

    fn delete_secret(&self, name: &str) -> Result<()> {
        // Without a terminal wrangler does not ask.
        let status = self
            .command(&["secret", "delete", name])
            .stdin(Stdio::null())
            .status()?;
        ensure!(status.success(), "wrangler secret delete {name} 失败");
        Ok(())
    }
}

/// The address `wrangler deploy` printed: the `workers.dev` one among the
/// targets it lists after `Deployed … triggers`.
fn deploy_url(output: &str) -> Option<String> {
    // A warning above may link to Cloudflare's pages, so only `workers.dev`
    // counts.
    fn workers(text: &str) -> Option<&str> {
        text.split_whitespace()
            .find(|word| word.starts_with("https://") && word.ends_with(".workers.dev"))
    }
    output
        .find("Deployed ")
        .and_then(|at| workers(&output[at..]))
        .or_else(|| workers(output))
        .map(str::to_owned)
}

/// How to run the Worker on this machine instead.
#[cfg(debug_assertions)]
pub(super) fn local_dev(home: &Home) -> Result<()> {
    let dir = unpack(home)?;
    println!(
        "在本机跑 Worker：
  1. 在 {}/.dev.vars 里写：
       HUB_TOKEN=<任意长字符串>
       HUB_OWNER_EMAIL=<你的邮箱>
  2. cd {} && bun install && bun run wrangler dev
  3. niumad init --url http://127.0.0.1:8787 --token <上面的 HUB_TOKEN>",
        dir.display(),
        dir.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_newer_program_replaces_the_worker_it_deployed() {
        let last = Deployed {
            hub: "https://niuma.a.workers.dev".to_owned(),
            digest: "old".to_owned(),
            version: "0.2.0".to_owned(),
        };
        let hub = last.hub.as_str();
        assert!(last.outdated(hub, "new", "0.3.0"));
        assert!(!last.outdated(hub, "old", "0.3.0"));
        assert!(!last.outdated(hub, "new", "0.2.0"));
        assert!(!last.outdated(hub, "new", "0.1.0"));
        assert!(!last.outdated("https://niuma.b.workers.dev", "new", "0.3.0"));
    }

    #[test]
    fn url_of_wrangler_output() {
        let output = "\
 ⛅️ wrangler 4.177.0
───────────────────
Total Upload: 118.42 KiB / gzip: 27.03 KiB
Worker Startup Time: 14 ms
Your Worker has access to the following bindings:
Binding            Resource
env.HUB (Hub)      Durable Object

Uploaded niuma (4.51 sec)
Deployed niuma triggers (1.02 sec)
  https://niuma.zero-lab.workers.dev
Current Version ID: 0b5c3a53-5e0c-4d6e-9d0a-8a1c2f4b9e11
";
        assert_eq!(
            deploy_url(output).as_deref(),
            Some("https://niuma.zero-lab.workers.dev")
        );
        let warned = "▲ [WARNING] see https://developers.cloudflare.com/workers/\n\
                      Deployed niuma triggers (0.4 sec)\n  team.example.com (custom domain)\n  \
                      https://niuma.a.workers.dev\n";
        assert_eq!(
            deploy_url(warned).as_deref(),
            Some("https://niuma.a.workers.dev")
        );
        assert_eq!(deploy_url("No targets deployed for niuma (0.3 sec)"), None);
    }
}
