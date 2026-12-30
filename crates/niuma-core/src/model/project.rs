use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::RestSettings;

/// A group of work: its tasks, cards, routines, reports and chat channel.
/// Stored as `projects/<slug>.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// `[a-z0-9-]`, up to 40 characters. Never changes.
    pub slug: String,
    pub name: String,
    /// What it is for, one paragraph. Every run in the project reads it.
    #[serde(default)]
    pub goal: String,
    /// An index into the app's series colors, 0–5.
    #[serde(default)]
    pub color: u8,
    /// `owner/name`, lowercase. A repository belongs to at most one project.
    #[serde(default)]
    pub repos: Vec<String>,
    /// The folder of the project on each machine, by host name. Used when it
    /// has no repository, or in place of a fresh clone.
    #[serde(default)]
    pub folders: BTreeMap<String, String>,
    /// The member that takes its tasks when none is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member: Option<String>,
    /// The runtimes to use, in order, before the member's own.
    #[serde(default)]
    pub runtimes: Vec<String>,
    /// Commands that must succeed before a pull request opens.
    #[serde(default)]
    pub checks: Vec<String>,
    #[serde(default)]
    pub webhooks: WebhookPolicy,
    /// The project's own rest hours; none follows the owner's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest: Option<RestSettings>,
    /// Agents run at the same time in this project; none has no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<u32>,
    /// Its place in the sidebar, lowest first.
    #[serde(default)]
    pub order: i32,
    /// Hidden from the sidebar; nothing in it starts.
    #[serde(default)]
    pub archived: bool,
    pub created: Timestamp,
}

/// What the project's repositories may start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebhookPolicy {
    pub enabled: bool,
    /// New issues: classify, reproduce, then fix or answer.
    pub issues: bool,
    /// Pull requests opened or marked ready: review them.
    pub reviews: bool,
    /// Comments and reviews on work the team did: continue that task.
    pub follow_ups: bool,
    /// A failed workflow on the default branch: find the cause and fix it.
    pub ci: bool,
    /// Only issues and pull requests with one of these labels; empty is all.
    pub labels: Vec<String>,
    /// What an event of someone without write access may do.
    pub public: PublicPolicy,
}

impl Default for WebhookPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            issues: true,
            reviews: false,
            follow_ups: true,
            ci: true,
            labels: Vec::new(),
            public: PublicPolicy::Propose,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicPolicy {
    Ignore,
    /// Becomes a proposed task the owner approves with one tap, whatever the
    /// autonomy level.
    #[default]
    Propose,
    Run,
}
