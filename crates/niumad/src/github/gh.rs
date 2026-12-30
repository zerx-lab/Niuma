//! GitHub through the `gh` program, which holds the owner's login. Every call
//! is `gh api` with JSON in and out; no shell is involved.

use std::{ffi::OsString, time::Duration};

use anyhow::{Context as _, Result};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::process::Command;

use super::{
    Check, CiTarget, Forge, InlineComment, NewPull, PullRequest, Thread, comment_of, encode, names,
    pull_of, required, run, spoken, tail, text, thread_of,
};

const CALL_LIMIT: Duration = Duration::from_secs(60);
/// Failed jobs whose logs are fetched, and how much of the end of each.
const LOGS: usize = 3;
const LOG_TAIL: usize = 4000;

/// One repository through `gh`.
pub struct Gh {
    program: OsString,
    repo: String,
}

impl Gh {
    /// `NIUMA_GH` names another program than `gh`.
    pub fn new(repo: &str) -> Self {
        let program = std::env::var_os("NIUMA_GH").unwrap_or_else(|| "gh".into());
        Self::with_program(program, repo)
    }

    pub fn with_program(program: impl Into<OsString>, repo: &str) -> Self {
        Self {
            program: program.into(),
            repo: repo.to_owned(),
        }
    }

    async fn api(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
        let mut command = Command::new(&self.program);
        command
            .arg("api")
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .env("NO_COLOR", "1");
        run(command, input, CALL_LIMIT)
            .await
            .with_context(|| format!("gh api {}", args.join(" ")))
    }

    fn path(&self, rest: &str) -> String {
        format!("repos/{}/{rest}", self.repo)
    }

    async fn get(&self, path: &str) -> Result<Value> {
        let output = self.api(&[path], None).await?;
        serde_json::from_slice(&output).with_context(|| format!("gh api {path} gave no JSON"))
    }

    /// Every page of a list. `gh` prints one array, or one per page.
    async fn list(&self, path: &str) -> Result<Vec<Value>> {
        let output = self.api(&["--paginate", path], None).await?;
        let mut all = Vec::new();
        for page in serde_json::Deserializer::from_slice(&output).into_iter::<Vec<Value>>() {
            all.extend(page.with_context(|| format!("gh api {path} gave no JSON list"))?);
        }
        Ok(all)
    }

    async fn post(&self, path: &str, body: &Value) -> Result<Value> {
        let input = body.to_string();
        let args = ["-X", "POST", path, "--input", "-"];
        let output = self.api(&args, Some(input.as_bytes())).await?;
        serde_json::from_slice(&output).with_context(|| format!("gh api {path} gave no JSON"))
    }

    /// The end of a job's log; none once GitHub dropped it.
    async fn job_log(&self, job: &str) -> Option<String> {
        let path = self.path(&format!("actions/jobs/{job}/logs"));
        let output = self.api(&[&path], None).await.ok()?;
        let log = String::from_utf8_lossy(&output);
        Some(tail(log.trim_end(), LOG_TAIL).to_owned())
    }

    async fn run_checks(&self, run: u64) -> Result<Vec<Check>> {
        let path = self.path(&format!("actions/runs/{run}/jobs?per_page=100"));
        let answer = self.get(&path).await?;
        let mut checks = Vec::new();
        let mut logs = 0;
        for job in answer["jobs"].as_array().into_iter().flatten() {
            let state = state_of(job);
            let log = match job["id"].as_u64() {
                Some(id) if failed(&state) && logs < LOGS => {
                    logs += 1;
                    self.job_log(&id.to_string()).await
                }
                _ => None,
            };
            checks.push(Check {
                name: text(job, "name"),
                state,
                url: text(job, "html_url"),
                log,
            });
        }
        Ok(checks)
    }

    async fn head_checks(&self, number: u64) -> Result<Vec<Check>> {
        let pull = self
            .pull(number)
            .await?
            .with_context(|| format!("#{number} is not a pull request"))?;
        let sha = &pull.head_sha;
        let path = self.path(&format!("commits/{sha}/check-runs?per_page=100"));
        let answer = self.get(&path).await?;
        let mut checks = Vec::new();
        let mut logs = 0;
        for check in answer["check_runs"].as_array().into_iter().flatten() {
            let state = state_of(check);
            // Only GitHub Actions has a job log behind a check run.
            let job = check["details_url"]
                .as_str()
                .and_then(|url| url.split_once("/job/"))
                .map(|(_, job)| job)
                .filter(|job| job.bytes().all(|byte| byte.is_ascii_digit()));
            let log = match job {
                Some(job) if failed(&state) && logs < LOGS => {
                    logs += 1;
                    self.job_log(job).await
                }
                _ => None,
            };
            checks.push(Check {
                name: text(check, "name"),
                state,
                url: text(check, "html_url"),
                log,
            });
        }
        // Services outside Actions report commit statuses instead.
        let path = self.path(&format!("commits/{sha}/status?per_page=100"));
        let answer = self.get(&path).await?;
        for status in answer["statuses"].as_array().into_iter().flatten() {
            checks.push(Check {
                name: text(status, "context"),
                state: text(status, "state"),
                url: text(status, "target_url"),
                log: None,
            });
        }
        Ok(checks)
    }
}

