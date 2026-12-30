//! `niumad webhook`: GitHub's webhooks through `gh api`, and how to set up
//! any other sender by hand.

use std::{fs, io::ErrorKind, process::ExitCode, time::Duration};

use anyhow::{Context as _, Result, bail};
use jiff::Timestamp;
use niuma_core::store::slugify;
use niuma_hub::{Hooks, Hub};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{WebhookCommand, confirm, gh_api, joined, repository, with_session};
use crate::home::{Home, write_atomic};

/// The events of the routing table in `docs/architecture.md`.
const EVENTS: [&str; 6] = [
    "issues",
    "issue_comment",
    "pull_request",
    "pull_request_review",
    "pull_request_review_comment",
    "workflow_run",
];
/// The secret the Worker showed once, for `--keep`.
const SAVED: &str = "webhook.json";
const PING_TRIES: u32 = 10;
const PING_GAP: Duration = Duration::from_secs(2);

#[derive(Serialize, Deserialize)]
struct Saved {
    url: String,
    secret: String,
}

pub(super) async fn command(command: WebhookCommand) -> Result<ExitCode> {
    let home = Home::open()?;
    let local = joined(&home)?;
    match command {
        WebhookCommand::Setup { repos, keep } => {
            let repos = repos
                .iter()
                .map(|repo| repository(repo))
                .collect::<Result<Vec<_>>>()?;
            with_session(&local, async |client| {
                setup(&home, client, &repos, keep).await
            })
            .await
        }
        WebhookCommand::Url { new_secret } => {
            with_session(&local, async |client| url(&home, client, new_secret).await).await?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

async fn setup(home: &Home, client: &Hub, repos: &[String], keep: bool) -> Result<ExitCode> {
    let saved = if keep {
        load(home)?.context(
            "本机没有保存 secret。去掉 --keep 生成一个新的（之前配过的仓库要一起重新 setup）",
        )?
    } else {
        if client.hooks().await?.github.configured {
            println!("生成新 secret：之前配过的仓库要一起重新 setup，否则它们的请求会被拒绝。");
        }
        new_secret(home, client).await?
    };
    let mut failed = false;
    for repo in repos {
        match install(repo, &saved).await {
            Ok(()) => println!("{repo}：webhook 已配好，ping 通过。"),
            Err(error) => {
                failed = true;
                eprintln!("{repo}：{error:#}");
            }
        }
    }
    offer_projects(client, repos).await?;
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

async fn new_secret(home: &Home, client: &Hub) -> Result<Saved> {
    let created = client.new_github_secret().await?;
    let saved = Saved {
        url: created.url,
        secret: created.secret,
    };
    write_atomic(&home.path(SAVED), &serde_json::to_vec(&saved)?).context("存不了 secret")?;
    Ok(saved)
}

fn load(home: &Home) -> Result<Option<Saved>> {
    let path = home.path(SAVED);
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("{} 损坏了", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("读不了 {}", path.display())),
    }
}

/// Creates or updates the repository's hook and waits for its ping to arrive.
async fn install(repo: &str, saved: &Saved) -> Result<()> {
    let hooks: Vec<Value> = serde_json::from_slice(&gh_api(
        &[&format!("repos/{repo}/hooks?per_page=100")],
        None,
    )?)?;
    let existing = hooks
        .iter()
        .find(|hook| hook["config"]["url"] == saved.url.as_str())
        .and_then(|hook| hook["id"].as_u64());
    let mut body = json!({
        "active": true,
        "events": EVENTS,
        "config": {
            "url": saved.url,
            "content_type": "json",
            "secret": saved.secret,
            "insecure_ssl": "0",
        },
    });
    let (method, path) = match existing {
        Some(id) => ("PATCH", format!("repos/{repo}/hooks/{id}")),
        None => {
            body["name"] = "web".into();
            ("POST", format!("repos/{repo}/hooks"))
        }
    };
    let input = serde_json::to_vec(&body)?;
    let answer = gh_api(&["-X", method, &path, "--input", "-"], Some(&input))?;
    let answer: Value = serde_json::from_slice(&answer).context("gh 返回的不是 JSON")?;
    let id = answer["id"].as_u64().context("gh 没有返回 webhook 的 id")?;
    ping(repo, id).await
}

async fn ping(repo: &str, id: u64) -> Result<()> {
    let path = format!("repos/{repo}/hooks/{id}/deliveries?per_page=30");
    let pings = || -> Result<Vec<(u64, u64)>> {
        let deliveries: Vec<Value> = serde_json::from_slice(&gh_api(&[&path], None)?)?;
        Ok(deliveries
            .iter()
            .filter(|delivery| delivery["event"] == "ping")
            .filter_map(|delivery| {
                Some((delivery["id"].as_u64()?, delivery["status_code"].as_u64()?))
            })
            .collect())
    };
    let before = pings()?.iter().map(|&(id, _)| id).max();
    gh_api(
        &["-X", "POST", &format!("repos/{repo}/hooks/{id}/pings")],
        None,
    )?;
    for _ in 0..PING_TRIES {
        tokio::time::sleep(PING_GAP).await;
        if let Some(&(_, status)) = pings()?.iter().find(|&&(id, _)| Some(id) > before) {
            if (200..300).contains(&status) {
                return Ok(());
            }
            bail!("ping 返回了 HTTP {status}，在仓库的 Settings → Webhooks 里看详情");
        }
    }
    bail!("webhook 建好了，但一直没看到 ping 的投递记录")
}

/// A repository only reaches the team through a project that names it.
async fn offer_projects(client: &Hub, repos: &[String]) -> Result<()> {
    let mut projects = client.projects().await?;
    for repo in repos {
        if projects.iter().any(|project| project.repos.contains(repo)) {
            continue;
        }
        println!("还没有项目包含 {repo}，它的事件会被忽略。");
        let name = repo.split_once('/').map_or(repo.as_str(), |(_, name)| name);
        if !confirm("现在为它建一个项目吗？")? {
            println!("以后用 niumad project add {name} --repo {repo} 建。");
            continue;
        }
        let project = super::commands::new_project(
            slugify(name, &projects),
            name.to_owned(),
            vec![repo.clone()],
            &projects,
            Timestamp::now(),
        );
        client.put_project(&project).await?;
        println!("建好了项目 {}（{}）。", project.name, project.slug);
        projects.push(project);
    }
    Ok(())
}

async fn url(home: &Home, client: &Hub, new: bool) -> Result<()> {
    let secret = if new {
        Some(new_secret(home, client).await?.secret)
    } else {
        None
    };
    let Hooks { hooks, github } = client.hooks().await?;
    println!("GitHub 和 Forgejo 的地址：{}", github.url);
    if let Some(secret) = secret {
        println!("新的 secret（只显示这一次）：{secret}");
        println!("旧 secret 已失效，之前配过的仓库要换成这个。");
    } else if github.configured {
        println!("secret 已经设过；要看一个新的用 --new-secret（旧的随即失效）。");
    } else {
        println!("还没有 secret：用 --new-secret 生成。");
    }
    println!(
        "
GitHub：niumad webhook setup owner/repo 自动配置。

Forgejo：仓库 Settings → Webhooks → Add Webhook → Forgejo
  Target URL    {}
  Content type  application/json
  Secret        上面的 secret
  Trigger on    自定义事件：issues、issue comment、pull request、pull request review、
                pull request review comment、workflow run
  Niuma 回帖要在 app 里存两个密钥：FORGEJO_URL 和 FORGEJO_TOKEN。

其他服务：在 app 的设置里新建一个 webhook，把它给出的 /hook/<id> 地址和 token 填进去，
  token 放在 Authorization: Bearer 头或 ?token= 里。",
        github.url
    );
    if !hooks.is_empty() {
        let base = github.url.strip_suffix("/github").unwrap_or(&github.url);
        println!("\n已有的其他 webhook：");
        for hook in hooks {
            println!("  {}  {base}/{}", hook.name, hook.id);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// The Worker's routing table is the one that decides what is kept.
    #[test]
    fn events_are_those_of_the_routing_table() {
        let source = include_str!("../../../../cloud/src/route.ts");
        let table = source
            .split_once("const ROUTES")
            .and_then(|(_, rest)| rest.split_once("]);"))
            .expect("the routing table in cloud/src/route.ts")
            .0;
        let routed: BTreeSet<&str> = table
            .lines()
            .filter_map(|line| line.trim().strip_prefix("[\"")?.split_once('"'))
            .map(|(event, _)| event)
            .collect();
        assert_eq!(routed, BTreeSet::from(EVENTS));
    }
}
