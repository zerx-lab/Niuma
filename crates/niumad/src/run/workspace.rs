//! Where a run works: its own clone of the repository, a worktree of the
//! project's folder, that folder itself, or an empty one.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use niuma_core::{Project, Source, Task, TaskMeta};
use tokio::{fs, process::Command, time::timeout};

use crate::{ctx::Ctx, github::forgejo};

const GIT_LIMIT: Duration = Duration::from_secs(15 * 60);
const SLUG_LIMIT: usize = 40;
const GITHUB: &str = "https://github.com/";
/// Lets git sign in to GitHub over HTTPS with what `gh` knows.
const GH_HELPER: (&str, &str) = (
    "credential.https://github.com.helper",
    "!gh auth git-credential",
);

/// One lock per mirror: two runs of a repository must not fetch it at once.
static MIRRORS: LazyLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

type Env = Vec<(String, String)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The task's own clone.
    Clone,
    /// A worktree of the project's folder.
    Worktree,
    /// The owner's folder itself.
    Folder,
    Empty,
}

#[derive(Clone, Debug)]
pub struct Workspace {
    /// The folder the run starts in.
    pub dir: PathBuf,
    pub kind: Kind,
    /// The branch checked out.
    pub branch: Option<String>,
    pub default_branch: Option<String>,
    /// The pull request the task is about, with its head branch when that is
    /// one of this repository.
    pub pull: Option<(u64, Option<String>)>,
}

impl Workspace {
    fn plain(dir: PathBuf, kind: Kind) -> Self {
        Self {
            dir,
            kind,
            branch: None,
            default_branch: None,
            pull: None,
        }
    }

    /// What of the run's work would be seen by nobody: uncommitted changes,
    /// and commits no remote has. A public run cannot push.
    pub async fn unsaved(&self, public: bool) -> Option<String> {
        if !matches!(self.kind, Kind::Clone | Kind::Worktree) {
            return None;
        }
        let mut missing = Vec::new();
        let changed = git(&self.dir, &["status", "--porcelain"], &[]).await;
        let changed = changed.map_or(0, |status| status.lines().count());
        if changed > 0 {
            missing.push(format!("{changed} uncommitted changed files"));
        }
        let remote = git(&self.dir, &["remote"], &[]).await;
        if !public && remote.is_ok_and(|remotes| !remotes.is_empty()) {
            let args = ["rev-list", "--count", "HEAD", "--not", "--remotes"];
            let ahead = git(&self.dir, &args, &[]).await;
            if let Some(count) = ahead.ok().filter(|count| count != "0") {
                missing.push(format!("{count} commits that are not pushed"));
            }
        }
        (!missing.is_empty())
            .then(|| format!("{} in {}", missing.join(" and "), self.dir.display()))
    }
}

/// The workspace of `task` on this machine, made or taken up again. What an
/// earlier run left in it stays.
pub async fn prepare(ctx: &Ctx, task: &Task, project: Option<&Project>) -> Result<Workspace> {
    let meta = &task.meta;
    let work = ctx.home.path("work");
    let own = work.join(&meta.id);
    let folder = project
        .and_then(|project| project.folders.get(&ctx.local.host))
        .map(|folder| expand_home(folder));
    if let Some(folder) = folder {
        ensure!(
            folder.is_dir(),
            "the project's folder {} is not on this machine",
            folder.display()
        );
        let repository = is_repository(&folder).await;
        let fits = match &meta.repo {
            None => true,
            Some(repo) => repository && origin_is(&folder, repo).await,
        };
        if fits && repository {
            return worktree(&folder, &own.join("repo"), meta).await;
        }
        if fits {
            return Ok(Workspace::plain(folder, Kind::Folder));
        }
    }
    if let Some(repo) = &meta.repo {
        let urls = remote_urls(ctx, meta, repo).await;
        return clone(&work, meta, repo, &urls, &ctx.secrets()).await;
    }
    fs::create_dir_all(&own)
        .await
        .with_context(|| format!("cannot create {}", own.display()))?;
    Ok(Workspace::plain(own, Kind::Empty))
}

