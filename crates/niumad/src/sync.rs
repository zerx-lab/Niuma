//! The mirror of the shared data folder, after Noop's `sync.ts` and
//! `integrity.ts`. `data/` holds the files, `sync.json` what the hub had of
//! each when the two last agreed, and `sync-base/` that content: to undo an
//! edit, to merge appended lines and to replace a damaged file.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write as _,
    fs::{self, Metadata},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use anyhow::{Context as _, Result};
use jiff::{SignedDuration, Timestamp};
use niuma_core::{
    doc,
    model::{Language, TaskState},
    schedule,
    store::Store,
};
use niuma_hub::{Commit, Committed, Error as HubError, FileChange, Hub, RemoteFile};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use sha2::{Digest, Sha256};

use crate::{
    ctx::EditError,
    home::{Home, write_atomic},
};

/// A larger file stays on this machine; the Worker would refuse it.
const MAX_FILE: u64 = 1_500_000;
/// Text never holds this many NULs in a row; a torn write leaves whole blocks
/// of them.
const NUL_RUN: usize = 64;
/// How often heartbeats and journals go up on their own.
const LAZY: SignedDuration = SignedDuration::from_mins(5);
/// A file written more recently may keep its time through the next rewrite.
const SETTLE: Duration = Duration::from_secs(2);
/// The wait after a 429 that names none.
const BUSY: Duration = Duration::from_secs(60);
/// How often an edit is run again before it gives up.
const RERUNS: u32 = 4;

#[derive(Default, Serialize, Deserialize)]
struct State {
    /// `since` of the next pull.
    rev: u64,
    files: BTreeMap<String, Entry>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    /// The hub's version.
    v: u64,
    /// SHA-256 of the content at `v`; none when the file was deleted.
    h: Option<String>,
    /// Modification time and size of the local file when it was last seen to
    /// hold that content; without a time the next scan reads it.
    m: Option<u64>,
    s: u64,
}

pub struct Mirror {
    data: PathBuf,
    base: PathBuf,
    state_file: PathBuf,
    store: Store,
    state: State,
    /// Heartbeats and journals wait until then, unless something else goes up.
    lazy_after: Timestamp,
    /// The hub asked for quiet until then.
    busy_until: Timestamp,
    /// Damaged files without a good copy, by the hash of the damage.
    broken: HashMap<String, String>,
    settings_moved: bool,
}

impl Mirror {
    pub fn open(home: &Home) -> Result<Self> {
        let data = home.path("data");
        // Without its folders the data folder was removed as a whole, which
        // is not a deletion of every file: start over.
        let fresh = !data.join("tasks").is_dir();
        let store = Store::open(&data)?;
        let state_file = home.path("sync.json");
        let saved = if fresh { None } else { read(&state_file)? };
        let state = saved
            .and_then(|bytes| {
                serde_json::from_slice(&bytes)
                    .inspect_err(|error| tracing::warn!("sync.json is damaged: {error}"))
                    .ok()
            })
            .unwrap_or_default();
        Ok(Self {
            data,
            base: home.path("sync-base"),
            state_file,
            store,
            state,
            lazy_after: Timestamp::MIN,
            busy_until: Timestamp::MIN,
            broken: HashMap::new(),
            settings_moved: false,
        })
    }

    /// Whether a pull has brought new settings since the last call.
    pub fn take_settings_change(&mut self) -> bool {
        std::mem::take(&mut self.settings_moved)
    }

    /// Applies what the hub has that is newer. A local change that has not
    /// gone up stays, unless the hub's file changed too: then appended lines
    /// merge, and anything else gives way and leaves a line in the journal.
    pub async fn pull(&mut self, hub: &Hub, now: Timestamp) -> Result<()> {
        if now < self.busy_until {
            let retry_after = self.busy_until.duration_since(now).unsigned_abs();
            return Err(HubError::Busy {
                retry_after: Some(retry_after),
            }
            .into());
        }
        loop {
            let page = match hub.changes(self.state.rev).await {
                Ok(page) => page,
                Err(error) => {
                    self.quiet(&error, &[], now);
                    return Err(error.into());
                }
            };
            let more = page.more && page.rev > self.state.rev;
            let moved = !page.files.is_empty() || page.rev != self.state.rev;
            let mut lost = Vec::new();
            for file in page.files {
                self.apply(file, &mut lost)?;
            }
            if moved {
                self.state.rev = page.rev;
                self.save()?;
            }
            if !lost.is_empty() {
                self.journal_lost(&lost, now)?;
            }
            if !more {
                return Ok(());
            }
        }
    }

