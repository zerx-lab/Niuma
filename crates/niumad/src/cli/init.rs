//! `niumad init` and `niumad join`: a machine becomes part of a team.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, Result, bail};
use include_dir::{Dir, include_dir};
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use niuma_acp::catalog::{self, RUNTIMES};
use niuma_core::{HostSettings, Language, Settings, store::Store};
use niuma_hub::{Error as HubError, Hub, LoginDelivery};

use super::{
    GH_ADD_WORKFLOW, GH_LOGIN, InitArgs, JoinArgs, RUNTIME_HINT, ask, cloud, confirm, daemon,
    default_caps, gh_api, gh_lacks_workflow, host_name, machine, machine_name, service,
    unused_name, with_session,
};
use crate::{
    home::{Home, Local},
    sync::Mirror,
};

static TEMPLATES: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../../templates");

/// What the new install knows about the owner.
struct Owner {
    name: String,
    github: String,
    /// An IANA name; none keeps the template's.
    timezone: Option<String>,
    language: Language,
}

pub(super) async fn init(args: &InitArgs) -> Result<()> {
    let home = Home::open()?;
    let existing = Local::load(&home)?;
    if let Some(local) = &existing
        && !local.primary
    {
        bail!(
            "这台机器是作为协作机加入的（{}）。要改成主机，先删除 {}。",
            local.hub,
            home.path("niuma.toml").display()
        );
    }
    let owner = owner(args)?;
    let deploy = async || {
        let options = cloud::Deploy {
            email: args.email.clone(),
            smtp: args.smtp.clone(),
            mail_from: args.mail_from.clone(),
            rotate_token: false,
        };
        cloud::deploy(&home, &options).await
    };
    let local = match (&args.url, &args.token, existing) {
        (Some(url), Some(token), existing) => adopt(&home, url, token, existing).await?,
        (_, _, None) => deploy().await?,
        (_, _, Some(local)) => match machine(&local).changes(0).await {
            Ok(_) => {
                println!(
                    "已经配过 Worker：{}（更新它用 niumad cloud deploy）",
                    local.hub
                );
                local
            }
            // An earlier deploy stopped before the secrets were set.
            Err(HubError::Api { code, .. }) if code == "not_set_up" => deploy().await?,
            Err(error) => {
                return Err(error).with_context(|| format!("连不上 Worker：{}", local.hub));
            }
        },
    };
    seed_shared(&home, &local, &owner).await?;

    let installed: Vec<&str> = RUNTIMES
        .iter()
        .filter(|runtime| catalog::installed(runtime).is_some())
        .map(|runtime| runtime.name)
        .collect();
    if installed.is_empty() {
        println!("还没装任何运行时，团队干不了活。{RUNTIME_HINT}");
    } else {
        println!("本机的运行时：{}", installed.join("、"));
    }

    if args.yes || confirm("现在装成开机自启的服务吗？")? {
        service::install(&home)?;
    } else {
        println!("以后用 niumad service install 装服务，或用 niumad run 在前台运行。");
    }
    println!(
        "完成。在 app 里填 {} 登录；没配邮件时用 niumad login 拿验证码。",
        local.hub
    );
    Ok(())
}

