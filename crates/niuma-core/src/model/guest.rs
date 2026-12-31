use serde::{Deserialize, Serialize};

use super::NewTask;

/// How a guest is named in [`HubEvent::from`](super::HubEvent::from), before
/// its name.
pub const GUEST_PREFIX: &str = "guest:";

/// What a guest, a tool of others the owner let in over `/mcp`, wants done.
/// The Worker has checked its scopes and projects. The primary answers with an
/// event whose `client_id` is [`GuestRequest::outcome`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuestRequest {
    pub id: String,
    pub guest: String,
    /// Its new tasks need no approval, and its words reopen finished ones.
    #[serde(default)]
    pub start: bool,
    #[serde(flatten)]
    pub act: GuestAct,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "act", rename_all = "snake_case")]
pub enum GuestAct {
    CreateTask(NewTask),
    MessageTask {
        task: String,
        text: String,
    },
    /// Only a task of its own.
    CancelTask {
        task: String,
    },
    AnswerDecision {
        card: String,
        answer: String,
    },
    /// A question the team's front answers without changing anything.
    Ask {
        text: String,
        #[serde(default)]
        task: Option<String>,
    },
}

impl GuestRequest {
    /// The `client_id` of the event that settles the request `id`.
    pub fn outcome(id: &str, ok: bool) -> String {
        let state = if ok { "done" } else { "failed" };
        format!("{GUEST_PREFIX}{id}:{state}")
    }
}