    /// Runs `change` and commits what it wrote, along with what was waiting.
    /// On a conflict its writes are undone, the hub's files taken and `change`
    /// run again.
    ///
    /// A claim counts only once the hub took it: else its writes are undone
    /// and the answer is none, as when `change` answers none.
    pub async fn transact<R>(
        &mut self,
        hub: &Hub,
        now: Timestamp,
        message: &str,
        claim: bool,
        mut change: impl FnMut(&Store) -> Result<Option<R>>,
    ) -> Result<Option<R>> {
        if claim && now < self.busy_until {
            return Ok(None);
        }
        let mut reruns = 0;
        loop {
            let before = self.scan(true)?;
            let result = change(&self.store);
            let after = self.scan(false)?;
            let written = written(&before, &after);
            let value = match result {
                Ok(Some(value)) => value,
                refused => {
                    self.restore(&written, &before)?;
                    return refused;
                }
            };
            if claim && written.is_empty() {
                return Ok(Some(value));
            }
            let send = self.due(after, now, claim);
            if send.is_empty() {
                return Ok(Some(value));
            }
            let answer = hub.commit(message, &send).await;
            match answer {
                Ok(Commit::Applied(done)) => {
                    self.record(send, done, now)?;
                    return Ok(Some(value));
                }
                Ok(Commit::Conflicts(paths)) => {
                    // Before the pull, which must find only what was waiting.
                    self.restore(&written, &before)?;
                    let lost = claim && !paths.iter().all(|path| append_only(path));
                    let pulled = self.resync(hub, &paths, now).await;
                    if lost {
                        if let Err(error) = pulled {
                            tracing::warn!("{message}: {error:#}");
                        }
                        return Ok(None);
                    }
                    pulled?;
                    if reruns == RERUNS {
                        if claim {
                            return Ok(None);
                        }
                        return Err(EditError::Contended(message.to_owned()).into());
                    }
                    reruns += 1;
                }
                Err(error) => {
                    self.quiet(&error, &send, now);
                    if claim {
                        self.restore(&written, &before)?;
                    }
                    return match error {
                        HubError::Offline | HubError::Busy { .. } => Ok((!claim).then_some(value)),
                        error if claim => Err(error.into()),
                        error => {
                            // The files stay; the next commit sends them again.
                            tracing::warn!("{message}: {error}");
                            Ok(Some(value))
                        }
                    };
                }
            }
        }
    }

    /// What of the local changes to send now.
    fn due(&self, changes: Vec<FileChange>, now: Timestamp, claim: bool) -> Vec<FileChange> {
        let wanted =
            claim || now >= self.lazy_after || changes.iter().any(|change| !lazy(&change.path));
        if wanted && now >= self.busy_until {
            changes
        } else {
            Vec::new()
        }
    }

    fn quiet(&mut self, error: &HubError, sent: &[FileChange], now: Timestamp) {
        let HubError::Busy { retry_after } = error else {
            return;
        };
        let until = now + retry_after.unwrap_or(BUSY);
        // Short of budget the Worker refuses heartbeats and journals alone.
        if !sent.is_empty() && sent.iter().all(|change| lazy(&change.path)) {
            self.lazy_after = until;
        } else {
            self.busy_until = until;
        }
    }