fn state_of(check: &Value) -> String {
    match check["conclusion"].as_str() {
        Some(conclusion) if !conclusion.is_empty() => conclusion.to_owned(),
        _ => text(check, "status"),
    }
}

fn failed(state: &str) -> bool {
    matches!(state, "failure" | "timed_out" | "startup_failure")
}

impl Forge for Gh {
    fn repo(&self) -> &str {
        &self.repo
    }

    fn default_branch(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async move {
            let repo = self.get(&format!("repos/{}", self.repo)).await?;
            required(&repo, "default_branch")
        })
    }

    fn viewer(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async move { required(&self.get("user").await?, "login") })
    }

    fn thread(&self, number: u64) -> BoxFuture<'_, Result<Thread>> {
        Box::pin(async move {
            let issue = self.get(&self.path(&format!("issues/{number}"))).await?;
            let path = self.path(&format!("issues/{number}/comments?per_page=100"));
            let mut comments: Vec<_> = self.list(&path).await?.iter().map(comment_of).collect();
            if issue["pull_request"].is_object() {
                let path = self.path(&format!("pulls/{number}/reviews?per_page=100"));
                comments.extend(self.list(&path).await?.iter().filter_map(spoken));
                let path = self.path(&format!("pulls/{number}/comments?per_page=100"));
                comments.extend(self.list(&path).await?.iter().map(comment_of));
            }
            thread_of(&issue, comments)
        })
    }

    fn labels(&self, number: u64) -> BoxFuture<'_, Result<Vec<String>>> {
        Box::pin(async move {
            let path = self.path(&format!("issues/{number}/labels?per_page=100"));
            Ok(names(&Value::Array(self.list(&path).await?)))
        })
    }

    fn comment<'a>(&'a self, number: u64, body: &'a str) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let path = self.path(&format!("issues/{number}/comments"));
            let comment = self.post(&path, &json!({ "body": body })).await?;
            required(&comment, "html_url")
        })
    }

    fn pull(&self, number: u64) -> BoxFuture<'_, Result<Option<PullRequest>>> {
        Box::pin(async move {
            let issue = self.get(&self.path(&format!("issues/{number}"))).await?;
            if !issue["pull_request"].is_object() {
                return Ok(None);
            }
            let pull = self.get(&self.path(&format!("pulls/{number}"))).await?;
            pull_of(&pull).map(Some)
        })
    }

    fn pull_for_branch<'a>(
        &'a self,
        branch: &'a str,
    ) -> BoxFuture<'a, Result<Option<PullRequest>>> {
        Box::pin(async move {
            let owner = self.repo.split('/').next().unwrap_or_default();
            let head = encode(&format!("{owner}:{branch}"));
            let path = self.path(&format!("pulls?state=open&head={head}&per_page=1"));
            let found = self.get(&path).await?;
            found.get(0).map(pull_of).transpose()
        })
    }

    fn create_pull<'a>(&'a self, pull: NewPull<'a>) -> BoxFuture<'a, Result<PullRequest>> {
        Box::pin(async move {
            let body = json!({
                "title": pull.title,
                "body": pull.body,
                "head": pull.head,
                "base": pull.base,
            });
            pull_of(&self.post(&self.path("pulls"), &body).await?)
        })
    }

    fn review<'a>(
        &'a self,
        number: u64,
        body: &'a str,
        comments: &'a [InlineComment],
        request_changes: bool,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let comments: Vec<Value> = comments
                .iter()
                .map(|comment| {
                    json!({
                        "path": comment.path,
                        "line": comment.line,
                        "side": "RIGHT",
                        "body": comment.body,
                    })
                })
                .collect();
            let review = json!({
                "body": body,
                "event": if request_changes { "REQUEST_CHANGES" } else { "COMMENT" },
                "comments": comments,
            });
            let path = self.path(&format!("pulls/{number}/reviews"));
            required(&self.post(&path, &review).await?, "html_url")
        })
    }

    fn checks(&self, target: CiTarget) -> BoxFuture<'_, Result<Vec<Check>>> {
        Box::pin(async move {
            match target {
                CiTarget::Pull(number) => self.head_checks(number).await,
                CiTarget::Run(run) => self.run_checks(run).await,
            }
        })
    }
}
