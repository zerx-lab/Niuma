//! What every part of the daemon shares.

use std::{
    collections::{BTreeMap, VecDeque},
    error, fmt,
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result};
use jiff::{SignedDuration, Timestamp};
use niuma_core::{
    model::{HubEvent, Language, Project, Settings},
    store::Store,
};
use niuma_hub::{Error as HubError, Hub};
use tokio::sync::Notify;

use crate::{
    accounts::Accounts,
    flows::Flows,
    home::{Home, Local, write_atomic},
    resources::Governor,
    run::Runs,
    sync::Mirror,
    tools::Loopback,
    upkeep::Keeper,
};

const SECRETS_AGE: SignedDuration = SignedDuration::from_hours(1);
/// Events per request; the Worker takes up to 200.
const EVENT_BATCH: usize = 200;
/// The wait after a 429 that names none.
const BUSY: Duration = Duration::from_secs(60);

/// Why an edit did not happen, apart from its own errors.
#[derive(Debug)]
pub enum EditError {
    /// Other machines kept writing the files of the edit with this message.
    Contended(String),
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Contended(message) => {
                write!(f, "{message}: other machines kept writing the same files")
            }
        }
    }
}

impl error::Error for EditError {}

/// Values by name.
type Secrets = Arc<BTreeMap<String, String>>;

pub struct Ctx {
    pub home: Home,
    pub local: Local,
    pub hub: Hub,
    pub runs: Runs,
    pub accounts: Accounts,
    pub governor: Governor,
    pub loopback: Loopback,
    pub flows: Flows,
    pub upkeep: Keeper,
    store: Store,
    mirror: tokio::sync::Mutex<Mirror>,
    outbox: Outbox,
    nudge: Notify,
    stopping: AtomicBool,
    settings: Mutex<Option<(Option<FileStamp>, Settings)>>,
    /// The secrets and when they were fetched.
    secrets: Mutex<(Secrets, Option<Timestamp>)>,
    #[cfg(test)]
    clock: Mutex<Option<Timestamp>>,
}

impl Ctx {
    pub async fn open(home: Home, local: Local, hub: Hub) -> Result<Arc<Self>> {
        // First the mirror, which has to see the data folder as it was left.
        let mirror = Mirror::open(&home)?;
        let store = Store::open(home.path("data"))?;
        let outbox = Outbox::open(home.path("outbox.jsonl")).context("cannot read the outbox")?;
        let hub = hub.with_host(&local.host);
        let ctx = Self {
            runs: Runs::default(),
            accounts: Accounts::default(),
            governor: Governor::new(&home),
            loopback: Loopback::start().await?,
            flows: Flows::default(),
            upkeep: Keeper::default(),
            home,
            local,
            hub,
            store,
            mirror: tokio::sync::Mutex::new(mirror),
            outbox,
            nudge: Notify::new(),
            stopping: AtomicBool::new(false),
            settings: Mutex::new(None),
            secrets: Mutex::new((Arc::default(), None)),
            #[cfg(test)]
            clock: Mutex::new(None),
        };
        ctx.fetch_secrets().await;
        Ok(Arc::new(ctx))
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The file as it is now; the last good one if it is damaged.
    pub fn settings(&self) -> Settings {
        let stamp = FileStamp::of(&self.home.path("data/settings.json"));
        let mut cache = lock(&self.settings);
        if let Some((seen, settings)) = &*cache
            && *seen == stamp
        {
            return settings.clone();
        }
        let settings = self.store.settings().unwrap_or_else(|error| {
            tracing::warn!("{error}");
            cache.take().map(|(_, last)| last).unwrap_or_default()
        });
        *cache = Some((stamp, settings.clone()));
        settings
    }

    pub fn projects(&self) -> Vec<Project> {
        match self.store.projects() {
            Ok((projects, problems)) => {
                for problem in problems {
                    tracing::warn!("{problem}");
                }
                projects
            }
            Err(error) => {
                tracing::warn!("{error}");
                Vec::new()
            }
        }
    }

    /// Runs `change`, commits what it wrote and posts what it returned with
    /// it. Offline the files stay and go up later.
    pub async fn edit<T>(
        &self,
        message: &str,
        mut change: impl FnMut(&Store) -> Result<(T, Vec<HubEvent>)>,
    ) -> Result<T> {
        let value = {
            let mut mirror = self.mirror.lock().await;
            let (value, events) = mirror
                .transact(&self.hub, self.now(), message, false, |store| {
                    change(store).map(Some)
                })
                .await?
                .expect("only a claim is refused");
            // Under the lock, so events keep the order of their edits.
            self.outbox.push(events);
            value
        };
        self.outbox.flush(&self.hub, self.now()).await;
        Ok(value)
    }

    /// Like `edit`, but only counts when the hub took it: offline or lost to
    /// another host, the files go back.
    pub async fn claim<T>(
        &self,
        message: &str,
        change: impl FnMut(&Store) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let mut mirror = self.mirror.lock().await;
        mirror
            .transact(&self.hub, self.now(), message, true, change)
            .await
    }

    /// Sends what waits: files not yet at the hub and events not yet posted.
    pub async fn push(&self) -> Result<()> {
        self.edit("sync", |_| Ok(((), Vec::new()))).await
    }

    /// Kept in `outbox.jsonl` until the hub has them.
    pub async fn post(&self, events: Vec<HubEvent>) {
        self.outbox.push(events);
        self.outbox.flush(&self.hub, self.now()).await;
    }

    pub async fn pull(&self) -> Result<()> {
        let moved = {
            let mut mirror = self.mirror.lock().await;
            mirror.pull(&self.hub, self.now()).await?;
            mirror.take_settings_change()
        };
        let now = self.now();
        let stale = moved
            || lock(&self.secrets)
                .1
                .is_none_or(|at| now.duration_since(at) >= SECRETS_AGE);
        if stale {
            self.fetch_secrets().await;
        }
        Ok(())
    }

    /// Tick soon.
    pub fn nudge(&self) {
        self.nudge.notify_one();
    }

    /// Resolves at the next `nudge`, at once if one came since the last wait.
    /// For one waiter: the loop.
    pub async fn nudged(&self) {
        self.nudge.notified().await;
    }

    /// Asks the daemon to stop, and wakes the loop.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        self.nudge();
    }

