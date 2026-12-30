//! A stand-in for the Worker on 127.0.0.1 and contexts that talk to it. It
//! speaks what `niuma_hub` asks of the machine routes, with the
//! compare-and-swap of `cloud/src/files.ts`.

#![allow(dead_code, reason = "each module's tests use their own part of it")]

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use niuma_core::model::{DeliveryOutcome, HubEvent, InboxItem, InboxKind, Status};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

use crate::{
    ctx::Ctx,
    home::{Home, Local},
    sync::sha,
};

const TOKEN: &str = "test-token";

#[derive(Default)]
struct State {
    offline: bool,
    rev: u64,
    files: BTreeMap<String, Stored>,
    events: Vec<HubEvent>,
    seq: u64,
    inbox: Vec<InboxItem>,
    status: Option<Status>,
    deliveries: Vec<DeliveryOutcome>,
    secrets: BTreeMap<String, String>,
    /// Homes of the contexts, removed with the hub.
    homes: Vec<PathBuf>,
}

/// A file or its tombstone.
struct Stored {
    version: u64,
    rev: u64,
    content: Option<Vec<u8>>,
}

pub struct Hub {
    url: String,
    state: Arc<Mutex<State>>,
    server: JoinHandle<()>,
}

/// A context on this hub in a temporary home. The primary's task ids have no
/// tag; another host's is its first letter.
pub async fn ctx(hub: &Hub, host: &str, primary: bool) -> Arc<Ctx> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "niumad-test-{}-{}-{:08x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
        rand::random::<u32>(),
    ));
    lock(&hub.state).homes.push(root.clone());
    let home = Home::at(root).unwrap();
    let local = Local {
        hub: hub.url.clone(),
        token: TOKEN.to_owned(),
        host: host.to_owned(),
        primary,
        tag: host
            .chars()
            .find(char::is_ascii_alphabetic)
            .filter(|_| !primary)
            .map(|letter| letter.to_ascii_uppercase()),
        caps: Vec::new(),
    };
    let client = niuma_hub::Hub::new(&local.hub, Some(local.token.clone()));
    Ctx::open(home, local, client).await.unwrap()
}