    /// The local changes against what the hub had, sorted by path. With
    /// `repair`, a damaged file gets the hub's content back instead.
    fn scan(&mut self, repair: bool) -> Result<Vec<FileChange>> {
        let mut found = Vec::new();
        walk(&self.data, "", &mut found).context("cannot read the data folder")?;
        let mut present = HashSet::with_capacity(found.len());
        let mut changes = Vec::new();
        for (path, meta) in found {
            let entry = self.state.files.get(&path);
            let unchanged = entry.is_some_and(|entry| {
                entry.h.is_some()
                    && entry.m.is_some()
                    && entry.m == modified(&meta)
                    && entry.s == meta.len()
            });
            if unchanged || meta.len() > MAX_FILE {
                if !unchanged {
                    tracing::debug!("{path} is too large to share");
                }
                present.insert(path);
                continue;
            }
            let full = self.data.join(&path);
            let Some(content) = read(&full)? else {
                continue;
            };
            present.insert(path.clone());
            let hash = sha(&content);
            let synced = entry.and_then(|entry| entry.h.clone());
            if synced.as_deref() == Some(hash.as_str()) {
                if let Some(entry) = self.state.files.get_mut(&path) {
                    entry.m = settled(&meta);
                    entry.s = meta.len();
                }
                continue;
            }
            if self.broken.get(&path) == Some(&hash) {
                continue;
            }
            if repair {
                let base = synced
                    .as_deref()
                    .and_then(|hash| self.base_content(&path, hash));
                if damaged(&path, &content, base.as_deref()) {
                    if let Some(good) = base {
                        tracing::warn!("{path} is damaged; taking the hub's copy back");
                        write_atomic(&full, &good)?;
                    } else {
                        tracing::warn!("{path} is damaged and is not sent");
                        if synced.is_some() {
                            self.forget(&path);
                            self.save()?;
                        }
                        self.broken.insert(path, hash);
                    }
                    continue;
                }
            }
            let base_version = match self.state.files.get(&path) {
                Some(entry) if entry.h.is_some() => entry.v,
                _ => 0,
            };
            changes.push(FileChange {
                path,
                base_version,
                content: Some(content),
            });
        }
        for (path, entry) in &self.state.files {
            if entry.h.is_some() && !present.contains(path) {
                changes.push(FileChange {
                    path: path.clone(),
                    base_version: entry.v,
                    content: None,
                });
            }
        }
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(changes)
    }

    /// Puts the written files back as they were: waiting changes as `before`
    /// has them, the rest as the hub has them.
    fn restore(&mut self, written: &[String], before: &[FileChange]) -> Result<()> {
        for path in written {
            let content = if let Some(pending) = find(before, path) {
                pending.content.as_deref().map(Cow::Borrowed)
            } else if let Some(hash) = self.state.files.get(path).and_then(|entry| entry.h.clone())
            {
                let base = self.base_content(path, &hash);
                if base.is_none() {
                    self.forget(path);
                }
                base.map(Cow::Owned)
            } else {
                None
            };
            let full = self.data.join(path);
            match content {
                Some(content) => write_atomic(&full, &content),
                None => remove(&full),
            }
            .with_context(|| format!("cannot restore {path}"))?;
        }
        Ok(())
    }

    fn record(&mut self, sent: Vec<FileChange>, done: Committed, now: Timestamp) -> Result<()> {
        if sent.iter().any(|change| lazy(&change.path)) {
            self.lazy_after = now + LAZY;
        }
        let versions: HashMap<String, u64> = done
            .files
            .into_iter()
            .map(|file| (file.path, file.version))
            .collect();
        for change in sent {
            if let Some(&version) = versions.get(&change.path) {
                self.set_synced(&change.path, version, change.content.as_deref())?;
            }
        }
        self.save()
    }

    /// Pulls after a conflict. A path the pull said nothing new about is one
    /// `sync.json` is wrong about, so it is learned again from the start.
    async fn resync(&mut self, hub: &Hub, conflicts: &[String], now: Timestamp) -> Result<()> {
        let version = |state: &State, path: &str| state.files.get(path).map(|entry| entry.v);
        let known: Vec<Option<u64>> = conflicts
            .iter()
            .map(|path| version(&self.state, path))
            .collect();
        self.pull(hub, now).await?;
        let mut stale = false;
        for (path, known) in conflicts.iter().zip(known) {
            if version(&self.state, path) == known {
                self.forget(path);
                stale = true;
            }
        }
        if stale {
            self.pull(hub, now).await?;
        }
        Ok(())
    }

