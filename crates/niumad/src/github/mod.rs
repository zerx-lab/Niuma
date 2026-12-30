//! GitHub and Forgejo: deliveries become tasks ([`route`]), runs reach the forge
//! through audited [`tools`], and [`notes`] keep what the team learned.

pub mod forgejo;
pub mod gh;
pub mod notes;
pub mod route;
pub mod tools;

use std::{path::Path, process::Stdio, time::Duration};

use anyhow::{Context as _, Result, anyhow, bail};
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::Value;
use tokio::{io::AsyncWriteExt as _, process::Command};

use crate::ctx::Ctx;

/// An issue or a pull request with everything said on it.
#[derive(Clone, Debug, PartialEq)]
pub struct Thread {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub author: String,
    /// GitHub's author association; empty on Forgejo.
    pub association: String,
    pub state: String,
    pub url: String,
    pub pull: bool,
    pub labels: Vec<String>,
    /// Comments, reviews and inline comments, oldest first.
    pub comments: Vec<Comment>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Comment {
    pub author: String,
    pub association: String,
    pub body: String,
    /// `path:line` of an inline comment, else empty.
    pub at: String,
    pub created: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PullRequest {
    pub number: u64,
    pub url: String,
    pub head_ref: String,
    pub head_sha: String,
    /// The repository of the head branch; another one for a fork.
    pub head_repo: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct NewPull<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub head: &'a str,
    pub base: &'a str,
}

/// A review comment on one line of the new side of the diff.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct InlineComment {
    pub path: String,
    pub line: u64,
    pub body: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CiTarget {
    /// The checks of a pull request's head.
    Pull(u64),
    /// The jobs of one workflow run.
    Run(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: String,
    /// The conclusion, or the status while it runs.
    pub state: String,
    pub url: String,
    /// The end of a failed job's log, where the forge gives one.
    pub log: Option<String>,
}

/// One repository on a forge. A review can comment or ask for changes; no
/// method can approve.
pub trait Forge: Send + Sync {
    /// `owner/name`.
    fn repo(&self) -> &str;
    fn default_branch(&self) -> BoxFuture<'_, Result<String>>;
    /// The login the forge sees us as.
    fn viewer(&self) -> BoxFuture<'_, Result<String>>;
    fn thread(&self, number: u64) -> BoxFuture<'_, Result<Thread>>;
    fn labels(&self, number: u64) -> BoxFuture<'_, Result<Vec<String>>>;
    /// The comment's URL.
    fn comment<'a>(&'a self, number: u64, body: &'a str) -> BoxFuture<'a, Result<String>>;
    /// None when `number` is an issue.
    fn pull(&self, number: u64) -> BoxFuture<'_, Result<Option<PullRequest>>>;
    /// The open pull request whose head is `branch` of this repository.
    fn pull_for_branch<'a>(&'a self, branch: &'a str)
    -> BoxFuture<'a, Result<Option<PullRequest>>>;
    fn create_pull<'a>(&'a self, pull: NewPull<'a>) -> BoxFuture<'a, Result<PullRequest>>;
    /// The review's URL.
    fn review<'a>(
        &'a self,
        number: u64,
        body: &'a str,
        comments: &'a [InlineComment],
        request_changes: bool,
    ) -> BoxFuture<'a, Result<String>>;
    fn checks(&self, target: CiTarget) -> BoxFuture<'_, Result<Vec<Check>>>;
}

impl dyn Forge {
    /// The repository of the workspace's `origin`: on Forgejo when
    /// `FORGEJO_URL` names its host, else on GitHub.
    pub async fn of(ctx: &Ctx, workspace: &Path) -> Result<Box<dyn Forge>> {
        let (host, repo) = origin(workspace).await?;
        connect(ctx, host.as_deref(), &repo)
    }
}

/// The forge `repo` (`owner/name`) lives on, for callers without a workspace:
/// the configured Forgejo when it has the repository, else GitHub.
pub(crate) async fn for_repo(ctx: &Ctx, repo: &str) -> Result<Box<dyn Forge>> {
    if let Ok(forge) = forgejo::Forgejo::new(&ctx.secrets(), repo)
        && forge.default_branch().await.is_ok()
    {
        return Ok(Box::new(forge));
    }
    Ok(Box::new(gh::Gh::new(repo)))
}

/// `repo` on the forge at `host`.
fn connect(ctx: &Ctx, host: Option<&str>, repo: &str) -> Result<Box<dyn Forge>> {
    let secrets = ctx.secrets();
    let forgejo = secrets
        .get(forgejo::URL_SECRET)
        .and_then(|url| parse_host(url));
    if host.is_some() && host == forgejo.as_deref() {
        Ok(Box::new(forgejo::Forgejo::new(&secrets, repo)?))
    } else {
        Ok(Box::new(gh::Gh::new(repo)))
    }
}

/// `(host, owner/name)` of the workspace's `origin`.
async fn origin(workspace: &Path) -> Result<(Option<String>, String)> {
    let url = git(workspace, &["remote", "get-url", "origin"]).await?;
    parse_remote(&url).ok_or_else(|| anyhow!("cannot read a repository from origin {}", url.trim()))
}

/// `(host, owner/name)` of a remote URL; a local path has no host.
fn parse_remote(url: &str) -> Option<(Option<String>, String)> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let (host, path) = match url.split_once("://") {
        Some(("file", path)) => (None, path),
        Some((_, rest)) => (parse_host(url), rest.split_once('/')?.1),
        // `git@host:owner/name`
        None => match url.split_once(':') {
            Some((left, path)) if !left.contains('/') => {
                (Some(left.rsplit('@').next()?.to_lowercase()), path)
            }
            _ => (None, url),
        },
    };
    let mut parts = path.rsplit('/').filter(|part| !part.is_empty());
    let (name, owner) = (parts.next()?, parts.next()?);
    Some((host, format!("{owner}/{name}")))
}

/// The host of an URL, without user and port.
fn parse_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split('/').next()?;
    let host = authority.rsplit('@').next()?;
    let host = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => name,
        _ => host,
    };
    (!host.is_empty()).then(|| host.to_lowercase())
}