impl Hub {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::<Mutex<State>>::default();
        let server = tokio::spawn(serve(listener, state.clone()));
        Self { url, state, server }
    }

    /// The posted events, in the order they came, each id once.
    pub fn events(&self) -> Vec<HubEvent> {
        lock(&self.state).events.clone()
    }

    /// The files that exist, by path.
    pub fn files(&self) -> BTreeMap<String, String> {
        lock(&self.state)
            .files
            .iter()
            .filter_map(|(path, file)| {
                let content = file.content.as_deref()?;
                Some((path.clone(), String::from_utf8_lossy(content).into_owned()))
            })
            .collect()
    }

    /// Writes a file as another machine would.
    pub fn put_file(&self, path: &str, text: &str) {
        lock(&self.state).store(path, Some(text.as_bytes().to_vec()));
    }

    pub fn push_inbox(&self, kind: InboxKind) -> u64 {
        let mut state = lock(&self.state);
        state.seq += 1;
        let seq = state.seq;
        state.inbox.push(InboxItem { seq, what: kind });
        seq
    }

    /// What the primary has not acknowledged.
    pub fn inbox(&self) -> Vec<InboxItem> {
        lock(&self.state).inbox.clone()
    }

    /// The last published status.
    pub fn state(&self) -> Option<Status> {
        lock(&self.state).status.clone()
    }

    /// The posted delivery outcomes.
    pub fn deliveries(&self) -> Vec<DeliveryOutcome> {
        lock(&self.state).deliveries.clone()
    }

    pub fn put_secret(&self, name: &str, value: &str) {
        lock(&self.state)
            .secrets
            .insert(name.to_owned(), value.to_owned());
    }

    /// Offline, every connection is closed unanswered.
    pub fn set_offline(&self, offline: bool) {
        lock(&self.state).offline = offline;
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.server.abort();
        for home in &lock(&self.state).homes {
            // A leftover temporary folder fails no test.
            let _ = std::fs::remove_dir_all(home);
        }
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn serve(listener: TcpListener, state: Arc<Mutex<State>>) {
    while let Ok((socket, _)) = listener.accept().await {
        if !lock(&state).offline {
            tokio::spawn(answer(socket, state.clone()));
        }
    }
}

/// Answers one request and closes. A client that goes away is left.
async fn answer(mut socket: TcpStream, state: Arc<Mutex<State>>) {
    let mut request = Vec::new();
    let mut chunk = [0; 8192];
    let (head, start, length) = loop {
        match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => request.extend_from_slice(&chunk[..read]),
        }
        let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&request[..end]).into_owned();
        let length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())?
            })
            .unwrap_or(0);
        break (head, end + 4, length);
    };
    while request.len() < start + length {
        match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => request.extend_from_slice(&chunk[..read]),
        }
    }
    let mut words = head.split_whitespace();
    let (Some(method), Some(target)) = (words.next(), words.next()) else {
        return;
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let (status, body) = lock(&state).route(method, path, query, &request[start..]);
    let body = body.to_string();
    let response = format!(
        "HTTP/1.1 {status} -\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    // The client may have given up already.
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.shutdown().await;
}

#[derive(Deserialize)]
struct CommitBody {
    changes: Vec<Change>,
}

#[derive(Deserialize)]
struct Change {
    path: String,
    base_version: u64,
    #[serde(default)]
    content: Option<String>,
}

#[derive(Deserialize)]
struct Events {
    events: Vec<HubEvent>,
}

#[derive(Deserialize)]
struct Outcomes {
    outcomes: Vec<DeliveryOutcome>,
}

impl State {
    fn route(&mut self, method: &str, path: &str, query: &str, body: &[u8]) -> (u16, Value) {
        let number = |name: &str| {
            query
                .split('&')
                .find_map(|pair| {
                    pair.strip_prefix(name)?
                        .strip_prefix('=')?
                        .parse::<u64>()
                        .ok()
                })
                .unwrap_or(0)
        };
        let bad = || {
            (
                400,
                json!({ "error": "bad_request", "message": "unreadable body" }),
            )
        };
        match (method, path) {
            ("GET", "/api/files/changes") => (200, self.changes(number("since"))),
            ("POST", "/api/files/commit") => {
                serde_json::from_slice(body).map_or_else(|_| bad(), |body| self.commit(body))
            }
            ("POST", "/api/host/events") => {
                let Ok(Events { events }) = serde_json::from_slice(body) else {
                    return bad();
                };
                for event in events {
                    if !self.events.iter().any(|known| known.id == event.id) {
                        self.events.push(event);
                    }
                }
                (200, json!({}))
            }
            ("GET", "/api/host/secrets") => (200, json!({ "secrets": self.secrets })),
            ("GET", "/api/host/inbox") => {
                let after = number("after");
                self.inbox.retain(|item| item.seq > after);
                (200, json!({ "items": self.inbox }))
            }
            ("PUT", "/api/host/state") => {
                let Ok(status) = serde_json::from_slice(body) else {
                    return bad();
                };
                self.status = Some(status);
                (200, json!({}))
            }
            ("POST", "/api/host/deliveries") => {
                let Ok(Outcomes { outcomes }) = serde_json::from_slice(body) else {
                    return bad();
                };
                self.deliveries.extend(outcomes);
                (200, json!({}))
            }
            _ => (404, json!({ "error": "not_found", "message": "not found" })),
        }
    }

    fn changes(&self, since: u64) -> Value {
        let mut rows: Vec<(&String, &Stored)> = self
            .files
            .iter()
            .filter(|(_, file)| file.rev > since)
            .collect();
        rows.sort_by_key(|(_, file)| file.rev);
        let rev = rows.last().map_or(since, |(_, file)| file.rev);
        let files: Vec<Value> = rows
            .into_iter()
            .map(|(path, file)| {
                json!({
                    "path": path,
                    "version": file.version,
                    "hash": file.content.as_deref().map(sha),
                    "deleted": file.content.is_none(),
                    "content": file.content.as_deref().map(|content| STANDARD.encode(content)),
                    "rev": file.rev,
                })
            })
            .collect();
        json!({ "rev": rev, "more": false, "files": files })
    }

    /// Checks every base, then applies all.
    fn commit(&mut self, body: CommitBody) -> (u16, Value) {
        let conflicts: Vec<&str> = body
            .changes
            .iter()
            .filter(|change| {
                let live = self
                    .files
                    .get(&change.path)
                    .filter(|file| file.content.is_some())
                    .map_or(0, |file| file.version);
                live != change.base_version
            })
            .map(|change| change.path.as_str())
            .collect();
        if !conflicts.is_empty() {
            return (
                409,
                json!({ "error": "conflict", "message": "another write came first", "conflicts": conflicts }),
            );
        }
        let files: Vec<Value> = body
            .changes
            .into_iter()
            .map(|change| {
                let content = change
                    .content
                    .and_then(|content| STANDARD.decode(content).ok());
                let hash = content.as_deref().map(sha);
                let deleted = content.is_none();
                let version = self.store(&change.path, content);
                json!({ "path": change.path, "version": version, "hash": hash, "deleted": deleted })
            })
            .collect();
        (200, json!({ "rev": self.rev, "files": files }))
    }

    /// Writes or deletes and returns the path's version.
    fn store(&mut self, path: &str, content: Option<Vec<u8>>) -> u64 {
        let old = self.files.get(path);
        let version = old.map_or(0, |file| file.version);
        if content.is_none() && old.is_none_or(|file| file.content.is_none()) {
            return version;
        }
        self.rev += 1;
        let file = Stored {
            version: version + 1,
            rev: self.rev,
            content,
        };
        self.files.insert(path.to_owned(), file);
        version + 1
    }
}