    fn apply(&mut self, file: RemoteFile, lost: &mut Vec<String>) -> Result<()> {
        let RemoteFile {
            path,
            version,
            deleted,
            content,
            ..
        } = file;
        let entry = self.state.files.get(&path);
        // Seen already, our own commits among them.
        if !in_layout(&path) || entry.is_some_and(|entry| entry.v >= version) {
            return Ok(());
        }
        let synced = entry.and_then(|entry| entry.h.clone());
        let remote = (!deleted).then(|| content.unwrap_or_default());
        let full = self.data.join(&path);
        let local = read(&full)?;
        let base = synced
            .as_deref()
            .and_then(|hash| self.base_content(&path, hash));
        let damaged_local = local
            .as_deref()
            .is_some_and(|local| damaged(&path, local, base.as_deref()));
        if let (Some(remote), Some(_)) = (&remote, &local)
            && !damaged_local
            && damaged(&path, remote, None)
        {
            // A damaged version never replaces a good file; the next commit
            // puts the good one over it.
            tracing::warn!("the hub's {path} is damaged; keeping this machine's");
            let entry = Entry {
                v: version,
                h: Some(sha(remote)),
                m: None,
                s: 0,
            };
            self.state.files.insert(path, entry);
            return Ok(());
        }
        if local != remote {
            let pending = !damaged_local && local.as_deref().map(sha) != synced;
            let next = match (&local, &remote) {
                (Some(local), Some(remote)) if pending && append_only(&path) => {
                    Some(Cow::Owned(merge(base.as_deref(), local, remote)))
                }
                _ => {
                    if pending {
                        lost.push(path.clone());
                    }
                    remote.as_deref().map(Cow::Borrowed)
                }
            };
            match next {
                Some(next) => write_atomic(&full, &next),
                None => remove(&full),
            }
            .with_context(|| format!("cannot apply {path}"))?;
        }
        self.settings_moved |= path == "settings.json";
        self.set_synced(&path, version, remote.as_deref())
    }

    /// Records that the hub has `content` at `version`.
    fn set_synced(&mut self, path: &str, version: u64, content: Option<&[u8]>) -> Result<()> {
        let base = self.base.join(path);
        match content {
            Some(content) => write_atomic(&base, content),
            None => remove(&base),
        }
        .with_context(|| format!("cannot keep the synced copy of {path}"))?;
        let entry = Entry {
            v: version,
            h: content.map(sha),
            m: None,
            s: 0,
        };
        self.state.files.insert(path.to_owned(), entry);
        Ok(())
    }

    fn forget(&mut self, path: &str) {
        self.state.files.remove(path);
        self.state.rev = 0;
    }

    /// The content with that hash, if `sync-base/` still has it.
    fn base_content(&self, path: &str, hash: &str) -> Option<Vec<u8>> {
        fs::read(self.base.join(path))
            .ok()
            .filter(|content| sha(content) == hash)
    }

    fn journal_lost(&self, lost: &[String], now: Timestamp) -> Result<()> {
        let settings = self.store.settings().unwrap_or_default();
        let paths = lost.join(", ");
        let line = match settings.owner.language {
            Language::Zh => format!("同步冲突：本机未上传的改动已放弃，以云端为准：{paths}"),
            Language::En => {
                format!("sync conflict: dropped local changes that had not gone up: {paths}")
            }
        };
        let now = now.to_zoned_datetime(schedule::zone(&settings.owner.timezone));
        Ok(self.store.journal(&now, &line)?)
    }

    fn save(&self) -> Result<()> {
        write_atomic(&self.state_file, &serde_json::to_vec(&self.state)?)
            .context("cannot write sync.json")
    }
}