/// The task's clone under `work/<task>/repo`, made from the shared mirror of
/// `repo`. The mirror is made from the first of `urls` that answers.
pub(crate) async fn clone(
    work: &Path,
    meta: &TaskMeta,
    repo: &str,
    urls: &[String],
    secrets: &BTreeMap<String, String>,
) -> Result<Workspace> {
    let (owner, name) = repo
        .split_once('/')
        .filter(|(owner, name)| is_name(owner) && is_name(name))
        .with_context(|| format!("`{repo}` is not an `owner/name`"))?;
    let mirrors = work.join("_mirrors");
    let mirror = mirrors.join(format!("{owner}__{name}").to_lowercase());
    let dir = work.join(&meta.id).join("repo");
    fs::create_dir_all(&mirrors).await?;
    fs::create_dir_all(work.join(&meta.id)).await?;

    let lock = MIRRORS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(mirror.clone())
        .or_default()
        .clone();
    let _guard = lock.lock().await;
    let url = update_mirror(&mirrors, &mirror, urls, secrets).await?;
    let mirrored = utf8(&mirror)?;
    let default = git(&mirror, &["symbolic-ref", "--short", "HEAD"], &[])
        .await
        .ok();
    let number = pull_number(meta, repo);
    let head = match number {
        Some(number) => commit(&mirror, &format!("refs/pull/{number}/head")).await,
        None => None,
    };
    let pull = match &head {
        Some(head) => {
            let points = format!("--points-at={head}");
            let args = [
                "for-each-ref",
                &points,
                "--format=%(refname:short)",
                "refs/heads",
            ];
            let names = git(&mirror, &args, &[]).await?;
            let mut names = names
                .lines()
                .filter(|name| Some(*name) != default.as_deref());
            let branch = names.next().filter(|_| names.next().is_none());
            number.map(|number| (number, branch.map(str::to_owned)))
        }
        None => None,
    };
    let pull_ref = pull
        .as_ref()
        .map(|(number, _)| format!("+refs/pull/{number}/head:refs/remotes/origin/pr/{number}"));

    if is_checkout(&dir).await {
        let mut args = vec![
            "fetch",
            "--quiet",
            &mirrored,
            "+refs/heads/*:refs/remotes/origin/*",
        ];
        args.extend(pull_ref.as_deref());
        git(&dir, &args, &[]).await?;
    } else {
        // Built aside, so that a clone cut short is not taken for one.
        let partial = dir.with_file_name("repo.partial");
        remove(&partial).await?;
        remove(&dir).await?;
        let target = utf8(&partial)?;
        git(&mirrors, &["clone", "--quiet", &mirrored, &target], &[]).await?;
        git(&partial, &["remote", "set-url", "origin", &url], &[]).await?;
        if url.starts_with(GITHUB) {
            git(&partial, &["config", GH_HELPER.0, GH_HELPER.1], &[]).await?;
        }
        if let Some(pull_ref) = &pull_ref {
            git(&partial, &["fetch", "--quiet", &mirrored, pull_ref], &[]).await?;
        }
        let number = pull.as_ref().map(|(number, _)| *number);
        switch(&partial, meta, default.as_deref(), number).await?;
        fs::rename(&partial, &dir).await?;
    }

    Ok(Workspace {
        branch: current_branch(&dir).await,
        dir,
        kind: Kind::Clone,
        default_branch: default,
        pull,
    })
}

/// Brings the mirror up to date; returns the real URL it follows.
async fn update_mirror(
    mirrors: &Path,
    mirror: &Path,
    urls: &[String],
    secrets: &BTreeMap<String, String>,
) -> Result<String> {
    if mirror.join("HEAD").is_file() {
        let url = git(mirror, &["remote", "get-url", "origin"], &[]).await?;
        git(
            mirror,
            &["fetch", "--quiet", "--prune", "origin"],
            &auth(secrets, &url),
        )
        .await?;
        return Ok(url);
    }
    let partial = mirror.with_extension("partial");
    let target = utf8(&partial)?;
    let mut failed = anyhow!("there is no URL to clone from");
    for url in urls {
        remove(&partial).await?;
        let args = ["clone", "--quiet", "--mirror", url, &target];
        match git(mirrors, &args, &auth(secrets, url)).await {
            Ok(_) => {
                remove(mirror).await?;
                fs::rename(&partial, mirror).await?;
                return Ok(url.clone());
            }
            Err(error) => failed = error,
        }
    }
    Err(failed)
}

