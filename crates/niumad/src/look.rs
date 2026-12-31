//! What the owner sees of a task's workspace on this machine: where it is and
//! how long it stays, its folders and its files. It only reads, and only
//! inside that workspace.

use std::{
    fs::{self, File},
    io::{self, ErrorKind, Read as _},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use niuma_core::{
    Task,
    model::{
        ChangedFile, FileChange, FileView, FolderEntry, FolderView, Look, Seen, WorkspaceKind,
        WorkspaceView,
    },
};

use crate::{
    ctx::Ctx,
    resources::{git, kept_until},
    run::workspace::expand_home,
};

const CHANGED: usize = 300;
const ENTRIES: usize = 500;
/// The most of a file that is sent.
const FILE_LIMIT: u64 = 256 * 1024;

/// Answers the look `id` of an owner.
pub async fn answer(ctx: Arc<Ctx>, id: String, task: String, look: Look) {
    let reader = ctx.clone();
    let seen = tokio::task::spawn_blocking(move || {
        see(&reader, &task, &look).unwrap_or_else(|error| Seen::Failed(format!("{error:#}")))
    })
    .await
    .unwrap_or_else(|error| Seen::Failed(error.to_string()));
    if let Err(error) = ctx.hub.answer_look(&id, &seen).await {
        tracing::warn!("cannot answer a look: {error}");
    }
}

fn see(ctx: &Ctx, id: &str, look: &Look) -> Result<Seen> {
    // It becomes a file name.
    if !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Ok(Seen::Missing);
    }
    let Some(task) = ctx.store().task(id)? else {
        return Ok(Seen::Missing);
    };
    let (kind, root) = find(ctx, &task)?;
    Ok(match look {
        Look::Workspace => Seen::Workspace(workspace(ctx, &task, kind, &root)),
        Look::Folder { path } => match inside(&root, path) {
            Some(path) if path.is_dir() => Seen::Folder(folder(&path)?),
            _ => Seen::Missing,
        },
        Look::File { path } => match inside(&root, path) {
            // Reading a pipe would wait for its writer.
            Some(path) if path.is_file() => Seen::File(file(&path)?),
            _ => Seen::Missing,
        },
    })
}

/// The workspace `run::workspace::prepare` made for the task, or where it
/// would be.
fn find(ctx: &Ctx, task: &Task) -> Result<(WorkspaceKind, PathBuf)> {
    let own = ctx.home.path("work").join(&task.meta.id);
    let repo = own.join("repo");
    let git = repo.join(".git");
    if git.is_dir() {
        return Ok((WorkspaceKind::Clone, repo));
    }
    if git.is_file() {
        return Ok((WorkspaceKind::Worktree, repo));
    }
    if own.is_dir() {
        return Ok((WorkspaceKind::Files, own));
    }
    if task.meta.repo.is_none()
        && let Some(slug) = &task.meta.project
        && let Some(project) = ctx.store().project(slug)?
        && let Some(folder) = project.folders.get(&ctx.local.host)
    {
        let folder = expand_home(folder);
        if folder.is_dir() && !folder.join(".git").exists() {
            return Ok((WorkspaceKind::Folder, folder));
        }
    }
    Ok((WorkspaceKind::None, own))
}

fn workspace(ctx: &Ctx, task: &Task, kind: WorkspaceKind, root: &Path) -> WorkspaceView {
    let own = ctx.home.path("work").join(&task.meta.id);
    let mine = matches!(
        kind,
        WorkspaceKind::Clone | WorkspaceKind::Worktree | WorkspaceKind::Files
    );
    let repository = matches!(kind, WorkspaceKind::Clone | WorkspaceKind::Worktree);
    let closed = task.state.closed() && !ctx.runs.running().contains(&task.meta.id);
    let count = |args: &[&str]| {
        let out = git(root, args).filter(|_| repository)?;
        Some(String::from_utf8_lossy(&out).trim().to_owned())
    };
    WorkspaceView {
        kind,
        path: root.display().to_string(),
        size: if mine { size(&own) } else { 0 },
        changed: if repository {
            changed(root)
        } else {
            Vec::new()
        },
        uncommitted: count(&["status", "--porcelain"])
            .map_or(0, |out| out.lines().count().try_into().unwrap_or(u32::MAX)),
        unpushed: count(&["rev-list", "--count", "HEAD", "--not", "--remotes"])
            .and_then(|out| out.parse().ok())
            .unwrap_or(0),
        kept_until: (mine && closed)
            .then(|| kept_until(&own, task.meta.finished.unwrap_or(task.meta.updated)))
            .flatten(),
    }
}

/// What the files under `folder` take on the disk. What goes away meanwhile
/// does not count.
fn size(folder: &Path) -> u64 {
    let mut total = 0;
    let mut folders = vec![folder.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let Ok(data) = entry.metadata() else {
                continue;
            };
            if data.is_dir() {
                folders.push(entry.path());
            } else {
                total += on_disk(&data);
            }
        }
    }
    total
}

#[cfg(unix)]
fn on_disk(data: &fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::blocks(data) * 512
}

