use std::{collections::BTreeMap, fmt::Write as _, net::IpAddr, sync::Arc, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use jiff::Timestamp;
use niuma_core::model::{
    CommandRequest, Commanded, DeliveryOutcome, DeliveryView, Hook, HookCreated, HubEvent,
    InboxItem, LookRequest, NewMessage, Op, Project, Seen, Settings, Status, TaskDetail, TaskState,
    TaskView,
};
use reqwest::{
    Method, RequestBuilder,
    header::{CONTENT_TYPE, HeaderValue, RETRY_AFTER},
};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer, de::DeserializeOwned, ser::SerializeMap,
};
use serde_json::json;
use tokio_tungstenite::tungstenite::http::Uri;

use crate::{Error, Result};

const TIMEOUT: Duration = Duration::from_secs(30);
/// Tells the Worker which machine writes, so it does not nudge that machine
/// about its own commit.
pub(crate) const HOST_HEADER: &str = "x-niuma-host";

/// A connection to one Worker with one token. Clones share it.
#[derive(Clone)]
pub struct Hub {
    inner: Arc<Inner>,
}

#[derive(Clone)]
struct Inner {
    /// Without a trailing slash.
    base: String,
    token: Option<String>,
    host: Option<HeaderValue>,
    /// The streams' proxy; reqwest finds the same one for the other calls.
    proxy: Option<Intercept>,
    http: reqwest::Client,
}

/// How the login code reaches the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginDelivery {
    Email,
    /// Without an email sender: `niumad login` on a joined machine shows it.
    Cli,
}

/// The answer of [`Hub::act`]: the Worker queued the operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct Queued {
    /// Whether the primary is connected and applies it now.
    pub host_online: bool,
}

/// What `GET /api/tasks` filters by. An empty `project` means tasks without one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TaskQuery {
    pub project: Option<String>,
    pub state: Option<TaskState>,
    pub q: Option<String>,
    /// The `next` of the previous page.
    pub before: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct TaskPage {
    pub tasks: Vec<TaskView>,
    /// `before` of the next page; none on the last one.
    #[serde(default)]
    pub next: Option<String>,
}

/// A file the owner may read.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub updated: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Hooks {
    pub hooks: Vec<Hook>,
    pub github: GithubHook,
}

/// Where GitHub posts, and whether it has a secret.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct GithubHook {
    pub url: String,
    pub configured: bool,
}

/// A new GitHub webhook secret. It shows only this once.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct GithubSecret {
    pub url: String,
    pub secret: String,
}

/// A tool of others that reaches the team over `/mcp`. Times are Unix
/// milliseconds.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Guest {
    pub name: String,
    pub scopes: Vec<String>,
    /// None is every project.
    pub projects: Vec<String>,
    pub created: i64,
    pub expires: Option<i64>,
    pub seen: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct NewGuest {
    pub name: String,
    /// `read` comes with any.
    pub scopes: Vec<String>,
    pub projects: Vec<String>,
    /// None never expires.
    pub days: Option<u32>,
}

/// A new guest. Its token shows only this once.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct GuestCreated {
    #[serde(flatten)]
    pub guest: Guest,
    pub token: String,
}

/// One page of `GET /api/files/changes`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Changes {
    /// `since` of the next call.
    pub rev: u64,
    /// Whether there is another page already.
    pub more: bool,
    pub files: Vec<RemoteFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RemoteFile {
    pub path: String,
    pub version: u64,
    #[serde(default)]
    pub hash: Option<String>,
    pub deleted: bool,
    /// None for a deleted file.
    #[serde(default, deserialize_with = "base64_content")]
    pub content: Option<Vec<u8>>,
    pub rev: u64,
}

/// One write of a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    pub path: String,
    /// The version the change is made from; 0 when the file must not exist.
    pub base_version: u64,
    /// None deletes the file.
    pub content: Option<Vec<u8>>,
}

impl Serialize for FileChange {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(3))?;
        map.serialize_entry("path", &self.path)?;
        map.serialize_entry("base_version", &self.base_version)?;
        match &self.content {
            Some(content) => map.serialize_entry("content", &STANDARD.encode(content))?,
            None => map.serialize_entry("deleted", &true)?,
        }
        map.end()
    }
}

