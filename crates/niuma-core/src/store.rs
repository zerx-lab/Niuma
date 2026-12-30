//! The data folder on this machine (`~/.niuma/data`): its files, read and
//! written whole. See the Data folder section of `docs/architecture.md`.
//!
//! Every write goes to a hidden temporary file beside the target and is renamed
//! over it, so a reader sees the old content or the new one. Nothing locks: two
//! writers of the same file, appends included, are the caller's to serialize.

use std::{
    fs,
    io::{self, ErrorKind, Write},
    path::{Component, Path, PathBuf},
};

use jiff::{ZonedDateTime, civil::Date};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    doc::{self, DocError},
    model::{DecisionMeta, NewTask, Project, Settings, Task, TaskMeta, TaskState},
};

/// The folders `open` creates, besides one per task state.
const FOLDERS: [&str; 9] = [
    "projects",
    "decisions/open",
    "decisions/closed",
    "agents",
    "memory/projects",
    "policies",
    "journal",
    "reports",
    "fleet/hosts",
];
/// The name of the reports folder of work without a project.
const GENERAL: &str = "general";
const SLUG_MAX: usize = 40;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{}: {source}", .path.display())]
    Doc { path: PathBuf, source: DocError },
    #[error("{}: {source}", .path.display())]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("{}: the file's name is not the id inside it", .path.display())]
    Misnamed { path: PathBuf },
    #[error("`{0}` is not a path inside the data folder")]
    Path(String),
}

/// What a folder holds: the entries that could be read, and why each of the
/// others could not.
pub type Listing<T> = Result<(Vec<T>, Vec<StoreError>), StoreError>;

/// A role of the team, from `agents/<id>/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    /// The folder's name.
    pub id: String,
    pub name: String,
    pub about: String,
    /// The role's instructions: the body of `profile.md`.
    pub profile: String,
    pub memory: String,
}

/// A card, from `decisions/open/` or `decisions/closed/`.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub meta: DecisionMeta,
    pub body: String,
    pub open: bool,
}

#[derive(Serialize, Deserialize)]
struct ProfileHead {
    #[serde(default)]
    name: String,
    #[serde(default)]
    about: String,
}

pub struct Store {
    root: PathBuf,
}