/// Whether the path is one of the data folder's files. See
/// `docs/architecture.md`.
fn in_layout(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    // A leading dot also rules out `.` and `..`.
    if parts
        .iter()
        .any(|part| part.is_empty() || part.starts_with('.') || part.contains(['\\', '\0']))
    {
        return false;
    }
    let md = |name: &str| name.ends_with(".md");
    let json = |name: &str| name.ends_with(".json");
    match *parts.as_slice() {
        ["settings.json"] => true,
        ["projects", name] | ["fleet", "hosts", name] => json(name),
        ["tasks", state, name] => {
            md(name) && TaskState::ALL.iter().any(|known| known.as_str() == state)
        }
        ["decisions", "open" | "closed", name]
        | ["memory", name]
        | ["memory", "projects", name]
        | ["policies", name]
        | ["journal", name]
        | ["reports", _, name] => md(name),
        ["agents", _, "profile.md" | "memory.md"] => true,
        ["flows", _, name] => md(name) || json(name) || name.ends_with(".ts"),
        _ => false,
    }
}

/// Files that only gain lines, so any two versions merge.
fn append_only(path: &str) -> bool {
    path.starts_with("journal/") || matches!(path, "memory/lessons.md" | "memory/judge-feedback.md")
}

/// Files rewritten so often that they wait.
fn lazy(path: &str) -> bool {
    path.starts_with("fleet/") || path.starts_with("journal/")
}

/// What a crash or a power cut leaves of a file. `synced` is what it held when
/// the hub last had it.
fn damaged(path: &str, bytes: &[u8], synced: Option<&[u8]>) -> bool {
    if bytes.is_empty() {
        return synced.is_some_and(|synced| !synced.is_empty());
    }
    if bytes.iter().all(|byte| *byte == 0)
        || bytes
            .split(|byte| *byte != 0)
            .any(|run| run.len() >= NUL_RUN)
    {
        return true;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return true;
    };
    if path.ends_with(".json") {
        return serde_json::from_str::<IgnoredAny>(text).is_err();
    }
    let document = path.starts_with("tasks/") || path.starts_with("decisions/");
    // These only grow or change at the top, so a mere beginning lost its end.
    let cut =
        || synced.is_some_and(|synced| synced.len() > bytes.len() && synced.starts_with(bytes));
    document && doc::parse::<IgnoredAny>(text).is_err() || (document || append_only(path)) && cut()
}

/// The hub's version, then the lines this machine added to `base` that the
/// hub's does not have.
fn merge(base: Option<&[u8]>, local: &[u8], remote: &[u8]) -> Vec<u8> {
    fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
        bytes
            .split_inclusive(|byte| *byte == b'\n')
            .map(|line| line.strip_suffix(b"\n").unwrap_or(line))
    }
    fn count(bytes: &[u8]) -> HashMap<&[u8], usize> {
        let mut counts: HashMap<&[u8], usize> = HashMap::new();
        for line in lines(bytes) {
            *counts.entry(line).or_default() += 1;
        }
        counts
    }
    // How many of each line are not new here.
    let mut known = count(base.unwrap_or_default());
    for (line, theirs) in count(remote) {
        let mine = known.entry(line).or_default();
        *mine = theirs.max(*mine);
    }
    let mut merged = remote.to_vec();
    if !merged.is_empty() && !merged.ends_with(b"\n") {
        merged.push(b'\n');
    }
    for line in lines(local) {
        match known.get_mut(line) {
            Some(count) if *count > 0 => *count -= 1,
            _ => {
                merged.extend_from_slice(line);
                merged.push(b'\n');
            }
        }
    }
    merged
}

fn find<'a>(changes: &'a [FileChange], path: &str) -> Option<&'a FileChange> {
    changes
        .binary_search_by(|change| change.path.as_str().cmp(path))
        .ok()
        .map(|index| &changes[index])
}

/// The paths an edit wrote: those whose waiting change differs after it.
fn written(before: &[FileChange], after: &[FileChange]) -> Vec<String> {
    let changed = after
        .iter()
        .filter(|new| find(before, &new.path).is_none_or(|old| old.content != new.content));
    let settled = before.iter().filter(|old| find(after, &old.path).is_none());
    changed
        .chain(settled)
        .map(|change| change.path.clone())
        .collect()
}