#[cfg(not(unix))]
fn on_disk(data: &fs::Metadata) -> u64 {
    data.len()
}

/// What differs from where the branch left the remote's default one, and what
/// is new and not ignored. Without such a branch: from the last commit.
fn changed(repo: &Path) -> Vec<ChangedFile> {
    let base = git(repo, &["merge-base", "HEAD", "refs/remotes/origin/HEAD"])
        .and_then(|out| String::from_utf8(out).ok())
        .unwrap_or_else(|| "HEAD".to_owned());
    let diff = [
        "diff",
        "--name-status",
        "-z",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        base.trim_end(),
        "--",
    ];
    let diff = git(repo, &diff).unwrap_or_default();
    let mut parts = diff.split(|&byte| byte == 0);
    let mut files = Vec::new();
    while let (Some(status), Some(path)) = (parts.next(), parts.next()) {
        files.push(ChangedFile {
            path: String::from_utf8_lossy(path).into_owned(),
            change: match status {
                b"A" => FileChange::Added,
                b"D" => FileChange::Deleted,
                _ => FileChange::Modified,
            },
        });
    }
    let untracked = ["ls-files", "--others", "--exclude-standard", "-z"];
    let untracked = git(repo, &untracked).unwrap_or_default();
    let untracked = untracked
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty());
    files.extend(untracked.map(|path| ChangedFile {
        path: String::from_utf8_lossy(path).into_owned(),
        change: FileChange::Added,
    }));
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files.truncate(CHANGED);
    files
}

/// `path` under `root`, when it is there. A link that leads out of the
/// workspace, and git's own folder, which may hold credentials, are not.
fn inside(root: &Path, path: &str) -> Option<PathBuf> {
    let plain = |path: &Path| {
        path.components()
            .all(|part| matches!(part, Component::Normal(name) if name != ".git"))
    };
    if !plain(Path::new(path)) {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let found = root.join(path).canonicalize().ok()?;
    plain(found.strip_prefix(&root).ok()?).then_some(found)
}

fn folder(path: &Path) -> io::Result<FolderView> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_name() == ".git" {
            continue;
        }
        // Through a link; a broken one stands for itself.
        let data = entry.path().metadata().or_else(|_| entry.metadata());
        entries.push(FolderEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            folder: data.as_ref().is_ok_and(fs::Metadata::is_dir),
            size: data.map_or(0, |data| if data.is_dir() { 0 } else { data.len() }),
        });
    }
    entries.sort_by_cached_key(|entry| (!entry.folder, entry.name.to_lowercase()));
    let more = entries.len().saturating_sub(ENTRIES);
    entries.truncate(ENTRIES);
    Ok(FolderView {
        entries,
        more: more.try_into().unwrap_or(u32::MAX),
    })
}

fn file(path: &Path) -> io::Result<FileView> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut bytes = Vec::with_capacity(size.min(FILE_LIMIT) as usize);
    file.take(FILE_LIMIT).read_to_end(&mut bytes)?;
    let cut = size > bytes.len() as u64;
    let text = match text(bytes, cut) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == ErrorKind::InvalidData => None,
        Err(error) => return Err(error),
    };
    Ok(FileView { size, text, cut })
}