impl Store {
    /// Opens the data folder, creating what is missing of its layout.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let store = Self { root: root.into() };
        let states = TaskState::ALL.map(|state| store.task_dir(state));
        for dir in FOLDERS
            .map(|name| store.root.join(name))
            .iter()
            .chain(&states)
        {
            fs::create_dir_all(dir).map_err(|source| io_error(dir, source))?;
        }
        Ok(store)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The defaults when the owner has saved none.
    pub fn settings(&self) -> Result<Settings, StoreError> {
        Ok(read_json(&self.root.join("settings.json"))?.unwrap_or_default())
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<(), StoreError> {
        write_json(&self.root.join("settings.json"), settings)
    }

    /// In sidebar order.
    pub fn projects(&self) -> Listing<Project> {
        let mut projects = Vec::new();
        let mut problems = Vec::new();
        for slug in stems(&self.root.join("projects"), ".json")? {
            match self.read_project(&slug) {
                Ok(project) => projects.extend(project),
                Err(problem) => problems.push(problem),
            }
        }
        projects.sort_by(|a, b| (a.order, &a.slug).cmp(&(b.order, &b.slug)));
        Ok((projects, problems))
    }

    pub fn project(&self, slug: &str) -> Result<Option<Project>, StoreError> {
        if !is_slug(slug) {
            return Ok(None);
        }
        self.read_project(slug)
    }

    pub fn save_project(&self, project: &Project) -> Result<(), StoreError> {
        if !is_slug(&project.slug) {
            return Err(StoreError::Path(project.slug.clone()));
        }
        write_json(&self.project_path(&project.slug), project)
    }

    /// The tasks in one state, oldest first.
    pub fn tasks(&self, state: TaskState) -> Listing<Task> {
        let mut tasks = Vec::new();
        let mut problems = Vec::new();
        for id in stems(&self.task_dir(state), ".md")? {
            match self.read_task(state, &id) {
                Ok(Some(task)) => {
                    // A crash or a sync can leave an id in two folders. A stale
                    // copy must not be listed, or it would be claimed again.
                    let copied = TaskState::ALL
                        .into_iter()
                        .any(|other| other != state && self.task_path(other, &id).exists());
                    if copied && self.task(&id)?.is_some_and(|newest| newest.state != state) {
                        continue;
                    }
                    tasks.push(task);
                }
                Ok(None) => {}
                Err(problem) => problems.push(problem),
            }
        }
        tasks.sort_by(|a, b| (a.meta.created, &a.meta.id).cmp(&(b.meta.created, &b.meta.id)));
        Ok((tasks, problems))
    }

    /// The task in whatever state it is; of several copies, the one updated
    /// last. An error when no copy can be read but one exists.
    pub fn task(&self, id: &str) -> Result<Option<Task>, StoreError> {
        if !is_id(id) {
            return Ok(None);
        }
        let mut newest: Option<Task> = None;
        let mut problem = None;
        for state in TaskState::ALL {
            match self.read_task(state, id) {
                Ok(Some(task)) => {
                    if newest
                        .as_ref()
                        .is_none_or(|found| task.meta.updated > found.meta.updated)
                    {
                        newest = Some(task);
                    }
                }
                Ok(None) => {}
                Err(error) => problem = Some(error),
            }
        }
        match (newest, problem) {
            (None, Some(problem)) => Err(problem),
            (newest, _) => Ok(newest),
        }
    }

    /// Writes the task in its state and removes it from every other one.
    pub fn put_task(&self, task: &Task) -> Result<(), StoreError> {
        let id = &task.meta.id;
        if !is_id(id) {
            return Err(StoreError::Path(id.clone()));
        }
        write_doc(&self.task_path(task.state, id), &task.meta, &task.body)?;
        for state in TaskState::ALL {
            if state != task.state {
                remove(&self.task_path(state, id))?;
            }
        }
        Ok(())
    }

    /// The next free `T-0001`, or `T-M0001` for the host tagged `M`.
    pub fn next_task_id(&self, tag: Option<char>) -> Result<String, StoreError> {
        next_id('T', tag, &TaskState::ALL.map(|state| self.task_dir(state)))
    }

    /// The open or the closed cards, oldest first.
    pub fn decisions(&self, open: bool) -> Listing<Decision> {
        let mut decisions = Vec::new();
        let mut problems = Vec::new();
        for id in stems(&self.decision_dir(open), ".md")? {
            // An answered card wins over an open copy of it.
            if open && self.decision_path(false, &id).exists() {
                continue;
            }
            match self.read_decision(open, &id) {
                Ok(decision) => decisions.extend(decision),
                Err(problem) => problems.push(problem),
            }
        }
        decisions.sort_by(|a, b| (a.meta.created, &a.meta.id).cmp(&(b.meta.created, &b.meta.id)));
        Ok((decisions, problems))
    }

    pub fn decision(&self, id: &str) -> Result<Option<Decision>, StoreError> {
        if !is_id(id) {
            return Ok(None);
        }
        match self.read_decision(false, id) {
            Ok(Some(closed)) => Ok(Some(closed)),
            Ok(None) => self.read_decision(true, id),
            Err(problem) => match self.read_decision(true, id) {
                Ok(Some(open)) => Ok(Some(open)),
                _ => Err(problem),
            },
        }
    }

    pub fn put_decision(
        &self,
        meta: &DecisionMeta,
        body: &str,
        open: bool,
    ) -> Result<(), StoreError> {
        if !is_id(&meta.id) {
            return Err(StoreError::Path(meta.id.clone()));
        }
        write_doc(&self.decision_path(open, &meta.id), meta, body)?;
        remove(&self.decision_path(!open, &meta.id))
    }

    /// The next free id of a card (`D`) or of a batch of proposals (`P`).
    pub fn next_decision_id(&self, prefix: char, tag: Option<char>) -> Result<String, StoreError> {
        next_id(
            prefix,
            tag,
            &[self.decision_dir(true), self.decision_dir(false)],
        )
    }

    /// The members that have a profile, by id.
    pub fn members(&self) -> Listing<Member> {
        let agents = self.root.join("agents");
        let mut members = Vec::new();
        let mut problems = Vec::new();
        for id in stems(&agents, "")? {
            let dir = agents.join(&id);
            if !dir.is_dir() {
                continue;
            }
            match read_member(&dir, id) {
                Ok(member) => members.extend(member),
                Err(problem) => problems.push(problem),
            }
        }
        Ok((members, problems))
    }

    /// Writes a member's `profile.md`; its memory stays as it is.
    pub fn put_profile(
        &self,
        id: &str,
        name: &str,
        about: &str,
        profile: &str,
    ) -> Result<(), StoreError> {
        if !is_slug(id) {
            return Err(StoreError::Path(id.to_owned()));
        }
        let path = self.root.join("agents").join(id).join("profile.md");
        let head = ProfileHead {
            name: name.to_owned(),
            about: about.to_owned(),
        };
        write_doc(&path, &head, profile)
    }

    /// A file by its path under the root; none when there is no such file.
    pub fn read(&self, path: &str) -> Result<Option<String>, StoreError> {
        read_text(&self.resolve(path)?)
    }

    pub fn write(&self, path: &str, text: &str) -> Result<(), StoreError> {
        write_atomic(&self.resolve(path)?, text)
    }

    /// Adds one line to a file. Line breaks inside `line` become spaces.
    pub fn append_line(&self, path: &str, line: &str) -> Result<(), StoreError> {
        let full = self.resolve(path)?;
        let mut text = read_text(&full)?.unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let parts = line.split(['\n', '\r']).filter(|part| !part.is_empty());
        for (index, part) in parts.enumerate() {
            if index > 0 {
                text.push(' ');
            }
            text.push_str(part);
        }
        text.push('\n');
        write_atomic(&full, &text)
    }

    /// Records a fact in the journal of the day `now` is in.
    pub fn journal(&self, now: &ZonedDateTime, line: &str) -> Result<(), StoreError> {
        self.append_line(
            &format!("journal/{}.md", now.date()),
            &format!("- {} {line}", now.strftime("%H:%M")),
        )
    }

    /// The journals of the last `days` days up to `today`, oldest first, each
    /// under a `## <date>` heading. Days without one are left out.
    pub fn recent_journal(&self, days: usize, today: Date) -> Result<String, StoreError> {
        let dates: Vec<Date> = std::iter::successors(Some(today), |date| date.yesterday().ok())
            .take(days)
            .collect();
        let mut text = String::new();
        for date in dates.iter().rev() {
            let path = self.root.join(format!("journal/{date}.md"));
            let Some(day) = read_text(&path)? else {
                continue;
            };
            append_section(&mut text, &date.to_string(), &day);
        }
        Ok(text)
    }

    /// The full path of a file named from outside, which must stay under the
    /// root also through symbolic links.
    fn resolve(&self, relative: &str) -> Result<PathBuf, StoreError> {
        let outside = || StoreError::Path(relative.to_owned());
        let mut full = self.root.clone();
        let mut named = false;
        let mut exists = true;
        for part in Path::new(relative).components() {
            match part {
                Component::CurDir => continue,
                Component::Normal(name) => full.push(name),
                _ => return Err(outside()),
            }
            named = true;
            if !exists {
                continue;
            }
            match fs::symlink_metadata(&full) {
                Ok(found) if found.is_symlink() => {
                    // A link that leads nowhere cannot be shown to stay inside.
                    let target = fs::canonicalize(&full).map_err(|_| outside())?;
                    let root = fs::canonicalize(&self.root)
                        .map_err(|source| io_error(&self.root, source))?;
                    if !target.starts_with(root) {
                        return Err(outside());
                    }
                }
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => exists = false,
                Err(error) => return Err(io_error(&full, error)),
            }
        }
        if named { Ok(full) } else { Err(outside()) }
    }

    fn project_path(&self, slug: &str) -> PathBuf {
        self.root.join(format!("projects/{slug}.json"))
    }

    fn task_dir(&self, state: TaskState) -> PathBuf {
        self.root.join("tasks").join(state.as_str())
    }

    fn task_path(&self, state: TaskState, id: &str) -> PathBuf {
        self.root.join(format!("tasks/{state}/{id}.md"))
    }

    fn decision_dir(&self, open: bool) -> PathBuf {
        self.root.join(if open {
            "decisions/open"
        } else {
            "decisions/closed"
        })
    }

    fn decision_path(&self, open: bool, id: &str) -> PathBuf {
        self.decision_dir(open).join(format!("{id}.md"))
    }

    fn read_project(&self, slug: &str) -> Result<Option<Project>, StoreError> {
        let path = self.project_path(slug);
        match read_json::<Project>(&path)? {
            Some(project) if project.slug != slug => Err(StoreError::Misnamed { path }),
            project => Ok(project),
        }
    }

    fn read_task(&self, state: TaskState, id: &str) -> Result<Option<Task>, StoreError> {
        let path = self.task_path(state, id);
        let Some(text) = read_text(&path)? else {
            return Ok(None);
        };
        match doc::parse::<TaskMeta>(&text) {
            Ok((meta, body)) if meta.id == id => Ok(Some(Task { state, meta, body })),
            Ok(_) => Err(StoreError::Misnamed { path }),
            Err(source) => Err(StoreError::Doc { path, source }),
        }
    }

    fn read_decision(&self, open: bool, id: &str) -> Result<Option<Decision>, StoreError> {
        let path = self.decision_path(open, id);
        let Some(text) = read_text(&path)? else {
            return Ok(None);
        };
        match doc::parse::<DecisionMeta>(&text) {
            Ok((meta, body)) if meta.id == id => Ok(Some(Decision { meta, body, open })),
            Ok(_) => Err(StoreError::Misnamed { path }),
            Err(source) => Err(StoreError::Doc { path, source }),
        }
    }
}

/// Adds a `## heading` section below what the body holds.
pub fn append_section(body: &mut String, heading: &str, text: &str) {
    body.truncate(body.trim_end().len());
    if !body.is_empty() {
        body.push_str("\n\n");
    }
    body.push_str("## ");
    body.push_str(heading);
    body.push('\n');
    let text = text.trim_start_matches(['\n', '\r']).trim_end();
    if !text.is_empty() {
        body.push('\n');
        body.push_str(text);
        body.push('\n');
    }
}

/// The project of a new task: the one named, else that of its parent or of the
/// task it follows, else the one with its repository. A project that does not
/// exist counts as not named.
pub fn project_of(
    new: &NewTask,
    projects: &[Project],
    parent: Option<&Task>,
    follows: Option<&Task>,
) -> Option<String> {
    [
        new.project.as_deref(),
        parent.and_then(|task| task.meta.project.as_deref()),
        follows.and_then(|task| task.meta.project.as_deref()),
    ]
    .into_iter()
    .flatten()
    .find_map(|slug| projects.iter().find(|project| project.slug == slug))
    .or_else(|| {
        let repo = new.repo.as_deref()?;
        projects.iter().find(|project| {
            project
                .repos
                .iter()
                .any(|own| own.eq_ignore_ascii_case(repo))
        })
    })
    .map(|project| project.slug.clone())
}

/// Whether the text can be a project's slug: `[a-z0-9-]`, up to 40 characters.
pub fn is_slug(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= SLUG_MAX
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// A slug for a new project that no project in `taken` has. A name without a
/// Latin letter or digit, such as a Chinese one, becomes `project`,
/// `project-2`, and so on.
pub fn slugify(name: &str, taken: &[Project]) -> String {
    let words: Vec<&str> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let mut base = words.join("-");
    base.make_ascii_lowercase();
    if base.is_empty() {
        base.push_str("project");
    }
    let free = |slug: &str| slug != GENERAL && taken.iter().all(|project| project.slug != slug);
    let cut = |length: usize| base[..base.len().min(length)].trim_end_matches('-');
    let mut slug = cut(SLUG_MAX).to_owned();
    let mut number = 1_u32;
    while !free(&slug) {
        number += 1;
        let suffix = format!("-{number}");
        slug = format!("{}{suffix}", cut(SLUG_MAX - suffix.len()));
    }
    slug
}

/// Ids name files, so they hold nothing a path could be made of.
fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn next_id(prefix: char, tag: Option<char>, dirs: &[PathBuf]) -> Result<String, StoreError> {
    let mut head = format!("{prefix}-");
    head.extend(tag);
    let mut last = 0_u32;
    for dir in dirs {
        for id in stems(dir, ".md")? {
            // Without a tag, a tagged id is not all digits after the head.
            let number: Option<u32> = id
                .strip_prefix(&head)
                .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|digits| digits.parse().ok());
            last = last.max(number.unwrap_or(0));
        }
    }
    Ok(format!("{head}{:04}", last + 1))
}

/// The names in a folder that end in `suffix`, without it, sorted. Hidden
/// names, among them the temporary files of writes under way, are not listed.
fn stems(dir: &Path, suffix: &str) -> Result<Vec<String>, StoreError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_error(dir, error)),
    };
    let mut stems = Vec::new();
    for entry in entries {
        let name = entry.map_err(|source| io_error(dir, source))?.file_name();
        let stem = name
            .to_str()
            .filter(|name| !name.starts_with('.'))
            .and_then(|name| name.strip_suffix(suffix));
        stems.extend(stem.map(str::to_owned));
    }
    stems.sort_unstable();
    Ok(stems)
}