/// Checks out the branch of a fresh clone: the task's own, starting at the
/// pull request it is about or at the default branch.
async fn switch(
    dir: &Path,
    meta: &TaskMeta,
    default: Option<&str>,
    pull: Option<u64>,
) -> Result<()> {
    if let Some(branch) = &meta.branch {
        let remote = format!("origin/{branch}");
        if commit(dir, &remote).await.is_some() {
            git(dir, &["checkout", "--quiet", "-B", branch, &remote], &[]).await?;
            return Ok(());
        }
    }
    let branch = meta
        .branch
        .clone()
        .unwrap_or_else(|| branch_name(&meta.id, &meta.title));
    let start = match (pull, default) {
        (Some(number), _) => Some(format!("origin/pr/{number}")),
        (None, Some(default)) => {
            let remote = format!("origin/{default}");
            commit(dir, &remote).await.map(|_| remote)
        }
        (None, None) => None,
    };
    let mut args = vec!["checkout", "--quiet", "--no-track", "-B", &branch];
    args.extend(start.as_deref());
    git(dir, &args, &[]).await?;
    Ok(())
}

/// A worktree of the owner's repository in `folder`, at `dir`.
pub(crate) async fn worktree(folder: &Path, dir: &Path, meta: &TaskMeta) -> Result<Workspace> {
    let has_origin = git(folder, &["remote", "get-url", "origin"], &[])
        .await
        .is_ok();
    let default = match git(
        folder,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        &[],
    )
    .await
    {
        Ok(head) => head.strip_prefix("origin/").map(str::to_owned),
        Err(_) => current_branch(folder).await,
    };
    let pull = meta
        .repo
        .as_deref()
        .and_then(|repo| pull_number(meta, repo));
    let mut found = None;
    if !is_checkout(dir).await {
        // Offline, the run starts from what the folder has.
        if has_origin && let Err(error) = git(folder, &["fetch", "--quiet", "origin"], &[]).await {
            tracing::warn!("{error:#}");
        }
        if let Some(number) = pull {
            let spec = format!("+refs/pull/{number}/head:refs/remotes/origin/pr/{number}");
            if git(folder, &["fetch", "--quiet", "origin", &spec], &[])
                .await
                .is_ok()
            {
                found = Some((number, None));
            }
        }
        // A workspace removed by hand is still registered.
        git(folder, &["worktree", "prune"], &[]).await?;
        remove(dir).await?;
        let target = utf8(dir)?;
        let branch = meta
            .branch
            .clone()
            .unwrap_or_else(|| branch_name(&meta.id, &meta.title));
        let remote = format!("origin/{branch}");
        let local = commit(folder, &format!("refs/heads/{branch}"))
            .await
            .is_some();
        let start = if local {
            None
        } else if commit(folder, &remote).await.is_some() {
            Some(remote)
        } else if let Some((number, _)) = &found {
            Some(format!("origin/pr/{number}"))
        } else {
            let base = default.as_ref().map(|default| format!("origin/{default}"));
            match base {
                Some(base) if commit(folder, &base).await.is_some() => Some(base),
                _ => Some("HEAD".to_owned()),
            }
        };
        match &start {
            None => {
                let added = git(folder, &["worktree", "add", &target, &branch], &[]).await;
                // The owner has it checked out: a branch of our own from it.
                if added.is_err() {
                    let own = branch_name(&meta.id, &meta.title);
                    let args = [
                        "worktree",
                        "add",
                        "--no-track",
                        "-B",
                        &own,
                        &target,
                        &branch,
                    ];
                    git(folder, &args, &[]).await?;
                }
            }
            Some(start) => {
                let args = [
                    "worktree",
                    "add",
                    "--no-track",
                    "-B",
                    &branch,
                    &target,
                    start,
                ];
                git(folder, &args, &[]).await?;
            }
        }
    }
    Ok(Workspace {
        branch: current_branch(dir).await,
        dir: dir.to_owned(),
        kind: Kind::Worktree,
        default_branch: default,
        pull: found,
    })
}

/// Where `repo` may be cloned from, the likelier forge first.
async fn remote_urls(ctx: &Ctx, meta: &TaskMeta, repo: &str) -> Vec<String> {
    let ssh = Command::new("gh")
        .args(["config", "get", "git_protocol", "-h", "github.com"])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .is_ok_and(|output| output.stdout.trim_ascii() == b"ssh");
    let github = if ssh {
        format!("git@github.com:{repo}.git")
    } else {
        format!("{GITHUB}{repo}.git")
    };
    let forgejo = ctx
        .secrets()
        .get(forgejo::URL_SECRET)
        .map(|url| format!("{}/{repo}.git", url.trim_end_matches('/')));
    match &meta.source {
        Source::Webhook(kind) if kind == "github" => vec![github],
        Source::Webhook(kind) if kind == "forgejo" => forgejo.into_iter().chain([github]).collect(),
        _ => std::iter::once(github).chain(forgejo).collect(),
    }
}

