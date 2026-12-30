//! Forgejo through its REST API, with the secrets `FORGEJO_URL` and
//! `FORGEJO_TOKEN`.

use std::{collections::BTreeMap, time::Duration};

use anyhow::{Context as _, Result, bail};
use futures_util::future::BoxFuture;
use reqwest::Method;
use serde_json::{Value, json};

use super::{
    Check, CiTarget, Forge, InlineComment, NewPull, PullRequest, Thread, comment_of, head, names,
    pull_of, required, spoken, text, thread_of,
};

pub const URL_SECRET: &str = "FORGEJO_URL";
pub const TOKEN_SECRET: &str = "FORGEJO_TOKEN";

const CALL_LIMIT: Duration = Duration::from_secs(60);
const PAGE: usize = 50;
/// A list longer than this many pages is cut.
const PAGES: usize = 20;

/// One repository on the configured Forgejo.
pub struct Forgejo {
    /// `<FORGEJO_URL>/api/v1/`.
    api: String,
    token: String,
    repo: String,
    http: reqwest::Client,
}

impl Forgejo {
    pub fn new(secrets: &BTreeMap<String, String>, repo: &str) -> Result<Self> {
        let secret = |name: &str| {
            secrets
                .get(name)
                .filter(|value| !value.is_empty())
                .with_context(|| format!("the secret {name} is not set"))
        };
        Ok(Self {
            api: format!("{}/api/v1/", secret(URL_SECRET)?.trim_end_matches('/')),
            token: secret(TOKEN_SECRET)?.clone(),
            repo: repo.to_owned(),
            http: reqwest::Client::builder().timeout(CALL_LIMIT).build()?,
        })
    }

    async fn call(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Value> {
        let url = format!("{}{path}", self.api);
        let mut request = self
            .http
            .request(method.clone(), url)
            .header("Authorization", format!("token {}", self.token));
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("Forgejo {method} {path}"))?;
        let status = response.status();
        let answer = response
            .text()
            .await
            .with_context(|| format!("Forgejo {method} {path}"))?;
        if !status.is_success() {
            bail!("Forgejo {method} {path}: {status} {}", head(&answer, 1000));
        }
        serde_json::from_str(&answer)
            .with_context(|| format!("Forgejo {method} {path} gave no JSON"))
    }

    async fn get(&self, rest: &str) -> Result<Value> {
        let path = format!("repos/{}{rest}", self.repo);
        self.call(Method::GET, &path, None).await
    }

    async fn post(&self, rest: &str, body: &Value) -> Result<Value> {
        let path = format!("repos/{}{rest}", self.repo);
        self.call(Method::POST, &path, Some(body)).await
    }

    /// An answer that is a whole list.
    async fn list(&self, rest: &str) -> Result<Vec<Value>> {
        match self.get(rest).await? {
            Value::Array(items) => Ok(items),
            Value::Null => Ok(Vec::new()),
            _ => bail!("Forgejo {rest} gave no list"),
        }
    }

    /// Every page of a paged list; `query` may be empty.
    async fn pages(&self, rest: &str, query: &str) -> Result<Vec<Value>> {
        let mut all = Vec::new();
        for page in 1..=PAGES {
            let found = self
                .list(&format!("{rest}?{query}&page={page}&limit={PAGE}"))
                .await?;
            if found.is_empty() {
                break;
            }
            all.extend(found);
        }
        Ok(all)
    }

    async fn statuses(&self, sha: &str) -> Result<Vec<Check>> {
        let mut found = self
            .list(&format!("/commits/{sha}/statuses?limit={PAGE}"))
            .await?;
        // One context reports again as it goes on; the newest one counts.
        found.sort_by_key(|status| std::cmp::Reverse(status["id"].as_u64()));
        let mut checks: Vec<Check> = Vec::new();
        for status in &found {
            let name = text(status, "context");
            if checks.iter().all(|check| check.name != name) {
                checks.push(Check {
                    name,
                    state: text(status, "status"),
                    url: text(status, "target_url"),
                    // Forgejo's API has no job logs.
                    log: None,
                });
            }
        }
        Ok(checks)
    }
}