fn base64_content<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Vec<u8>>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|text| STANDARD.decode(text))
        .transpose()
        .map_err(serde::de::Error::custom)
}

/// What became of a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Commit {
    Applied(Committed),
    /// These paths are not at their `base_version`; nothing was written.
    Conflicts(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Committed {
    pub rev: u64,
    pub files: Vec<CommittedFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CommittedFile {
    pub path: String,
    pub version: u64,
    #[serde(default)]
    pub hash: Option<String>,
    pub deleted: bool,
}

#[derive(Serialize)]
struct Page<'a> {
    before: Option<&'a str>,
    limit: Option<u32>,
    project: Option<&'a str>,
}

#[derive(Deserialize)]
struct Session {
    session: String,
}

#[derive(Deserialize)]
struct Events {
    events: Vec<HubEvent>,
}

#[derive(Deserialize)]
struct Projects {
    projects: Vec<Project>,
}

#[derive(Deserialize)]
struct Files {
    files: Vec<FileEntry>,
}

#[derive(Deserialize)]
struct Content {
    content: String,
}

#[derive(Deserialize)]
struct Uploaded {
    url: String,
}

#[derive(Deserialize)]
struct SecretNames {
    names: Vec<String>,
}

#[derive(Deserialize)]
struct Secrets {
    secrets: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Deliveries {
    deliveries: Vec<DeliveryView>,
}

#[derive(Deserialize)]
struct LoginCode {
    code: String,
}

#[derive(Deserialize)]
struct MachineToken {
    token: String,
}

#[derive(Deserialize)]
struct Inbox {
    items: Vec<InboxItem>,
}

/// `text` as one segment of a path. Delivery ids are chosen by the sender.
fn segment(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            // Writing to a `String` cannot fail.
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Whether the address is this machine's own.
pub(crate) fn is_local(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

/// What every HTTP client here starts from. A `local` server, such as a
/// Worker under `wrangler dev`, is never reached through a proxy.
pub(crate) fn client(local: bool) -> reqwest::ClientBuilder {
    let mut http = reqwest::Client::builder();
    // Android's own check takes certificates without an OCSP address, such
    // as Let's Encrypt's, for revoked (rustls/rustls-platform-verifier#221).
    #[cfg(target_os = "android")]
    {
        http = http.tls_backend_preconfigured(rustls::ClientConfig::clone(&crate::stream::TLS));
    }
    if local {
        http = http.no_proxy();
    }
    http
}

impl Hub {
    /// `url` is the Worker's address; `token` is a machine or session token.
    /// An address that cannot be used shows as [`Error::Offline`].
    ///
    /// Calls and streams go through the proxy of `HTTPS_PROXY`, `HTTP_PROXY`,
    /// `ALL_PROXY` and `NO_PROXY`, else that of the macOS or Windows settings.
    pub fn new(url: &str, token: Option<String>) -> Self {
        Self::routed(url, token, &Matcher::from_system())
    }

    /// [`new`](Self::new) with the streams' proxy rules given.
    pub(crate) fn routed(url: &str, token: Option<String>, matcher: &Matcher) -> Self {
        let parsed = reqwest::Url::parse(url).ok();
        let local = parsed.as_ref().is_some_and(is_local);
        let http = client(local).timeout(TIMEOUT);
        let base = parsed
            .as_ref()
            .map_or(url, reqwest::Url::as_str)
            .trim_end_matches('/')
            .to_owned();
        let proxy = base
            .parse::<Uri>()
            .ok()
            .filter(|_| !local)
            .and_then(|uri| matcher.intercept(&uri));
        Self {
            inner: Arc::new(Inner {
                base,
                token,
                host: None,
                proxy,
                http: http.build().expect("the bundled TLS backend initializes"),
            }),
        }
    }

    /// Names this machine on [`commit`](Self::commit) and the host stream. A
    /// name that is not printable ASCII cannot be sent and is left out.
    pub fn with_host(mut self, name: &str) -> Self {
        let host = HeaderValue::from_str(name)
            .inspect_err(|_| tracing::warn!("host name {name:?} is not ASCII; not sent"))
            .ok();
        Arc::make_mut(&mut self.inner).host = host;
        self
    }

    pub(crate) fn base(&self) -> &str {
        &self.inner.base
    }

    pub(crate) fn token(&self) -> Option<&str> {
        self.inner.token.as_deref()
    }

    pub(crate) fn host(&self) -> Option<&HeaderValue> {
        self.inner.host.as_ref()
    }

    pub(crate) fn proxy(&self) -> Option<&Intercept> {
        self.inner.proxy.as_ref()
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let request = self
            .inner
            .http
            .request(method, format!("{}{path}", self.inner.base));
        match &self.inner.token {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.request(Method::GET, path)
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.request(Method::POST, path)
    }

    fn put(&self, path: &str) -> RequestBuilder {
        self.request(Method::PUT, path)
    }

    fn delete(&self, path: &str) -> RequestBuilder {
        self.request(Method::DELETE, path)
    }

    /// Sends a request and returns the successful answer.
    async fn send(&self, request: RequestBuilder) -> Result<reqwest::Response> {
        let response = request.send().await?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
            .map(Duration::from_secs);
        // The status alone still says what happened when the body is lost.
        let body = response.bytes().await.unwrap_or_default();
        Err(Error::refused(status.as_u16(), retry_after, &body))
    }

    async fn json<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T> {
        let body = self.send(request).await?.bytes().await?;
        serde_json::from_slice(&body).map_err(|error| Error::Decode(error.to_string()))
    }

    /// For answers that carry nothing the caller needs.
    async fn done(&self, request: RequestBuilder) -> Result<()> {
        self.send(request).await?.bytes().await?;
        Ok(())
    }

    // Login.

    /// Sends the owner a login code.
    pub async fn login_start(&self, email: &str) -> Result<LoginDelivery> {
        #[derive(Deserialize)]
        struct Started {
            delivery: LoginDelivery,
        }
        let request = self
            .post("/api/auth/start")
            .json(&json!({ "email": email }));
        Ok(self.json::<Started>(request).await?.delivery)
    }

    /// Trades the code for a session token.
    pub async fn login_verify(&self, email: &str, code: &str) -> Result<String> {
        let request = self
            .post("/api/auth/verify")
            .json(&json!({ "email": email, "code": code }));
        Ok(self.json::<Session>(request).await?.session)
    }

    /// Ends the session of this token.
    pub async fn logout(&self) -> Result<()> {
        self.done(self.post("/api/auth/logout")).await
    }

    // What the app reads and does.

    /// Events oldest first, those before the event `before`. `project` none is
    /// every channel, empty is the general one.
    pub async fn feed(
        &self,
        before: Option<&str>,
        limit: Option<u32>,
        project: Option<&str>,
    ) -> Result<Vec<HubEvent>> {
        let request = self.get("/api/feed").query(&Page {
            before,
            limit,
            project,
        });
        Ok(self.json::<Events>(request).await?.events)
    }

    pub async fn send_message(&self, message: &NewMessage) -> Result<HubEvent> {
        self.json(self.post("/api/messages").json(message)).await
    }

    pub async fn act(&self, op: &Op) -> Result<Queued> {
        self.json(self.post("/api/act").json(op)).await
    }

    pub async fn status(&self) -> Result<Status> {
        self.json(self.get("/api/status")).await
    }

    pub async fn tasks(&self, query: &TaskQuery) -> Result<TaskPage> {
        self.json(self.get("/api/tasks").query(query)).await
    }

    pub async fn task(&self, id: &str) -> Result<TaskDetail> {
        self.json(self.get(&format!("/api/tasks/{}", segment(id))))
            .await
    }

    /// Asks the machine that has a task's workspace for what is in it.
    pub async fn look(&self, request: &LookRequest) -> Result<Seen> {
        self.json(self.post("/api/look").json(request)).await
    }

    /// Has a machine update or restart its `niumad`.
    pub async fn command_host(&self, request: &CommandRequest) -> Result<Commanded> {
        self.json(self.post("/api/hosts/command").json(request))
            .await
    }

    pub async fn settings(&self) -> Result<Settings> {
        self.json(self.get("/api/settings")).await
    }

    /// Replaces the whole settings.
    pub async fn put_settings(&self, settings: &Settings) -> Result<()> {
        self.done(self.put("/api/settings").json(settings)).await
    }

    pub async fn projects(&self) -> Result<Vec<Project>> {
        let request = self.get("/api/projects");
        Ok(self.json::<Projects>(request).await?.projects)
    }

    /// Creates or replaces the project of this slug.
    pub async fn put_project(&self, project: &Project) -> Result<Project> {
        let path = format!("/api/projects/{}", segment(&project.slug));
        self.json(self.put(&path).json(project)).await
    }

    pub async fn delete_project(&self, slug: &str) -> Result<()> {
        self.done(self.delete(&format!("/api/projects/{}", segment(slug))))
            .await
    }

    pub async fn files(&self, prefix: &str) -> Result<Vec<FileEntry>> {
        let request = self.get("/api/files").query(&[("prefix", prefix)]);
        Ok(self.json::<Files>(request).await?.files)
    }

    pub async fn read_file(&self, path: &str) -> Result<String> {
        let request = self.get("/api/files/read").query(&[("path", path)]);
        Ok(self.json::<Content>(request).await?.content)
    }

    /// Stores up to 25 MB and returns its `/media/<id>` address.
    pub async fn upload_media(&self, content_type: &str, bytes: Vec<u8>) -> Result<String> {
        let request = self
            .post("/api/media")
            .header(CONTENT_TYPE, content_type)
            .body(bytes);
        Ok(self.json::<Uploaded>(request).await?.url)
    }

    /// The bytes of an attachment, by its `/media/<id>` address.
    pub async fn media(&self, url: &str) -> Result<Vec<u8>> {
        // Only the id is taken from `url`, so the token never leaves the Worker.
        let id = url.strip_prefix("/media/").unwrap_or(url);
        let request = self.get(&format!("/media/{}", segment(id)));
        Ok(self.send(request).await?.bytes().await?.into())
    }

    pub async fn secret_names(&self) -> Result<Vec<String>> {
        let request = self.get("/api/secrets");
        Ok(self.json::<SecretNames>(request).await?.names)
    }

    /// Sets a secret, or deletes it with no value.
    pub async fn put_secret(&self, name: &str, value: Option<&str>) -> Result<()> {
        let request = self
            .put("/api/secrets")
            .json(&json!({ "name": name, "value": value }));
        self.done(request).await
    }

    pub async fn hooks(&self) -> Result<Hooks> {
        self.json(self.get("/api/hooks")).await
    }

    pub async fn guests(&self) -> Result<Vec<Guest>> {
        #[derive(Deserialize)]
        struct Guests {
            guests: Vec<Guest>,
        }
        Ok(self.json::<Guests>(self.get("/api/guests")).await?.guests)
    }

    pub async fn add_guest(&self, guest: &NewGuest) -> Result<GuestCreated> {
        self.json(self.post("/api/guests").json(guest)).await
    }

    pub async fn remove_guest(&self, name: &str) -> Result<()> {
        self.done(self.delete(&format!("/api/guests/{}", segment(name))))
            .await
    }

    pub async fn create_hook(&self, hook: &Hook) -> Result<HookCreated> {
        self.json(self.post("/api/hooks").json(hook)).await
    }

    pub async fn update_hook(&self, hook: &Hook) -> Result<()> {
        let path = format!("/api/hooks/{}", segment(&hook.id));
        self.done(self.put(&path).json(hook)).await
    }

    pub async fn delete_hook(&self, id: &str) -> Result<()> {
        self.done(self.delete(&format!("/api/hooks/{}", segment(id))))
            .await
    }

    /// Replaces GitHub's webhook secret.
    pub async fn new_github_secret(&self) -> Result<GithubSecret> {
        self.json(self.post("/api/hooks/github/secret")).await
    }

    pub async fn deliveries(
        &self,
        before: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<DeliveryView>> {
        let request = self.get("/api/deliveries").query(&Page {
            before,
            limit,
            project: None,
        });
        Ok(self.json::<Deliveries>(request).await?.deliveries)
    }

    /// Queues a delivery again.
    pub async fn replay(&self, id: &str) -> Result<DeliveryView> {
        self.json(self.post(&format!("/api/deliveries/{}/replay", segment(id))))
            .await
    }

    // Machines.

    /// A session token for the app on this machine.
    pub async fn host_session(&self, label: &str) -> Result<String> {
        let request = self
            .post("/api/host/session")
            .json(&json!({ "label": label }));
        Ok(self.json::<Session>(request).await?.session)
    }

    /// A login code for an owner without an email sender.
    pub async fn login_code(&self) -> Result<String> {
        let request = self.post("/api/host/login-code");
        Ok(self.json::<LoginCode>(request).await?.code)
    }

    /// With a session token: the machine token of a new machine.
    pub async fn join(&self, host: &str) -> Result<String> {
        let request = self.post("/api/host/join").json(&json!({ "host": host }));
        Ok(self.json::<MachineToken>(request).await?.token)
    }

    /// The secrets with their values.
    pub async fn host_secrets(&self) -> Result<BTreeMap<String, String>> {
        let request = self.get("/api/host/secrets");
        Ok(self.json::<Secrets>(request).await?.secrets)
    }

    /// What waits for the primary. Everything up to `after` is dropped.
    pub async fn inbox(&self, after: u64) -> Result<Vec<InboxItem>> {
        // `guests` says that this version can read their requests.
        let request = self
            .get("/api/host/inbox")
            .query(&[("after", after), ("guests", 1)]);
        Ok(self.json::<Inbox>(request).await?.items)
    }

    /// Posts feed events; sending one again changes nothing.
    pub async fn post_events(&self, events: &[HubEvent]) -> Result<()> {
        let request = self
            .post("/api/host/events")
            .json(&BTreeMap::from([("events", events)]));
        self.done(request).await
    }

    /// Answers the look `id` of an owner.
    pub async fn answer_look(&self, id: &str, seen: &Seen) -> Result<()> {
        let path = format!("/api/host/looks/{}", segment(id));
        self.done(self.post(&path).json(seen)).await
    }

    /// Answers the command `id` of an owner.
    pub async fn answer_command(&self, id: &str, answer: Commanded) -> Result<()> {
        let path = format!("/api/host/looks/{}", segment(id));
        self.done(self.post(&path).json(&answer)).await
    }

    pub async fn put_state(&self, status: &Status) -> Result<()> {
        self.done(self.put("/api/host/state").json(status)).await
    }

    pub async fn post_outcomes(&self, outcomes: &[DeliveryOutcome]) -> Result<()> {
        let request = self
            .post("/api/host/deliveries")
            .json(&BTreeMap::from([("outcomes", outcomes)]));
        self.done(request).await
    }

    /// The files written after `since`.
    pub async fn changes(&self, since: u64) -> Result<Changes> {
        let request = self.get("/api/files/changes").query(&[("since", since)]);
        self.json(request).await
    }

    /// Writes all the changes or, when a path moved on, none of them.
    pub async fn commit(&self, msg: &str, changes: &[FileChange]) -> Result<Commit> {
        #[derive(Serialize)]
        struct Body<'a> {
            msg: &'a str,
            changes: &'a [FileChange],
        }
        let mut request = self.post("/api/files/commit").json(&Body { msg, changes });
        if let Some(host) = self.host() {
            request = request.header(HOST_HEADER, host.clone());
        }
        match self.json(request).await {
            Ok(committed) => Ok(Commit::Applied(committed)),
            Err(Error::Conflict { message, body }) => match body.get("conflicts") {
                Some(paths) => Vec::<String>::deserialize(paths)
                    .map(Commit::Conflicts)
                    .map_err(|error| Error::Decode(error.to_string())),
                None => Err(Error::Conflict { message, body }),
            },
            Err(error) => Err(error),
        }
    }
}
