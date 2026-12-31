use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// What a feed event is, which decides how the chat draws it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// A member says something.
    Notice,
    /// A finished run's summary.
    Result,
    /// A decision card (`D-…`) waits for an answer.
    Decision,
    /// A decision card that offers next work, several of which can be picked.
    Menu,
    /// A batch of proposed tasks (`P-…`) waits for approval.
    Proposals,
    /// An AI account has to log in.
    Login,
    /// What happened during the rest hours, in one message.
    Digest,
    /// The owner's own message.
    Owner,
    /// A quiet line from the hub.
    System,
}

impl EventKind {
    /// Whether the event waits for the owner's answer.
    pub const fn asks(self) -> bool {
        matches!(
            self,
            Self::Decision | Self::Menu | Self::Proposals | Self::Login
        )
    }
}

/// One entry of the chat feed. Never changed once posted; an answer or a
/// withdrawal is an event of its own with the same `ref`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HubEvent {
    pub id: String,
    /// The sender's own id, which makes a retried send idempotent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    pub ts: Timestamp,
    /// The member's id, `owner`, `hub` or `guest:<name>`.
    pub from: String,
    pub kind: EventKind,
    pub text: String,
    /// The task or card it is about.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// The project it belongs to; none is the general channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Part of a task's conversation, not of the project's channel.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub thread: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// The option the agent recommends, as it stands in `options`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    /// Paths under `/media/`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// Why the card `ref` no longer needs an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<String>,
    /// How the card `ref` was answered; a correction is a later event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered: Option<Answered>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answered {
    pub by: super::AnsweredBy,
    pub answer: String,
    /// Why the judge chose it; empty for the owner's answer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

/// One block of a running session, as the task page draws it. A later entry
/// with the same `id` replaces the earlier one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveEntry {
    pub id: String,
    pub ts: Timestamp,
    #[serde(flatten)]
    pub block: LiveBlock,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveBlock {
    /// What the daemon or the owner told the agent.
    Prompt {
        text: String,
    },
    Message {
        text: String,
    },
    Thought {
        text: String,
    },
    Tool {
        title: String,
        /// The ACP tool kind: `read`, `edit`, `execute`, `search`, …
        kind: String,
        status: ToolStatus,
        /// Its output or diff as text, shortened to 8 KB.
        #[serde(default)]
        output: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        locations: Vec<String>,
    },
    Plan {
        items: Vec<PlanItem>,
    },
    Notice {
        text: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Pending,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanItem {
    pub text: String,
    pub state: PlanState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanState {
    Todo,
    Active,
    Done,
}

/// What a machine sends while an owner watches a task. Relayed, never stored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiveFrame {
    pub task: String,
    pub host: String,
    /// The entries are the whole transcript, not an addition to it.
    #[serde(default)]
    pub reset: bool,
    pub entries: Vec<LiveEntry>,
}

/// A frame from the Worker to an owner's socket (`/api/stream`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum OwnerFrame {
    Event(HubEvent),
    Status(Box<super::Status>),
    Live(LiveFrame),
    /// `settings.json` changed; load it again.
    SettingsChanged,
    /// A webhook delivery arrived or was settled.
    Delivery(super::DeliveryView),
}

/// A frame from an owner's client to the Worker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientFrame {
    /// The tasks whose transcripts to stream from now on; none stops it.
    Watch { tasks: Vec<String> },
}

/// A frame from the Worker to a machine's socket (`/api/host/stream`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostFrame {
    /// The inbox has something; the primary fetches it.
    Inbox,
    /// Files changed; pull.
    Files,
    /// The tasks owners watch now.
    Watch { tasks: Vec<String> },
    /// An owner looks at the workspace of `task` on this machine. The answer
    /// goes to `POST /api/host/looks/<id>`.
    Look {
        id: String,
        task: String,
        look: super::Look,
    },
    /// An owner updates or restarts this machine's `niumad`. The answer goes
    /// the same way as that to a look.
    Command {
        id: String,
        command: super::HostCommand,
    },
}