fn walk(dir: &Path, prefix: &str, found: &mut Vec<(String, Metadata)>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        // Hidden names stay here; the temporary files of writes are among them.
        let Some(name) = name.to_str().filter(|name| !name.starts_with('.')) else {
            continue;
        };
        let path = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(&entry.path(), &path, found)?;
        } else if kind.is_file() && in_layout(&path) {
            found.push((path, entry.metadata()?));
        }
    }
    Ok(())
}

fn modified(meta: &Metadata) -> Option<u64> {
    let since = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(since.as_nanos()).ok()
}

/// The time to remember a file by, none while it is too fresh to be trusted.
fn settled(meta: &Metadata) -> Option<u64> {
    let age = meta.modified().ok()?.elapsed().ok()?;
    if age < SETTLE { None } else { modified(meta) }
}

pub(crate) fn sha(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes).iter() {
        // Writing to a `String` cannot fail.
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use niuma_core::{
        model::{Task, TaskMeta, TaskState},
        store::Store,
    };
    use serde_json::json;

    use crate::{ctx::Ctx, testing};

    const TASK: &str = "tasks/inbox/T-0001.md";
    const FOCUS: &str = "memory/focus.md";
    const DAY: &str = "journal/2026-01-01.md";

    fn task() -> Task {
        let meta: TaskMeta = serde_json::from_value(json!({
            "id": "T-0001",
            "title": "demo",
            "member": "lead",
            "source": "owner",
            "created": "2026-01-01T00:00:00Z",
            "updated": "2026-01-01T00:00:00Z",
        }))
        .unwrap();
        Task {
            state: TaskState::Inbox,
            meta,
            body: "Do it.\n".to_owned(),
        }
    }

    async fn write(ctx: &Ctx, path: &str, text: &str) {
        ctx.edit("write", |store| {
            store.write(path, text)?;
            Ok(((), Vec::new()))
        })
        .await
        .unwrap();
    }

    async fn append(ctx: &Ctx, path: &str, line: &str) {
        ctx.edit("append", |store| {
            store.append_line(path, line)?;
            Ok(((), Vec::new()))
        })
        .await
        .unwrap();
    }

    async fn create_task(ctx: &Ctx) {
        ctx.edit("create", |store| {
            store.put_task(&task())?;
            Ok(((), Vec::new()))
        })
        .await
        .unwrap();
    }

    async fn claim(ctx: &Arc<Ctx>) -> Option<()> {
        let host = ctx.local.host.clone();
        ctx.claim("claim", |store: &Store| {
            let Some(mut task) = store.task("T-0001")? else {
                return Ok(None);
            };
            if task.state != TaskState::Inbox {
                return Ok(None);
            }
            task.state = TaskState::Active;
            task.meta.claimed_by = Some(host.clone());
            store.put_task(&task)?;
            Ok(Some(()))
        })
        .await
        .unwrap()
    }

    fn local(ctx: &Ctx, path: &str) -> String {
        ctx.store().read(path).unwrap().unwrap_or_default()
    }

    #[tokio::test]
    async fn only_one_of_two_claims_wins() {
        let hub = testing::Hub::start().await;
        let mac = testing::ctx(&hub, "mac", true).await;
        let box_ = testing::ctx(&hub, "box", false).await;
        create_task(&mac).await;
        box_.pull().await.unwrap();

        let (first, second) = tokio::join!(claim(&mac), claim(&box_));

        assert_ne!(first.is_some(), second.is_some());
        let (winner, loser) = match first {
            Some(()) => (&mac, &box_),
            None => (&box_, &mac),
        };
        let files = hub.files();
        assert!(!files.contains_key(TASK));
        let active = &files["tasks/active/T-0001.md"];
        assert!(active.contains(&format!("claimed_by: {}", winner.local.host)));
        assert_eq!(&local(loser, "tasks/active/T-0001.md"), active);
        assert_eq!(local(loser, TASK), "");
    }

    #[tokio::test]
    async fn a_conflicting_edit_runs_again_on_the_hubs_files() {
        let hub = testing::Hub::start().await;
        let mac = testing::ctx(&hub, "mac", true).await;
        let box_ = testing::ctx(&hub, "box", false).await;
        write(&mac, FOCUS, "start\n").await;
        box_.pull().await.unwrap();
        append(&mac, FOCUS, "from mac").await;

        let mut runs = 0;
        box_.edit("append", |store| {
            runs += 1;
            store.append_line(FOCUS, "from box")?;
            Ok(((), Vec::new()))
        })
        .await
        .unwrap();

        assert_eq!(runs, 2);
        assert_eq!(hub.files()[FOCUS], "start\nfrom mac\nfrom box\n");
        assert_eq!(local(&box_, FOCUS), "start\nfrom mac\nfrom box\n");
    }

    #[tokio::test]
    async fn waiting_journal_lines_merge_with_the_hubs() {
        let hub = testing::Hub::start().await;
        let mac = testing::ctx(&hub, "mac", true).await;
        let box_ = testing::ctx(&hub, "box", false).await;
        hub.set_offline(true);
        append(&box_, DAY, "- box").await;
        hub.set_offline(false);
        append(&mac, DAY, "- mac").await;

        box_.push().await.unwrap();

        assert_eq!(hub.files()[DAY], "- mac\n- box\n");
        assert_eq!(local(&box_, DAY), "- mac\n- box\n");
    }

    #[tokio::test]
    async fn an_offline_edit_goes_up_later() {
        let hub = testing::Hub::start().await;
        let mac = testing::ctx(&hub, "mac", true).await;
        hub.set_offline(true);
        write(&mac, FOCUS, "offline\n").await;
        assert!(!hub.files().contains_key(FOCUS));

        hub.set_offline(false);
        mac.push().await.unwrap();

        assert_eq!(hub.files()[FOCUS], "offline\n");
    }

    #[tokio::test]
    async fn an_offline_change_loses_to_the_hub_and_leaves_one_journal_line() {
        let hub = testing::Hub::start().await;
        let mac = testing::ctx(&hub, "mac", true).await;
        let box_ = testing::ctx(&hub, "box", false).await;
        write(&mac, FOCUS, "start\n").await;
        box_.pull().await.unwrap();
        box_.set_now("2026-01-02T03:00:00Z".parse().unwrap());
        hub.set_offline(true);
        write(&box_, FOCUS, "box\n").await;
        hub.set_offline(false);
        write(&mac, FOCUS, "mac\n").await;

        box_.pull().await.unwrap();
        box_.pull().await.unwrap();

        assert_eq!(local(&box_, FOCUS), "mac\n");
        let journal = local(&box_, "journal/2026-01-02.md");
        assert_eq!(journal.lines().count(), 1);
        assert!(journal.contains(FOCUS));
    }

    #[tokio::test]
    async fn an_offline_claim_is_refused_and_undone() {
        let hub = testing::Hub::start().await;
        let mac = testing::ctx(&hub, "mac", true).await;
        create_task(&mac).await;
        let before = local(&mac, TASK);
        hub.set_offline(true);

        assert_eq!(claim(&mac).await, None);

        assert_eq!(local(&mac, TASK), before);
        assert_eq!(local(&mac, "tasks/active/T-0001.md"), "");
        hub.set_offline(false);
        mac.push().await.unwrap();
        assert_eq!(hub.files()[TASK], before);
    }

    #[tokio::test]
    async fn a_damaged_file_is_replaced_instead_of_sent() {
        let hub = testing::Hub::start().await;
        let mac = testing::ctx(&hub, "mac", true).await;
        create_task(&mac).await;
        let good = local(&mac, TASK);
        let file = mac.home.path("data").join(TASK);

        for damage in [
            vec![0; good.len()],
            good.as_bytes()[..12].to_vec(),
            Vec::new(),
        ] {
            std::fs::write(&file, damage).unwrap();
            mac.push().await.unwrap();
            assert_eq!(local(&mac, TASK), good);
            assert_eq!(hub.files()[TASK], good);
        }

        // Another machine sent its damaged copy: the good one here wins.
        hub.put_file(TASK, &"\0".repeat(good.len()));
        mac.pull().await.unwrap();
        assert_eq!(local(&mac, TASK), good);
        mac.push().await.unwrap();
        assert_eq!(hub.files()[TASK], good);
    }
}
