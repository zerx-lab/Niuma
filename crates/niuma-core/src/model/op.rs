use serde::{Deserialize, Serialize};

use super::{Delivery, GuestRequest, HubEvent, Priority};

/// What the owner does to the team's work with `POST /api/act`. The Worker
/// queues it and the primary applies it, so it also works while the primary
/// is offline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    CreateTask(NewTask),
    /// More words on a task: it continues in its session, reopened if closed.
    AmendTask {
        id: String,
        text: String,
    },
    CancelTask {
        id: String,
        /// Close it as done, not as cancelled.
        #[serde(default)]
        done: bool,
    },
    RetryTask {
        id: String,
    },
    /// Queues a proposed task without waiting for its card.
    ApproveTask {
        id: String,
    },
    SetPriority {
        id: String,
        priority: Priority,
    },
    /// Moves a task and its subtasks to a project, or out of every project.
    MoveTask {
        id: String,
        project: Option<String>,
    },
    Reassign {
        id: String,
        #[serde(default)]
        member: Option<String>,
        /// A host's name, or `any`.
        #[serde(default)]
        host: Option<String>,
        #[serde(default)]
        runtime: Option<String>,
        /// A model of `runtime`; a new runtime without one takes its default.
        #[serde(default)]
        model: Option<String>,
        /// A thinking level of `runtime`, likewise.
        #[serde(default)]
        effort: Option<String>,
    },
    /// `answer` is an option, several numbers (`1,3`), `all`, `none` or words.
    AnswerDecision {
        id: String,
        answer: String,
    },
    IgnoreDecision {
        id: String,
    },
    Remember {
        file: String,
        text: String,
    },
    /// Replaces the entry with `matching` in it, or deletes it without `text`.
    EditMemory {
        file: String,
        matching: String,
        #[serde(default)]
        text: Option<String>,
    },
    /// Writes `agents/<id>/profile.md`, adding the member when it is new.
    /// `profile` is the role's instructions, without front matter.
    SaveMember {
        id: String,
        name: String,
        about: String,
        profile: String,
    },
    RunRoutine {
        name: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewTask {
    pub title: String,
    pub details: String,
    pub project: Option<String>,
    pub repo: Option<String>,
    pub member: Option<String>,
    pub runtime: Option<String>,
    pub priority: Priority,
    pub follows: Option<String>,
    pub attachments: Vec<String>,
}

/// The body of `POST /api/messages`; the answer is the posted [`HubEvent`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewMessage {
    pub text: String,
    pub client_id: Option<String>,
    /// A task or a card.
    pub reply_to: Option<String>,
    pub project: Option<String>,
    pub thread: bool,
    pub attachments: Vec<String>,
}

/// What waits in the Worker for the primary, in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InboxItem {
    pub seq: u64,
    #[serde(flatten)]
    pub what: InboxKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum InboxKind {
    Message(HubEvent),
    Op(Op),
    Delivery(Delivery),
    Guest(GuestRequest),
}
