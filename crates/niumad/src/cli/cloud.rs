//! `niumad cloud deploy`: the Worker's sources, which `niumad` carries,
//! deployed into the owner's Cloudflare account with wrangler.

use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead as _, BufReader, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use include_dir::{Dir, include_dir};
use niuma_acp::catalog;
use niuma_hub::Hub;
use serde_json::Value;

use super::{ask, default_caps, machine_name};
use crate::home::{Home, Local};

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

pub(super) struct Deploy {
    /// Who may sign in.
    pub email: Option<String>,
    /// The JSON of the `HUB_SMTP` secret.
    pub smtp: Option<String>,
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
    // Last: until it is set the Worker says it is not set up, and `init` then
    // deploys again.
    wrangler.put_secret("HUB_TOKEN", &local.token)?;
    wait_ready(&local).await?;
    println!("Worker 就绪：{}", local.hub);
    if options.smtp.is_none() && !secrets.contains("HUB_SMTP") {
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

/// The wrangler of the unpacked folder.
struct Wrangler {
    program: PathBuf,
    /// Arguments before wrangler's own.
    prefix: &'static [&'static str],
    dir: PathBuf,
}

impl Wrangler {
    /// Installs the Worker's dependencies with bun, else npm.
    fn install(dir: &Path) -> Result<Self> {
        println!("安装 Worker 的依赖…");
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
        let status = Command::new(&program)
            .args(args)
            .current_dir(dir)
            .env("PATH", catalog::service_path())
            .status()
            .with_context(|| format!("运行不了 {}", program.display()))?;
        ensure!(status.success(), "安装依赖失败，见上面的输出");
        Ok(match wrangler {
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
        })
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
            .command(&["secret", "list", "--format", "json"])
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()?;
        ensure!(output.status.success(), "wrangler secret list 失败");
        let text = String::from_utf8_lossy(&output.stdout);
        // Wrangler may print notices before the list.
        let start = text.find('[').unwrap_or(0);
        let list: Vec<Value> =
            serde_json::from_str(&text[start..]).context("看不懂 wrangler secret list 的输出")?;
        Ok(list
            .iter()
            .filter_map(|secret| secret["name"].as_str().map(str::to_owned))
            .collect())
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
