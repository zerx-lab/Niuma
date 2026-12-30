use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::Priority;

/// A webhook request the Worker accepted. Its id is the sender's delivery id,
/// so a resent one is dropped.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Delivery {
    pub id: String,
    /// `github`, `forgejo`, or the id of a [`Hook`].
    pub source: String,
    /// GitHub's event and action (`issues.opened`); empty for a hook.
    #[serde(default)]
    pub event: String,
    #[serde(default)]
    pub repo: Option<String>,
    pub received: Timestamp,
    /// The hook as it was when the request came; none for a forge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook: Option<Hook>,
    pub payload: serde_json::Value,
}

/// How a delivery ended, from the primary with `POST /api/host/deliveries`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryOutcome {
    pub id: String,
    pub state: DeliveryState,
    /// Why it was skipped or failed, for the owner.
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    /// In the primary's inbox.
    Queued,
    /// It started or continued a task.
    Done,
    Skipped,
    Failed,
}

/// A delivery without its payload, for the list in the app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeliveryView {
    pub id: String,
    pub source: String,
    pub event: String,
    #[serde(default)]
    pub repo: Option<String>,
    pub received: Timestamp,
    pub state: DeliveryState,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
}

/// An address any service can post to: `/hook/<id>` with the token as a
/// bearer token or `?token=`. Each request becomes a task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hook {
    /// `[a-z0-9-]`, never `github` or `forgejo`.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub member: Option<String>,
    #[serde(default)]
    pub priority: Priority,
    /// What to do with a request. The payload follows it in the task.
    pub instructions: String,
    #[serde(default)]
    pub disabled: bool,
}

/// The answer of `POST /api/hooks`. The token shows only this once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookCreated {
    pub hook: Hook,
    pub url: String,
    pub token: String,
}