fn read_member(dir: &Path, id: String) -> Result<Option<Member>, StoreError> {
    let path = dir.join("profile.md");
    let Some(text) = read_text(&path)? else {
        return Ok(None);
    };
    let (head, profile) =
        doc::parse::<ProfileHead>(&text).map_err(|source| StoreError::Doc { path, source })?;
    let memory = read_text(&dir.join("memory.md"))?.unwrap_or_default();
    let name = if head.name.is_empty() {
        id.clone()
    } else {
        head.name
    };
    Ok(Some(Member {
        id,
        name,
        about: head.about,
        profile,
        memory,
    }))
}

fn io_error(path: &Path, source: io::Error) -> StoreError {
    StoreError::Io {
        path: path.to_owned(),
        source,
    }
}

fn read_text(path: &Path) -> Result<Option<String>, StoreError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(path, error)),
    }
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, StoreError> {
    read_text(path)?
        .map(|text| serde_json::from_str(&text))
        .transpose()
        .map_err(|source| StoreError::Json {
            path: path.to_owned(),
            source,
        })
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), StoreError> {
    let mut text = serde_json::to_string_pretty(value).map_err(|source| StoreError::Json {
        path: path.to_owned(),
        source,
    })?;
    text.push('\n');
    write_atomic(path, &text)
}