/// Name and GitHub login from the flags, else from `gh`.
fn owner(args: &InitArgs) -> Result<Owner> {
    let account: Option<serde_json::Value> = gh_api(&["user"], None)
        .ok()
        .and_then(|output| serde_json::from_slice(&output).ok());
    let field = |name: &str| {
        account
            .as_ref()
            .and_then(|account| account[name].as_str())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let github = args.github.clone().or_else(|| field("login"));
    if github.is_none() {
        println!("提示：gh 还没登录（{GH_LOGIN}），处理 issue 和 PR 需要它。");
    } else if gh_lacks_workflow() {
        println!(
            "提示：gh 的登录缺少 workflow 权限，推送不了 CI 配置的改动。运行 {GH_ADD_WORKFLOW}"
        );
    }
    let github = github.unwrap_or_default();
    let name = match &args.name {
        Some(name) => name.clone(),
        None => {
            let default = field("name")
                .or_else(|| Some(github.clone()).filter(|github| !github.is_empty()))
                .or_else(|| {
                    std::env::var("USER")
                        .or_else(|_| std::env::var("USERNAME"))
                        .ok()
                });
            match default {
                Some(default) if args.yes => default,
                default => ask("团队怎么称呼你", default.as_deref(), "--name")?,
            }
        }
    };
    Ok(Owner {
        name,
        github,
        timezone: TimeZone::system().iana_name().map(str::to_owned),
        language: Language::of_locale(sys_locale::get_locale().as_deref()),
    })
}

/// Takes over a Worker that is already deployed.
async fn adopt(home: &Home, url: &str, token: &str, existing: Option<Local>) -> Result<Local> {
    let url = address(url)?;
    let mut local = existing.unwrap_or_else(|| Local {
        hub: String::new(),
        token: String::new(),
        host: machine_name(),
        primary: true,
        tag: None,
        caps: default_caps(),
    });
    let new = local.hub.is_empty();
    local.hub = url;
    local.token = token.to_owned();
    machine(&local)
        .changes(0)
        .await
        .context("连不上这个 Worker，或者 token 不对")?;
    let (settings, status) = with_session(&local, async |client| {
        Ok((client.settings().await?, client.status().await?))
    })
    .await?;
    if new {
        // A worker machine of this name is another machine; the primary's name
        // is taken over, as this machine is the primary now.
        let workers: BTreeSet<&str> = settings
            .hosts
            .iter()
            .filter(|(_, host)| host.id_tag.is_some())
            .map(|(name, _)| name.as_str())
            .collect();
        local.host = unused_name(&local.host, &workers);
    }
    let recent = Timestamp::now() - SignedDuration::from_hours(1);
    if let Some(other) = status
        .hosts
        .iter()
        .find(|host| host.primary && host.name != local.host && host.seen > recent)
    {
        println!(
            "注意：{} 一小时内还以主机身份在线。主机只能有一台，请停掉它上面的 niumad。",
            other.name
        );
    }
    local.save(home)?;
    Ok(local)
}

/// Puts the starting files into the shared data folder.
async fn seed_shared(home: &Home, local: &Local, owner: &Owner) -> Result<()> {
    // A running daemon owns the mirror, and has files already.
    let Some(_lock) = daemon::lock(home)? else {
        println!("niumad 正在运行，不改动数据目录。");
        return Ok(());
    };
    let hub = machine(local);
    let mut mirror = Mirror::open(home)?;
    mirror
        .pull(&hub, Timestamp::now())
        .await
        .context("读不到 Worker 上的文件")?;
    let written = mirror
        .transact(&hub, Timestamp::now(), "init", false, |store| {
            seed(store, owner, &local.host).map(Some)
        })
        .await?
        .unwrap_or_default();
    if written > 0 {
        println!("放好了 {written} 个初始文件。");
    }
    Ok(())
}

/// Writes the template files that do not exist yet and says how many.
fn seed(store: &Store, owner: &Owner, host: &str) -> Result<usize> {
    let mut written = 0;
    if store.read("settings.json")?.is_none() {
        let template = TEMPLATES
            .get_file("settings.json")
            .expect("templates/settings.json is embedded");
        let mut settings: Settings = serde_json::from_slice(template.contents())
            .context("the built-in settings.json is damaged")?;
        settings.owner.name.clone_from(&owner.name);
        settings.owner.github.clone_from(&owner.github);
        settings.owner.language = owner.language;
        if let Some(timezone) = &owner.timezone {
            settings.owner.timezone.clone_from(timezone);
        }
        // Takes the name before the first heartbeat, so no machine joins with it.
        settings.hosts.entry(host.to_owned()).or_default();
        store.save_settings(&settings)?;
        written += 1;
    }
    let mut files = BTreeMap::new();
    documents(&TEMPLATES, &mut files);
    for (path, text) in files {
        if store.read(&path)?.is_none() {
            store.write(&path, text)?;
            written += 1;
        }
    }
    Ok(written)
}

/// The Markdown files of the templates by their path in the data folder.
fn documents(dir: &'static Dir<'static>, found: &mut BTreeMap<String, &'static str>) {
    for file in dir.files() {
        let path = file.path();
        if path.extension().is_some_and(|extension| extension == "md") {
            let text = file.contents_utf8().expect("templates are UTF-8");
            found.insert(path.to_string_lossy().replace('\\', "/"), text);
        }
    }
    for dir in dir.dirs() {
        documents(dir, found);
    }
}

/// The Worker's address as given, without a trailing slash.
fn address(url: &str) -> Result<String> {
    let url = url.trim().trim_end_matches('/');
    if !url.starts_with("https://") && !url.starts_with("http://") {
        bail!("Worker 地址要以 https:// 开头：{url}");
    }
    Ok(url.to_owned())
}

pub(super) async fn join(args: &JoinArgs) -> Result<()> {
    let home = Home::open()?;
    if let Some(local) = Local::load(&home)? {
        bail!(
            "这台机器已经加入了 {}。要重新加入，先删除 {}。",
            local.hub,
            home.path("niuma.toml").display()
        );
    }
    let url = address(&args.url)?;
    let anonymous = Hub::new(&url, None);
    let email = match &args.email {
        Some(email) => email.clone(),
        None => ask("登录邮箱", None, "--email")?,
    };
    let code = match &args.code {
        Some(code) => code.clone(),
        None => {
            match anonymous
                .login_start(&email)
                .await
                .with_context(|| format!("向 {url} 要验证码失败"))?
            {
                LoginDelivery::Email => println!("验证码发到了 {email}。"),
                LoginDelivery::Cli => println!("在主机上运行 niumad login 拿验证码。"),
            }
            ask("验证码", None, "--code")?
        }
    };
    let session = anonymous
        .login_verify(&email, code.trim())
        .await
        .context("验证码没通过")?;
    let client = Hub::new(&url, Some(session));
    let joined = async {
        let (host, tag) = register(&client, args.host.as_deref()).await?;
        let token = client.join(&host).await?;
        let local = Local {
            hub: url.clone(),
            token,
            host,
            primary: false,
            tag: Some(tag),
            caps: default_caps(),
        };
        local.save(&home)?;
        anyhow::Ok(local)
    }
    .await;
    if let Err(error) = client.logout().await {
        tracing::warn!("cannot end the session: {error}");
    }
    let local = joined?;
    println!(
        "已加入：这台机器叫 {}，任务编号用字母 {}。",
        local.host,
        local.tag.unwrap_or_default()
    );
    if RUNTIMES
        .iter()
        .all(|runtime| catalog::installed(runtime).is_none())
    {
        println!("还没装任何运行时，这台机器接不了任务。{RUNTIME_HINT}");
    }
    println!("下一步：niumad service install（或 niumad run 在前台运行）。");
    Ok(())
}

/// Takes a name and a task-id letter no other machine has, and records them
/// in the settings. Settings are written whole, so it reads them back and
/// tries again when another machine wrote at the same time.
async fn register(client: &Hub, wanted: Option<&str>) -> Result<(String, char)> {
    let base = wanted.map_or_else(machine_name, host_name);
    for _ in 0..5 {
        let mut settings = client.settings().await?;
        let status = client.status().await?;
        let taken: BTreeSet<&str> = settings
            .hosts
            .keys()
            .map(String::as_str)
            .chain(status.hosts.iter().map(|host| host.name.as_str()))
            .collect();
        let name = unused_name(&base, &taken);
        let tag = free_letter(&name, &settings).context("任务编号的字母用完了")?;
        let host = HostSettings {
            id_tag: Some(tag),
            ..HostSettings::default()
        };
        settings.hosts.insert(name.clone(), host);
        client.put_settings(&settings).await?;
        let saved = client.settings().await?;
        let ours = saved.hosts.get(&name).and_then(|host| host.id_tag) == Some(tag);
        let alone = saved
            .hosts
            .iter()
            .all(|(other, host)| *other == name || host.id_tag != Some(tag));
        if ours && alone {
            return Ok((name, tag));
        }
    }
    bail!("别的机器一直在改设置，过一会儿再试")
}

/// The first letter of the machine's name when no machine uses it, else the
/// first free one.
fn free_letter(name: &str, settings: &Settings) -> Option<char> {
    let free = |letter: &char| {
        settings
            .hosts
            .values()
            .all(|host| host.id_tag != Some(*letter))
    };
    name.chars()
        .find(char::is_ascii_alphabetic)
        .map(|letter| letter.to_ascii_uppercase())
        .into_iter()
        .chain('A'..='Z')
        .find(free)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(std::path::PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn seeding_keeps_existing_files() {
        let folder = Folder(std::env::temp_dir().join(format!(
            "niumad-seed-{}-{:08x}",
            std::process::id(),
            rand::random::<u32>()
        )));
        let store = Store::open(&folder.0).unwrap();
        store.write("memory/owner.md", "mine\n").unwrap();
        store.write("agents/lead/profile.md", "my lead\n").unwrap();
        let owner = Owner {
            name: "Zero".to_owned(),
            github: "zero".to_owned(),
            timezone: Some("Europe/Berlin".to_owned()),
            language: Language::En,
        };

        assert!(seed(&store, &owner, "mac").unwrap() > 0);

        assert_eq!(store.read("memory/owner.md").unwrap().unwrap(), "mine\n");
        assert_eq!(
            store.read("agents/lead/profile.md").unwrap().unwrap(),
            "my lead\n"
        );
        assert!(store.read("agents/reviewer/profile.md").unwrap().is_some());
        assert!(store.read("policies/review.md").unwrap().is_some());
        let mut settings = store.settings().unwrap();
        assert_eq!(settings.owner.name, "Zero");
        assert_eq!(settings.owner.github, "zero");
        assert_eq!(settings.owner.timezone, "Europe/Berlin");
        assert_eq!(settings.owner.language, Language::En);
        assert!(settings.hosts.contains_key("mac"));

        settings.owner.name = "Changed".to_owned();
        store.save_settings(&settings).unwrap();
        assert_eq!(seed(&store, &owner, "mac").unwrap(), 0);
        assert_eq!(store.settings().unwrap().owner.name, "Changed");
    }
}
