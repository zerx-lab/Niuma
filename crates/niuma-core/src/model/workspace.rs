use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::LiveEntry;

/// What an owner wants to see of a task's workspace. Paths are relative to the
/// workspace and separated by `/`; its top is the empty one.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Look {
    /// Where it is, what changed in it and how long it stays.
    Workspace,
    Folder {
        path: String,
    },
    File {
        path: String,
    },
    /// What the task's runs did, for a guest. Not of the workspace: it stays
    /// when that is gone.
    Transcript {
        /// The `next` of the view before; none is the latest entries.
        #[serde(default)]
        after: Option<String>,
        limit: u32,
        /// With prompts, thoughts and tool output.
        #[serde(default)]
        detail: bool,
    },
}

/// The body of `POST /api/look`: the Worker asks `host`, which has the
/// workspace, and passes its answer on without storing it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LookRequest {
    pub host: String,
    pub task: String,
    pub look: Look,
}

/// A machine's answer to a [`Look`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Seen {
    Workspace(WorkspaceView),
    Folder(FolderView),
    File(FileView),
    Transcript(TranscriptView),
    /// There is no such file or folder in the workspace.
    Missing,
    /// It could not be read; the words say why.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceKind {
    /// The task's own clone.
    Clone,
    /// A worktree of the project's folder.
    Worktree,
    /// The owner's folder itself, which Niuma never removes.
    Folder,
    /// A folder of the task's own without a repository.
    Files,
    /// None: not made yet, or removed.
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceView {
    pub kind: WorkspaceKind,
    /// Where it is on the machine, or would be.
    pub path: String,
    /// The bytes it takes on the disk; 0 for the owner's folder.
    #[serde(default)]
    pub size: u64,
    /// What differs from where the branch left the default one, committed or
    /// not; at most the first few hundred.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<ChangedFile>,
    /// Files with changes that are not committed.
    #[serde(default)]
    pub uncommitted: u32,
    /// Commits no remote has.
    #[serde(default)]
    pub unpushed: u32,
    /// When a closed task's workspace is removed; none while the task is open,
    /// and when something in it is nowhere else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_until: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    pub change: FileChange,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
    Added,
    Modified,
    Deleted,
}

/// A page of a task's transcript, oldest first, without the team's secrets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptView {
    pub entries: Vec<LiveEntry>,
    /// The `after` of the next page. Entries behind it may still change; they
    /// come again with the same id.
    #[serde(default)]
    pub next: Option<String>,
    /// Whether the next page has entries already.
    #[serde(default)]
    pub more: bool,
    #[serde(default)]
    pub running: bool,
}

/// What is in a folder: folders first, then by name. `.git` is left out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderView {
    pub entries: Vec<FolderEntry>,
    /// How many more there are than `entries` holds.
    #[serde(default)]
    pub more: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderEntry {
    pub name: String,
    #[serde(default)]
    pub folder: bool,
    #[serde(default)]
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileView {
    pub size: u64,
    /// None when it is not text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// `text` is only its start.
    #[serde(default)]
    pub cut: bool,
}