/// What the daemon's own git needs to reach `url`. Passed in the environment,
/// so no token is written to disk.
pub(crate) fn auth(secrets: &BTreeMap<String, String>, url: &str) -> Env {
    let forgejo = secrets
        .get(forgejo::URL_SECRET)
        .map(|base| format!("{}/", base.trim_end_matches('/')))
        .filter(|base| url.starts_with(base.as_str()));
    let (key, value) = match (forgejo, secrets.get(forgejo::TOKEN_SECRET)) {
        (Some(base), Some(token)) => (
            format!("http.{base}.extraHeader"),
            format!("Authorization: token {token}"),
        ),
        _ if url.starts_with(GITHUB) => (GH_HELPER.0.to_owned(), GH_HELPER.1.to_owned()),
        _ => return Vec::new(),
    };
    vec![
        ("GIT_CONFIG_COUNT".to_owned(), "1".to_owned()),
        ("GIT_CONFIG_KEY_0".to_owned(), key),
        ("GIT_CONFIG_VALUE_0".to_owned(), value),
    ]
}

/// `niuma/<task>-<slug>`; a title without Latin words leaves the slug out.
pub(crate) fn branch_name(id: &str, title: &str) -> String {
    let mut slug = String::new();
    for word in title.split(|c: char| !c.is_ascii_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        if slug.len() + word.len() >= SLUG_LIMIT {
            break;
        }
        slug.push('-');
        slug.push_str(word);
    }
    format!("niuma/{id}{slug}").to_ascii_lowercase()
}

/// The number of `owner/name#12` when the thread is of `repo`.
fn pull_number(meta: &TaskMeta, repo: &str) -> Option<u64> {
    let (of, number) = meta.thread_key.as_deref()?.rsplit_once('#')?;
    of.eq_ignore_ascii_case(repo).then(|| number.parse().ok())?
}

fn is_name(part: &str) -> bool {
    !matches!(part, "" | "." | "..")
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub(crate) fn expand_home(folder: &str) -> PathBuf {
    match folder.strip_prefix("~/").zip(std::env::home_dir()) {
        Some((rest, home)) => home.join(rest),
        None => PathBuf::from(folder),
    }
}

/// Whether `folder` is the top of a git checkout.
async fn is_repository(folder: &Path) -> bool {
    let Ok(top) = git(folder, &["rev-parse", "--show-toplevel"], &[]).await else {
        return false;
    };
    let (top, folder) = (fs::canonicalize(top).await, fs::canonicalize(folder).await);
    matches!((top, folder), (Ok(top), Ok(folder)) if top == folder)
}

/// Whether the checkout's `origin` is `repo`, or it has none.
async fn origin_is(folder: &Path, repo: &str) -> bool {
    let Ok(url) = git(folder, &["remote", "get-url", "origin"], &[]).await else {
        return true;
    };
    let url = url.trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url).to_ascii_lowercase();
    url.strip_suffix(&repo.to_ascii_lowercase())
        .is_some_and(|before| before.ends_with(['/', ':']))
}

/// Whether `dir` is a finished checkout.
async fn is_checkout(dir: &Path) -> bool {
    dir.join(".git").exists() && git(dir, &["rev-parse", "--git-dir"], &[]).await.is_ok()
}

async fn current_branch(dir: &Path) -> Option<String> {
    git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"], &[])
        .await
        .ok()
}

/// The commit `name` stands for, if it does.
async fn commit(dir: &Path, name: &str) -> Option<String> {
    let name = format!("{name}^{{commit}}");
    git(dir, &["rev-parse", "--verify", "--quiet", &name], &[])
        .await
        .ok()
}

async fn remove(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("cannot remove {}", dir.display()))
        }
        _ => Ok(()),
    }
}

fn utf8(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .with_context(|| format!("the path {} is not UTF-8", path.display()))
}

/// Runs git in `dir`; its output without the last line break.
pub(crate) async fn git(dir: &Path, args: &[&str], env: &[(String, String)]) -> Result<String> {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .envs(env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = timeout(GIT_LIMIT, command.output())
        .await
        .map_err(|_| anyhow!("git {} did not finish", args.join(" ")))?
        .context("cannot run git")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_owned())
}