    pub fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    /// The only clock.
    pub fn now(&self) -> Timestamp {
        #[cfg(test)]
        if let Some(now) = *lock(&self.clock) {
            return now;
        }
        Timestamp::now()
    }

    #[cfg(test)]
    pub fn set_now(&self, now: Timestamp) {
        *lock(&self.clock) = Some(now);
    }

    pub fn secrets(&self) -> Arc<BTreeMap<String, String>> {
        lock(&self.secrets).0.clone()
    }

    /// Replaces each `${NAME}` with the secret of that name.
    pub fn expand(&self, value: &str) -> Result<String> {
        let secrets = self.secrets();
        let mut expanded = String::with_capacity(value.len());
        let mut rest = value;
        while let Some((head, tail)) = rest.split_once("${")
            && let Some((name, tail)) = tail.split_once('}')
        {
            let secret =
                secrets
                    .get(name)
                    .with_context(|| match self.settings().owner.language {
                        Language::Zh => format!("没有名为 {name} 的密钥"),
                        Language::En => format!("there is no secret named {name}"),
                    })?;
            expanded.push_str(head);
            expanded.push_str(secret);
            rest = tail;
        }
        expanded.push_str(rest);
        Ok(expanded)
    }

    /// Keeps the old ones when the hub cannot be asked, and asks again at the
    /// next pull.
    async fn fetch_secrets(&self) {
        let fetched = self.hub.host_secrets().await;
        let mut secrets = lock(&self.secrets);
        match fetched {
            Ok(fresh) => *secrets = (Arc::new(fresh), Some(self.now())),
            Err(error) => {
                tracing::debug!("cannot fetch the secrets: {error}");
                secrets.1 = None;
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Which version of a file is on disk. A write renames a new file over it.
#[derive(PartialEq)]
struct FileStamp {
    modified: Option<SystemTime>,
    length: u64,
    inode: u64,
}

impl FileStamp {
    fn of(path: &std::path::Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        #[cfg(unix)]
        let inode = std::os::unix::fs::MetadataExt::ino(&meta);
        #[cfg(not(unix))]
        let inode = 0;
        Some(Self {
            modified: meta.modified().ok(),
            length: meta.len(),
            inode,
        })
    }
}

/// Events not yet at the hub, in order, mirrored in a file of one per line.
/// The hub ignores an id it has, so sending one again is harmless.
struct Outbox {
    path: PathBuf,
    queue: Mutex<VecDeque<HubEvent>>,
    /// Held while sending; the time until which the hub asked for quiet.
    sending: tokio::sync::Mutex<Timestamp>,
}

impl Outbox {
    fn open(path: PathBuf) -> io::Result<Self> {
        let text = match fs::read(&path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error),
        };
        let mut queue = VecDeque::new();
        let mut torn = false;
        for line in text.lines() {
            match serde_json::from_str(line) {
                Ok(event) => queue.push_back(event),
                Err(error) => {
                    tracing::warn!("dropping an unreadable event of the outbox: {error}");
                    torn = true;
                }
            }
        }
        // A line a crash cut short would swallow the next one appended.
        if torn || !(text.is_empty() || text.ends_with('\n')) {
            write_atomic(&path, &lines(&queue)?)?;
        }
        Ok(Self {
            path,
            queue: Mutex::new(queue),
            sending: tokio::sync::Mutex::new(Timestamp::MIN),
        })
    }

    fn push(&self, events: Vec<HubEvent>) {
        if events.is_empty() {
            return;
        }
        let mut queue = lock(&self.queue);
        let appended = lines(&events).and_then(|bytes| {
            let mut file = OpenOptions::new()
                .append(true)
                .create(true)
                .open(&self.path)?;
            file.write_all(&bytes)?;
            file.sync_data()
        });
        if let Err(error) = appended {
            tracing::error!("cannot write the outbox: {error}");
        }
        queue.extend(events);
    }

    async fn flush(&self, hub: &Hub, now: Timestamp) {
        let mut quiet_until = self.sending.lock().await;
        if now < *quiet_until {
            return;
        }
        let mut limit = EVENT_BATCH;
        loop {
            let batch: Vec<HubEvent> = lock(&self.queue).iter().take(limit).cloned().collect();
            if batch.is_empty() {
                return;
            }
            match hub.post_events(&batch).await {
                Ok(()) => self.sent(batch.len()),
                // One bad event must not hold the others back for ever.
                Err(HubError::Api {
                    status: 400 | 413,
                    message,
                    ..
                }) => {
                    if batch.len() == 1 {
                        tracing::error!("the hub refuses event {}: {message}", batch[0].id);
                        self.sent(1);
                    }
                    limit = 1;
                }
                Err(HubError::Busy { retry_after }) => {
                    *quiet_until = now + retry_after.unwrap_or(BUSY);
                    return;
                }
                Err(error) => {
                    tracing::debug!("events wait in the outbox: {error}");
                    return;
                }
            }
        }
    }

    /// Drops the first `count` events. Only `flush` takes from the front.
    fn sent(&self, count: usize) {
        let mut queue = lock(&self.queue);
        queue.drain(..count);
        if let Err(error) = lines(&*queue).and_then(|bytes| write_atomic(&self.path, &bytes)) {
            tracing::error!("cannot write the outbox: {error}");
        }
    }
}

fn lines<'a>(events: impl IntoIterator<Item = &'a HubEvent>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for event in events {
        serde_json::to_writer(&mut bytes, event)?;
        bytes.push(b'\n');
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use niuma_core::model::{EventKind, HubEvent};

    use super::Ctx;
    use crate::{events, testing};

    #[tokio::test]
    async fn events_left_in_the_outbox_are_posted_once_after_a_restart() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        hub.set_offline(true);
        let now = ctx.now();
        ctx.edit("note", |store| {
            store.write("memory/focus.md", "note\n")?;
            let event = events::say(EventKind::Notice, "lead", "noted").build(now);
            Ok(((), vec![event]))
        })
        .await
        .unwrap();
        assert!(hub.events().is_empty());

        let (home, local, client) = (ctx.home.clone(), ctx.local.clone(), ctx.hub.clone());
        drop(ctx);
        hub.set_offline(false);
        let ctx = Ctx::open(home, local, client).await.unwrap();
        ctx.push().await.unwrap();
        ctx.push().await.unwrap();

        let posted: Vec<String> = hub
            .events()
            .into_iter()
            .map(|event: HubEvent| event.text)
            .collect();
        assert_eq!(posted, ["noted"]);
        assert_eq!(std::fs::read(ctx.home.path("outbox.jsonl")).unwrap(), b"");
    }
}