/// Runs a program to its end and gives its stdout; a failure carries stderr.
async fn run(mut command: Command, input: Option<&[u8]>, limit: Duration) -> Result<Vec<u8>> {
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let program = command
        .as_std()
        .get_program()
        .to_string_lossy()
        .into_owned();
    let mut child = command
        .spawn()
        .with_context(|| format!("cannot start {program}"))?;
    let stdin = child.stdin.take();
    let finished = tokio::time::timeout(limit, async {
        let write = async {
            if let (Some(mut stdin), Some(input)) = (stdin, input) {
                // A program that fails early closes the pipe; its status says why.
                let _ = stdin.write_all(input).await;
            }
        };
        tokio::join!(write, child.wait_with_output()).1
    })
    .await;
    let output = finished
        .map_err(|_| anyhow!("{program} did not finish in {} s", limit.as_secs()))?
        .with_context(|| format!("cannot run {program}"))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    bail!(
        "{program} failed ({}): {} {}",
        output.status,
        tail(stderr.trim(), 2000),
        tail(stdout.trim(), 1000)
    )
}

/// Runs git in `dir`; its stdout.
async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0");
    let stdout = run(command, None, Duration::from_secs(300))
        .await
        .with_context(|| format!("git {}", args.join(" ")))?;
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

/// The last `limit` bytes of `text`, on a character boundary.
fn tail(text: &str, limit: usize) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(limit))..]
}

/// The first `limit` characters of `text`.
fn head(text: &str, limit: usize) -> &str {
    text.char_indices()
        .nth(limit)
        .map_or(text, |(end, _)| &text[..end])
}

/// Encodes a value of a query string.
fn encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_./:".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

// GitHub's REST shapes, which Forgejo shares.

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

fn required(value: &Value, key: &str) -> Result<String> {
    value[key]
        .as_str()
        .map(str::to_owned)
        .with_context(|| format!("the forge's answer has no `{key}`"))
}

fn names(labels: &Value) -> Vec<String> {
    labels
        .as_array()
        .into_iter()
        .flatten()
        .map(|label| text(label, "name"))
        .collect()
}

/// A comment, a review or an inline comment.
fn comment_of(value: &Value) -> Comment {
    let path = text(value, "path");
    let line = ["line", "original_line", "position"]
        .iter()
        .find_map(|key| value[*key].as_u64());
    let created = match value["created_at"].as_str() {
        Some(created) => created.to_owned(),
        None => text(value, "submitted_at"),
    };
    Comment {
        author: text(&value["user"], "login"),
        association: text(value, "author_association"),
        body: text(value, "body"),
        at: match line {
            Some(line) if !path.is_empty() => format!("{path}:{line}"),
            _ => path,
        },
        created,
    }
}

/// Reviews without words say nothing that their inline comments do not.
fn spoken(value: &Value) -> Option<Comment> {
    let mut comment = comment_of(value);
    if comment.body.trim().is_empty() {
        return None;
    }
    let state = text(value, "state").to_lowercase();
    if !state.is_empty() {
        comment.at = format!("review: {state}");
    }
    Some(comment)
}

fn thread_of(issue: &Value, mut comments: Vec<Comment>) -> Result<Thread> {
    comments.sort_by(|a, b| a.created.cmp(&b.created));
    Ok(Thread {
        number: issue["number"]
            .as_u64()
            .context("the forge's answer has no `number`")?,
        title: text(issue, "title"),
        body: text(issue, "body"),
        author: text(&issue["user"], "login"),
        association: text(issue, "author_association"),
        state: text(issue, "state"),
        url: text(issue, "html_url"),
        pull: issue["pull_request"].is_object(),
        labels: names(&issue["labels"]),
        comments,
    })
}

fn pull_of(value: &Value) -> Result<PullRequest> {
    Ok(PullRequest {
        number: value["number"]
            .as_u64()
            .context("the forge's answer has no `number`")?,
        url: required(value, "html_url")?,
        head_ref: text(&value["head"], "ref"),
        head_sha: text(&value["head"], "sha"),
        head_repo: value["head"]["repo"]["full_name"]
            .as_str()
            .map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes() {
        let cases = [
            (
                "https://github.com/o/r.git\n",
                Some((Some("github.com"), "o/r")),
            ),
            ("git@github.com:o/r.git", Some((Some("github.com"), "o/r"))),
            (
                "ssh://git@Code.Example:2222/o/r",
                Some((Some("code.example"), "o/r")),
            ),
            (
                "http://u:p@forge.test:3000/sub/o/r/",
                Some((Some("forge.test"), "o/r")),
            ),
            ("/srv/git/o/r.git", Some((None, "o/r"))),
            ("file:///srv/git/o/r.git", Some((None, "o/r"))),
            ("nonsense", None),
        ];
        for (url, expected) in cases {
            let found = parse_remote(url);
            let found = found
                .as_ref()
                .map(|(host, repo)| (host.as_deref(), repo.as_str()));
            assert_eq!(found, expected, "{url}");
        }
    }
}