#[cfg(test)]
pub(crate) mod tests {
    use niuma_core::Trust;

    use super::*;

    pub(crate) struct Temp(pub PathBuf);

    impl Temp {
        pub(crate) fn new() -> Self {
            let name = format!("niumad-workspace-{:016x}", rand::random::<u64>());
            let dir = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            // A leftover temporary folder fails no test.
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn meta(id: &str, title: &str) -> TaskMeta {
        TaskMeta {
            id: id.to_owned(),
            title: title.to_owned(),
            project: None,
            member: "lead".to_owned(),
            source: Source::Owner,
            trust: Trust::Owner,
            priority: niuma_core::Priority::Normal,
            created: jiff::Timestamp::UNIX_EPOCH,
            updated: jiff::Timestamp::UNIX_EPOCH,
            repo: None,
            thread_key: None,
            branch: None,
            runtime: None,
            host: None,
            requires: Vec::new(),
            heavy: false,
            depth: 0,
            parent: None,
            children: Vec::new(),
            follows: None,
            decision: None,
            gate_override: None,
            claimed_by: None,
            started: None,
            finished: None,
            not_before: None,
            wait: None,
            attempt: 0,
            stalls: 0,
            wakes: 0,
            session: None,
            model_pin: None,
            effort_pin: None,
            model: None,
            effort: None,
            account: None,
            summary: None,
            extra: BTreeMap::new(),
        }
    }

    pub(crate) async fn init(dir: &Path) {
        for args in [
            &["init", "--quiet", "--initial-branch=main"][..],
            &["config", "user.name", "Test"],
            &["config", "user.email", "test@example.com"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(dir, args, &[]).await.unwrap();
        }
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        git(dir, &["add", "."], &[]).await.unwrap();
        git(dir, &["commit", "--quiet", "-m", "first"], &[])
            .await
            .unwrap();
    }

    /// A bare `o/r.git` with one commit on `main`.
    async fn remote(root: &Path) -> String {
        let seed = root.join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        init(&seed).await;
        let bare = root.join("o/r.git");
        let target = bare.to_str().unwrap();
        git(root, &["clone", "--quiet", "--bare", "seed", target], &[])
            .await
            .unwrap();
        target.to_owned()
    }

    #[tokio::test]
    async fn a_clone_gets_a_branch_and_keeps_changes_when_taken_up_again() {
        let temp = Temp::new();
        let urls = [remote(&temp.0).await];
        let work = temp.0.join("work");
        let meta = meta("T-0001", "Fix the 登录 bug!");
        let secrets = BTreeMap::new();

        let first = clone(&work, &meta, "o/r", &urls, &secrets).await.unwrap();
        assert_eq!(first.branch.as_deref(), Some("niuma/t-0001-fix-the-bug"));
        assert_eq!(first.default_branch.as_deref(), Some("main"));
        assert_eq!(first.dir, work.join("T-0001/repo"));
        let origin = git(&first.dir, &["remote", "get-url", "origin"], &[]).await;
        assert_eq!(origin.unwrap(), urls[0]);
        assert_eq!(first.unsaved(false).await, None);

        std::fs::write(first.dir.join("new.txt"), "work").unwrap();
        let again = clone(&work, &meta, "o/r", &urls, &secrets).await.unwrap();
        assert_eq!(again.branch, first.branch);
        assert!(again.dir.join("new.txt").is_file());
        assert!(again.unsaved(false).await.unwrap().contains("uncommitted"));
    }

    #[tokio::test]
    async fn two_tasks_clone_one_repository_at_once() {
        let temp = Temp::new();
        let urls = [remote(&temp.0).await];
        let work = temp.0.join("work");
        let secrets = BTreeMap::new();
        let (one, two) = (meta("T-0001", "one"), meta("T-0002", "two"));

        let (one, two) = tokio::join!(
            clone(&work, &one, "o/r", &urls, &secrets),
            clone(&work, &two, "o/r", &urls, &secrets),
        );

        let (one, two) = (one.unwrap(), two.unwrap());
        assert_eq!(one.branch.as_deref(), Some("niuma/t-0001-one"));
        assert_eq!(two.branch.as_deref(), Some("niuma/t-0002-two"));
        assert!(one.dir.join("README.md").is_file() && two.dir.join("README.md").is_file());
    }
}