/// The bytes as text. `cut` ones may end inside a character.
fn text(mut bytes: Vec<u8>, cut: bool) -> io::Result<String> {
    if cut
        && let Err(error) = std::str::from_utf8(&bytes)
        && error.error_len().is_none()
    {
        bytes.truncate(error.valid_up_to());
    }
    if bytes.contains(&0) {
        return Err(ErrorKind::InvalidData.into());
    }
    String::from_utf8(bytes).map_err(|_| ErrorKind::InvalidData.into())
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use jiff::{SignedDuration, Timestamp};
    use niuma_core::TaskState;
    use serde_json::json;

    use super::*;
    use crate::testing;

    fn run_git(folder: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(["-c", "init.defaultBranch=main", "-C"])
            .arg(folder)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn put(ctx: &Ctx, state: TaskState, finished: Option<Timestamp>) {
        let mut task: Task = serde_json::from_value(json!({
            "state": "inbox",
            "id": "T-0001",
            "title": "t",
            "member": "lead",
            "source": "owner",
            "created": "2026-12-30T00:00:00Z",
            "updated": "2026-12-30T00:00:00Z",
        }))
        .unwrap();
        task.state = state;
        task.meta.finished = finished;
        ctx.store().put_task(&task).unwrap();
    }

    fn stands(ctx: &Ctx) -> WorkspaceView {
        match see(ctx, "T-0001", &Look::Workspace).unwrap() {
            Seen::Workspace(view) => view,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_workspace_tells_what_changed_and_how_long_it_stays() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        put(&ctx, TaskState::Active, None);
        assert_eq!(stands(&ctx).kind, WorkspaceKind::None);

        let remote = ctx.home.path("remote");
        fs::create_dir_all(&remote).unwrap();
        run_git(&remote, &["init", "-q"]);
        fs::write(remote.join("kept"), "1").unwrap();
        fs::write(remote.join("gone"), "1").unwrap();
        fs::write(remote.join(".gitignore"), "target/\n").unwrap();
        run_git(&remote, &["add", "."]);
        run_git(&remote, &["commit", "-q", "-m", "first"]);
        let repo = ctx.home.path("work/T-0001/repo");
        fs::create_dir_all(repo.parent().unwrap()).unwrap();
        let (from, to) = (remote.to_str().unwrap(), repo.to_str().unwrap());
        run_git(&remote, &["clone", "-q", from, to]);

        // One change committed, one not, one new file, and build output.
        run_git(&repo, &["checkout", "-q", "-b", "work"]);
        fs::write(repo.join("kept"), "22").unwrap();
        run_git(&repo, &["commit", "-q", "-a", "-m", "second"]);
        fs::remove_file(repo.join("gone")).unwrap();
        fs::write(repo.join("新 文件"), "x").unwrap();
        fs::create_dir(repo.join("target")).unwrap();
        fs::write(repo.join("target/out"), "x").unwrap();

        let view = stands(&ctx);
        assert_eq!(view.kind, WorkspaceKind::Clone);
        let changed: Vec<_> = view
            .changed
            .iter()
            .map(|file| (file.path.as_str(), file.change))
            .collect();
        assert_eq!(
            changed,
            [
                ("gone", FileChange::Deleted),
                ("kept", FileChange::Modified),
                ("新 文件", FileChange::Added),
            ]
        );
        assert_eq!((view.uncommitted, view.unpushed), (2, 1));
        assert!(view.size > 0 && view.kept_until.is_none());

        // Closed, it stays for what is nowhere else; without that, a day.
        let finished: Timestamp = "2026-12-30T10:00:00Z".parse().unwrap();
        put(&ctx, TaskState::Done, Some(finished));
        assert_eq!(stands(&ctx).kept_until, None);
        run_git(&repo, &["checkout", "-q", "--", "gone"]);
        fs::remove_file(repo.join("新 文件")).unwrap();
        run_git(&repo, &["push", "-q", "origin", "work"]);
        let until = finished + SignedDuration::from_hours(24);
        assert_eq!(stands(&ctx).kept_until, Some(until));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_look_stays_inside_the_workspace() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        put(&ctx, TaskState::Active, None);
        let own = ctx.home.path("work/T-0001");
        fs::create_dir_all(own.join("Src/.git")).unwrap();
        fs::write(own.join("Src/.git/config"), "token").unwrap();
        fs::write(own.join("Src/a.rs"), "fn a() {}").unwrap();
        fs::write(own.join("b.txt"), "b").unwrap();
        fs::write(ctx.home.path("secret"), "s").unwrap();
        let link = |to: &str, name: &str| std::os::unix::fs::symlink(to, own.join(name)).unwrap();
        link("../../secret", "out");
        link("Src/.git", "sly");
        link("Src/a.rs", "in");
        let folder = |path: &str| {
            let path = path.to_owned();
            see(&ctx, "T-0001", &Look::Folder { path }).unwrap()
        };
        let file = |path: &str| {
            let path = path.to_owned();
            see(&ctx, "T-0001", &Look::File { path }).unwrap()
        };

        let Seen::Folder(top) = folder("") else {
            panic!("no top");
        };
        let names: Vec<_> = top
            .entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry.folder))
            .collect();
        // Folders first; a link shows as what it leads to.
        assert_eq!(
            names,
            [
                ("sly", true),
                ("Src", true),
                ("b.txt", false),
                ("in", false),
                ("out", false)
            ]
        );
        let Seen::Folder(src) = folder("Src") else {
            panic!("no folder");
        };
        assert_eq!(src.entries.len(), 1, "git is left out");
        let Seen::File(linked) = file("in") else {
            panic!("no file");
        };
        assert_eq!(linked.text.as_deref(), Some("fn a() {}"));
        for path in [
            "out",
            "../../secret",
            "/etc/hosts",
            "Src/.git/config",
            "sly/config",
            "Src",
            "no",
        ] {
            assert_eq!(file(path), Seen::Missing, "{path}");
        }
        for path in ["..", "sly", "Src/.git", "b.txt"] {
            assert_eq!(folder(path), Seen::Missing, "{path}");
        }
        let elsewhere = see(&ctx, "../T-0001", &Look::Workspace).unwrap();
        assert_eq!(elsewhere, Seen::Missing);

        // A long file is cut between characters; bytes are not text.
        let long = "字".repeat(FILE_LIMIT as usize / 3 + 10);
        fs::write(own.join("long"), &long).unwrap();
        let Seen::File(view) = file("long") else {
            panic!("no file");
        };
        assert!(view.cut && view.size == long.len() as u64);
        let text = view.text.unwrap();
        assert!(long.starts_with(&text) && text.len() > 260_000);
        fs::write(own.join("bin"), [0xff, 0, 1]).unwrap();
        assert!(matches!(file("bin"), Seen::File(view) if view.text.is_none()));
    }
}