impl Forge for Forgejo {
    fn repo(&self) -> &str {
        &self.repo
    }

    fn default_branch(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async move { required(&self.get("").await?, "default_branch") })
    }

    fn viewer(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async move {
            let user = self.call(Method::GET, "user", None).await?;
            required(&user, "login")
        })
    }

    fn thread(&self, number: u64) -> BoxFuture<'_, Result<Thread>> {
        Box::pin(async move {
            let issue = self.get(&format!("/issues/{number}")).await?;
            let found = self.list(&format!("/issues/{number}/comments")).await?;
            let mut comments: Vec<_> = found.iter().map(comment_of).collect();
            if issue["pull_request"].is_object() {
                let reviews = self.pages(&format!("/pulls/{number}/reviews"), "").await?;
                for review in &reviews {
                    comments.extend(spoken(review));
                    let Some(id) = review["id"].as_u64() else {
                        continue;
                    };
                    if review["comments_count"].as_u64() == Some(0) {
                        continue;
                    }
                    let path = format!("/pulls/{number}/reviews/{id}/comments");
                    comments.extend(self.list(&path).await?.iter().map(comment_of));
                }
            }
            thread_of(&issue, comments)
        })
    }

    fn labels(&self, number: u64) -> BoxFuture<'_, Result<Vec<String>>> {
        Box::pin(async move {
            let found = self.list(&format!("/issues/{number}/labels")).await?;
            Ok(names(&Value::Array(found)))
        })
    }

    fn comment<'a>(&'a self, number: u64, body: &'a str) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let path = format!("/issues/{number}/comments");
            let comment = self.post(&path, &json!({ "body": body })).await?;
            required(&comment, "html_url")
        })
    }

    fn pull(&self, number: u64) -> BoxFuture<'_, Result<Option<PullRequest>>> {
        Box::pin(async move {
            let issue = self.get(&format!("/issues/{number}")).await?;
            if !issue["pull_request"].is_object() {
                return Ok(None);
            }
            pull_of(&self.get(&format!("/pulls/{number}")).await?).map(Some)
        })
    }

    fn pull_for_branch<'a>(
        &'a self,
        branch: &'a str,
    ) -> BoxFuture<'a, Result<Option<PullRequest>>> {
        Box::pin(async move {
            // The list cannot be filtered by head, so it is searched.
            for pull in &self.pages("/pulls", "state=open").await? {
                let pull = pull_of(pull)?;
                let ours = pull
                    .head_repo
                    .as_deref()
                    .is_some_and(|repo| repo.eq_ignore_ascii_case(&self.repo));
                if ours && pull.head_ref == branch {
                    return Ok(Some(pull));
                }
            }
            Ok(None)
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
            pull_of(&self.post("/pulls", &body).await?)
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
                        "new_position": comment.line,
                        "body": comment.body,
                    })
                })
                .collect();
            let review = json!({
                "body": body,
                "event": if request_changes { "REQUEST_CHANGES" } else { "COMMENT" },
                "comments": comments,
            });
            let path = format!("/pulls/{number}/reviews");
            required(&self.post(&path, &review).await?, "html_url")
        })
    }

    fn checks(&self, target: CiTarget) -> BoxFuture<'_, Result<Vec<Check>>> {
        Box::pin(async move {
            let sha = match target {
                CiTarget::Pull(number) => {
                    let pull = self.pull(number).await?;
                    pull.with_context(|| format!("#{number} is not a pull request"))?
                        .head_sha
                }
                CiTarget::Run(run) => {
                    let run = self.get(&format!("/actions/runs/{run}")).await?;
                    required(&run, "commit_sha")?
                }
            };
            self.statuses(&sha).await
        })
    }
}