fn write_doc<T: Serialize>(path: &Path, meta: &T, body: &str) -> Result<(), StoreError> {
    let text = doc::render(meta, body).map_err(|source| StoreError::Doc {
        path: path.to_owned(),
        source,
    })?;
    write_atomic(path, &text)
}

fn write_atomic(path: &Path, text: &str) -> Result<(), StoreError> {
    replace(path, text.as_bytes()).map_err(|source| io_error(path, source))
}

fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(ErrorKind::InvalidInput.into());
    };
    fs::create_dir_all(dir)?;
    let name = name.to_string_lossy();
    let mut attempt = 0_u32;
    let (temporary, mut file) = loop {
        let temporary = dir.join(format!(".{name}.{}.{attempt}.tmp", std::process::id()));
        match fs::File::create_new(&temporary) {
            Ok(file) => break (temporary, file),
            // Another thread's write, or one a crash left behind.
            Err(error) if error.kind() == ErrorKind::AlreadyExists => attempt += 1,
            Err(error) => return Err(error),
        }
    };
    // Synced before the rename, or a power cut can leave the new name empty.
    let written = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&temporary, path));
    if written.is_err() {
        // The write's own error is the one to report.
        let _ = fs::remove_file(&temporary);
    }
    written
}

fn remove(path: &Path) -> Result<(), StoreError> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(io_error(path, error)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use serde_json::json;

    use super::*;

    /// A folder of its own, removed when the test ends.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("the clock is past 1970")
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("niuma-store-{name}-{}-{nanos}", std::process::id()));
            fs::create_dir_all(&path).expect("creates the folder");
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn task(id: &str, state: TaskState, project: Option<&str>) -> Task {
        let meta = serde_json::from_value(json!({
            "id": id,
            "title": "work",
            "project": project,
            "member": "dev",
            "source": "owner",
            "created": "2026-12-30T00:00:00Z",
            "updated": "2026-12-30T00:00:00Z",
        }))
        .expect("a task");
        Task {
            state,
            meta,
            body: "Do it.\n".to_owned(),
        }
    }

    fn card(id: &str) -> DecisionMeta {
        serde_json::from_value(json!({
            "id": id,
            "kind": "decision",
            "member": "lead",
            "created": "2026-12-30T00:00:00Z",
            "question": "Which?",
            "options": [],
        }))
        .expect("a card")
    }

    fn project(slug: &str, repos: &[&str]) -> Project {
        serde_json::from_value(json!({
            "slug": slug,
            "name": slug,
            "repos": repos,
            "created": "2026-12-30T00:00:00Z",
        }))
        .expect("a project")
    }

    fn files_of(store: &Store, id: &str) -> Vec<TaskState> {
        TaskState::ALL
            .into_iter()
            .filter(|&state| store.task_path(state, id).exists())
            .collect()
    }

    #[test]
    fn put_task_moves_the_file() {
        let temp = Temp::new("move");
        let store = Store::open(&temp.0).expect("opens");
        let mut work = task("T-0001", TaskState::Inbox, None);
        store.put_task(&work).expect("puts");
        work.state = TaskState::Active;
        store.put_task(&work).expect("moves");
        assert_eq!(files_of(&store, "T-0001"), [TaskState::Active]);
        assert_eq!(store.task("T-0001").expect("reads"), Some(work.clone()));
        assert!(store.tasks(TaskState::Inbox).expect("lists").0.is_empty());
        assert_eq!(store.tasks(TaskState::Active).expect("lists").0, [work]);
    }

    #[test]
    fn newest_copy_wins() {
        let temp = Temp::new("copies");
        let store = Store::open(&temp.0).expect("opens");
        let stale = task("T-0001", TaskState::Inbox, None);
        let mut newer = task("T-0001", TaskState::Done, None);
        newer.meta.updated = "2026-12-30T01:00:00Z".parse().expect("a time");
        for copy in [&stale, &newer] {
            let text = doc::render(&copy.meta, &copy.body).expect("renders");
            store
                .write(&format!("tasks/{}/T-0001.md", copy.state), &text)
                .expect("writes");
        }
        assert_eq!(store.task("T-0001").expect("reads"), Some(newer.clone()));
        assert!(store.tasks(TaskState::Inbox).expect("lists").0.is_empty());
        assert_eq!(store.tasks(TaskState::Done).expect("lists").0, [newer]);
    }

    #[test]
    fn damaged_task_is_reported() {
        let temp = Temp::new("damaged");
        let store = Store::open(&temp.0).expect("opens");
        store
            .put_task(&task("T-0001", TaskState::Inbox, None))
            .expect("puts");
        store
            .write("tasks/inbox/T-0002.md", "---\ntitle: half")
            .expect("writes");
        let (tasks, problems) = store.tasks(TaskState::Inbox).expect("lists");
        assert_eq!(tasks.len(), 1);
        assert_eq!(problems.len(), 1);
        assert!(store.task("T-0002").is_err());
    }

    #[test]
    fn next_ids_count_every_state() {
        let temp = Temp::new("ids");
        let store = Store::open(&temp.0).expect("opens");
        assert_eq!(store.next_task_id(None).expect("an id"), "T-0001");
        assert_eq!(store.next_task_id(Some('M')).expect("an id"), "T-M0001");
        for (id, state) in [
            ("T-0002", TaskState::Inbox),
            ("T-0009", TaskState::Rejected),
            ("T-M0004", TaskState::Done),
            ("T-N0020", TaskState::Active),
        ] {
            store.put_task(&task(id, state, None)).expect("puts");
        }
        assert_eq!(store.next_task_id(None).expect("an id"), "T-0010");
        assert_eq!(store.next_task_id(Some('M')).expect("an id"), "T-M0005");

        store
            .put_decision(&card("D-0003"), "", false)
            .expect("puts");
        store.put_decision(&card("D-0001"), "", true).expect("puts");
        store
            .put_decision(&card("P-M0007"), "", true)
            .expect("puts");
        assert_eq!(store.next_decision_id('D', None).expect("an id"), "D-0004");
        assert_eq!(store.next_decision_id('P', None).expect("an id"), "P-0001");
        assert_eq!(
            store.next_decision_id('P', Some('M')).expect("an id"),
            "P-M0008"
        );
    }

    #[test]
    fn card_without_options_closes() {
        let temp = Temp::new("card");
        let store = Store::open(&temp.0).expect("opens");
        let mut meta = card("D-0001");
        store.put_decision(&meta, "Why.\n", true).expect("puts");
        assert_eq!(store.decisions(true).expect("lists").0.len(), 1);
        meta.answer = Some("yes".to_owned());
        store.put_decision(&meta, "Why.\n", false).expect("closes");
        assert!(store.decisions(true).expect("lists").0.is_empty());
        let closed = Decision {
            meta,
            body: "Why.\n".to_owned(),
            open: false,
        };
        assert_eq!(store.decision("D-0001").expect("reads"), Some(closed));
    }

    #[test]
    fn paths_cannot_leave_the_root() {
        let temp = Temp::new("escape");
        let store = Store::open(temp.0.join("data")).expect("opens");
        fs::write(temp.0.join("secret"), "s").expect("writes");
        let absolute = temp.0.join("secret").to_string_lossy().into_owned();
        for path in [
            "../secret",
            "memory/../../secret",
            absolute.as_str(),
            "",
            ".",
        ] {
            assert!(
                matches!(store.read(path), Err(StoreError::Path(_))),
                "{path}"
            );
            assert!(
                matches!(store.write(path, "x"), Err(StoreError::Path(_))),
                "{path}"
            );
        }
        assert_eq!(store.task("../../secret").expect("no such task"), None);
        assert_eq!(
            fs::read_to_string(temp.0.join("secret")).expect("reads"),
            "s"
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_cannot_leave_the_root() {
        use std::os::unix::fs::symlink;

        let temp = Temp::new("links");
        let store = Store::open(temp.0.join("data")).expect("opens");
        fs::write(temp.0.join("secret"), "s").expect("writes");
        symlink(&temp.0, store.root().join("out")).expect("links");
        symlink(temp.0.join("secret"), store.root().join("file")).expect("links");
        symlink(temp.0.join("missing"), store.root().join("dangling")).expect("links");
        symlink(store.root().join("memory"), store.root().join("in")).expect("links");
        for path in ["out/secret", "out/new", "file", "dangling"] {
            assert!(
                matches!(store.read(path), Err(StoreError::Path(_))),
                "{path}"
            );
            assert!(
                matches!(store.write(path, "x"), Err(StoreError::Path(_))),
                "{path}"
            );
        }
        store.write("in/note.md", "kept").expect("stays inside");
        assert_eq!(
            store.read("memory/note.md").expect("reads").as_deref(),
            Some("kept")
        );
    }

    #[test]
    fn project_of_prefers_the_closest_tie() {
        let projects = [
            project("named", &[]),
            project("parent", &[]),
            project("follows", &[]),
            project("repo", &["owner/name"]),
        ];
        let parent = task("T-0001", TaskState::Active, Some("parent"));
        let follows = task("T-0002", TaskState::Done, Some("follows"));
        let mut new = NewTask {
            project: Some("named".to_owned()),
            repo: Some("Owner/Name".to_owned()),
            ..NewTask::default()
        };
        let of = |new: &NewTask, parent, follows| project_of(new, &projects, parent, follows);
        assert_eq!(
            of(&new, Some(&parent), Some(&follows)).as_deref(),
            Some("named")
        );
        new.project = Some("gone".to_owned());
        assert_eq!(
            of(&new, Some(&parent), Some(&follows)).as_deref(),
            Some("parent")
        );
        assert_eq!(of(&new, None, Some(&follows)).as_deref(), Some("follows"));
        assert_eq!(of(&new, None, None).as_deref(), Some("repo"));
        new.repo = Some("owner/other".to_owned());
        assert_eq!(of(&new, None, None), None);
    }

    #[test]
    fn slugs_are_usable_and_unique() {
        assert_eq!(slugify("Web 网站 Redesign!", &[]), "web-redesign");
        assert_eq!(slugify("网站", &[]), "project");
        assert_eq!(slugify("网站", &[project("project", &[])]), "project-2");
        let both = [project("project", &[]), project("project-2", &[])];
        assert_eq!(slugify("网站", &both), "project-3");
        // The reports of work without a project have this folder.
        assert_eq!(slugify("General", &[]), "general-2");

        let long = "abcdefghi ".repeat(6);
        let first = slugify(&long, &[]);
        let second = slugify(&long, &[project(&first, &[])]);
        assert!(is_slug(&first) && is_slug(&second), "{first} {second}");
        assert_ne!(first, second);
    }
}
