use std::{collections::BTreeMap, fmt, str::FromStr};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// Where a task is. It is the folder of its file: `tasks/<state>/<id>.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// Waits for the owner's approval in a `P-…` card.
    Proposed,
    /// Ready to be claimed by a machine.
    Inbox,
    /// Claimed and running.
    Active,
    /// Waits for a time, an event or its subtasks.
    Waiting,
    /// Waits for the owner's answer to a `D-…` card.
    Blocked,
    Done,
    Failed,
    /// Cancelled or not approved.
    Rejected,
}

impl TaskState {
    pub const ALL: [Self; 8] = [
        Self::Proposed,
        Self::Inbox,
        Self::Active,
        Self::Waiting,
        Self::Blocked,
        Self::Done,
        Self::Failed,
        Self::Rejected,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Inbox => "inbox",
            Self::Active => "active",
            Self::Waiting => "waiting",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Rejected => "rejected",
        }
    }

    /// Whether nothing more happens unless someone asks for it.
    pub const fn closed(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Rejected)
    }
}

impl fmt::Display for TaskState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Urgent,
    High,
    #[default]
    Normal,
    Low,
}

impl Priority {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Urgent => "urgent",
            Self::High => "high",
            Self::Normal => "normal",
            Self::Low => "low",
        }
    }
}

impl FromStr for Priority {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        match text {
            "urgent" => Ok(Self::Urgent),
            "high" => Ok(Self::High),
            "normal" => Ok(Self::Normal),
            "low" => Ok(Self::Low),
            _ => Err(format!("unknown priority `{text}`")),
        }
    }
}

/// Who asked for a task. It decides whether the owner has to approve it and
/// whether it may start during the rest hours.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Owner,
    Routine(String),
    /// A follow-up another task asked for.
    Followup(String),
    /// Work the team looked for because the queue was empty.
    Idle,
    /// A webhook delivery, by the kind of its source (`github`, a hook's id).
    Webhook(String),
    /// A guest, by its name.
    Guest(String),
    System,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Owner => f.write_str("owner"),
            Self::Routine(name) => write!(f, "routine:{name}"),
            Self::Followup(task) => write!(f, "followup:{task}"),
            Self::Idle => f.write_str("idle"),
            Self::Webhook(kind) => write!(f, "webhook:{kind}"),
            Self::Guest(name) => write!(f, "guest:{name}"),
            Self::System => f.write_str("system"),
        }
    }
}

impl FromStr for Source {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        Ok(match text.split_once(':') {
            None if text == "owner" => Self::Owner,
            None if text == "idle" => Self::Idle,
            None if text == "system" => Self::System,
            Some(("routine", name)) => Self::Routine(name.to_owned()),
            Some(("followup", task)) => Self::Followup(task.to_owned()),
            Some(("webhook", kind)) => Self::Webhook(kind.to_owned()),
            Some(("guest", name)) => Self::Guest(name.to_owned()),
            _ => return Err(format!("unknown source `{text}`")),
        })
    }
}

impl Serialize for Source {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Source {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// How far the text a task was made from can be trusted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    #[default]
    Owner,
    /// Someone with write access to the repository.
    Member,
    /// Anyone. The run gets no `gh` writes except the audited tools.
    Public,
}

/// The ACP session a task can go on in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRef {
    pub runtime: String,
    pub id: String,
    /// The machine that has the session; a follow-up prefers it.
    pub host: String,
    pub cwd: String,
}

/// The front matter of a task file. The body holds the request and, below it,
/// one `## Run` section per run and one `## Decision` section per answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskMeta {
    pub id: String,
    pub title: String,
    /// The project's slug; none is the ungrouped work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub member: String,
    pub source: Source,
    #[serde(default)]
    pub trust: Trust,
    #[serde(default)]
    pub priority: Priority,
    pub created: Timestamp,
    pub updated: Timestamp,
    /// `owner/name` of the repository it works in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// The issue or pull request it follows, `owner/name#12`. One open task
    /// per key: later deliveries continue it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The runtime pinned on the task; none uses the member's order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Capabilities a machine must have. `a|b` is either.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub heavy: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub depth: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows: Option<String>,
    /// The open card, or the last one answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    /// The owner's answer that unlocks the approvable gates for the next run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<Timestamp>,
    /// Not claimed before this time: a retry's delay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<Wait>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub stalls: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub wakes: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionRef>,
    /// The model the owner picked for the task; none uses the member's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_pin: Option<String>,
    /// The thinking level the owner picked, likewise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_pin: Option<String>,
    /// The model of its last session, or the one picked since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How hard that session thought, as the runtime names the level, or the
    /// level picked since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Fields of a newer version, kept as they are.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

const fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// What a waiting task waits for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Wait {
    pub reason: WaitReason,
    /// In plain words, for the owner.
    pub on: String,
    /// When to look again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
    /// A read-only shell command; the task goes on once it succeeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    Time,
    Ci,
    Person,
    /// Its subtasks.
    Tasks,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub state: TaskState,
    #[serde(flatten)]
    pub meta: TaskMeta,
    #[serde(default)]
    pub body: String,
}

/// How a run ended, as the agent reports it with the `finish` tool (or, when
/// its CLI has no MCP, in a last fenced JSON block).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Done,
    NeedsDecision,
    Failed,
    /// `followups` are its subtasks; it goes on when they are done.
    Delegated,
    Waiting,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunResult {
    pub status: RunStatus,
    #[serde(default)]
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<Wait>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub followups: Vec<Followup>,
    /// What to remember for the next time, one line each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lessons: Vec<String>,
    /// Files in the workspace to show the owner.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Followup {
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// The slug of another project than the task's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member: Option<String>,
    #[serde(default)]
    pub priority: Priority,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
}

/// The front matter of `decisions/open/<id>.md` and `decisions/closed/<id>.md`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionMeta {
    pub id: String,
    pub kind: DecisionKind,
    /// The tasks that go on with the answer.
    #[serde(default)]
    pub tasks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub member: String,
    pub created: Timestamp,
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// Shown to the owner: the judge did not settle it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    /// What the judge would have answered, to measure how well it knows the
    /// owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<Verdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<AnsweredBy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered: Option<Timestamp>,
    /// Whether the judge's shadow answer was the owner's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agreed: Option<bool>,
    /// Fields of a newer version, kept as they are.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    Decision,
    Menu,
    Proposals,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnsweredBy {
    Owner,
    Judge,
    /// A guest, named in the card's `guest` field. It opens no gate and is no
    /// precedent.
    Guest,
    /// Ignored, superseded or withdrawn; `answer` says which.
    System,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub ruling: Ruling,
    #[serde(default)]
    pub answer: String,
    #[serde(default)]
    pub reason: String,
    /// The precedent or principle it rests on.
    #[serde(default)]
    pub cite: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ruling {
    /// A precedent or principle settles it.
    Decided,
    /// The agent can find the answer itself.
    SentBack,
    /// The owner has to decide.
    Hold,
}
