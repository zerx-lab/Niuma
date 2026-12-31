use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::{Autonomy, DecisionKind, PlanItem, Priority, Source, TaskState, Wait};

/// What the primary publishes for the app, whole, whenever it changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    /// Every open task and the last 30 closed ones, newest first.
    pub tasks: Vec<TaskView>,
    /// Open cards the owner has to answer, oldest first.
    pub decisions: Vec<DecisionView>,
    pub hosts: Vec<HostView>,
    pub members: Vec<MemberView>,
    pub runtimes: Vec<RuntimeView>,
    pub rest: RestState,
    /// The rest hours of projects that have their own.
    pub project_rest: BTreeMap<String, RestState>,
}

/// A task as the lists show it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskView {
    pub id: String,
    pub title: String,
    pub state: TaskState,
    #[serde(default)]
    pub project: Option<String>,
    pub member: String,
    pub source: Source,
    #[serde(default)]
    pub priority: Priority,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub thread_key: Option<String>,
    /// The git branch its work is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// How hard its last session thought, as the runtime names the level.
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub wait: Option<Wait>,
    /// Why a queued task does not start.
    #[serde(default)]
    pub hold: Option<Hold>,
    #[serde(default)]
    pub activity: Option<Activity>,
    pub created: Timestamp,
    pub updated: Timestamp,
    #[serde(default)]
    pub started: Option<Timestamp>,
    #[serde(default)]
    pub finished: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Hold {
    /// Until the rest hours end.
    Rest { until: Timestamp },
    /// No machine has these capabilities.
    NoHost { needs: Vec<String> },
    /// No account of its runtimes can be used before then.
    NoAccount { until: Option<Timestamp> },
    /// A failed run is tried again then.
    Retry { until: Timestamp },
    /// Its project is archived.
    Archived,
    /// The planner is choosing who does it.
    Planning,
}

/// What a running task does now.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    pub at: Timestamp,
    /// The latest tool call or sentence, one line.
    pub step: String,
    pub steps: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plan: Vec<PlanItem>,
}

/// A task with its history, from `GET /api/tasks/<id>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskDetail {
    #[serde(flatten)]
    pub task: TaskView,
    /// The Markdown body of the file.
    pub body: String,
    /// Its events and those of its cards, oldest first.
    pub events: Vec<super::HubEvent>,
    pub children: Vec<TaskView>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionView {
    pub id: String,
    pub kind: DecisionKind,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    pub member: String,
    pub question: String,
    /// The card's body: context, then what each option means.
    #[serde(default)]
    pub body: String,
    pub options: Vec<String>,
    #[serde(default)]
    pub recommendation: Option<String>,
    #[serde(default)]
    pub attachments: Vec<String>,
    pub created: Timestamp,
}

/// A machine, as it writes itself to `fleet/hosts/<name>.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostView {
    pub name: String,
    pub primary: bool,
    pub seen: Timestamp,
    pub os: String,
    pub arch: String,
    pub version: String,
    /// None on a machine whose `niumad` takes no [`HostCommand`] yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upkeep: Option<Upkeep>,
    pub caps: Vec<String>,
    pub load: HostLoad,
    /// Ids of the tasks it runs.
    pub running: Vec<String>,
    pub max_parallel: u32,
    pub accounts: Vec<AccountView>,
    /// Ids of the runtimes installed on it.
    pub runtimes: Vec<String>,
    #[serde(default)]
    pub activity: BTreeMap<String, Activity>,
}

/// Where a machine is with an update or a restart of its `niumad`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Upkeep {
    #[default]
    Ready,
    /// It downloads and checks the new version; tasks go on meanwhile.
    Updating,
    /// Its tasks go back to the queue with their sessions, then it starts anew.
    Restarting,
    /// The last update did not work, and the version from before runs on.
    Failed { message: String },
    /// The primary deploys the Worker its new version carries; tasks go on.
    Deploying,
    /// That did not work, and the Worker from before runs on.
    DeployFailed { message: String },
}

/// What an owner has a machine do to its own `niumad`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostCommand {
    /// Install the latest release, then restart.
    Update,
    Restart,
}

/// The body of `POST /api/hosts/command`: the Worker passes it to `host` and
/// its answer back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRequest {
    pub host: String,
    pub command: HostCommand,
}

/// A machine's answer to a [`HostCommand`], before it carries it out. How it
/// goes on is in [`HostView::upkeep`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Commanded {
    Accepted,
    /// It is still at an earlier one.
    Busy,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostLoad {
    pub cores: u32,
    /// Busy share of the CPU, 0–1.
    pub cpu: f64,
    pub mem_free_pct: f64,
    pub disk_free_gb: f64,
    pub owner_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountView {
    pub id: String,
    pub runtime: String,
    pub label: String,
    pub state: AccountState,
    #[serde(default)]
    pub until: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountState {
    Ok,
    /// Its limit was reached.
    Cooldown,
    NeedsLogin,
    Off,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberView {
    /// The folder's name in `agents/`.
    pub id: String,
    pub name: String,
    pub about: String,
    pub runtimes: Vec<String>,
    pub model: Option<String>,
    pub autonomy: Autonomy,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeView {
    pub id: String,
    pub name: String,
    /// Machines it is installed on.
    pub hosts: Vec<String>,
    /// The protocol version of its last session.
    #[serde(default)]
    pub protocol: Option<u16>,
    #[serde(default)]
    pub version: Option<String>,
    /// Models it offered in its last session: id and name.
    #[serde(default)]
    pub models: Vec<(String, String)>,
    /// Thinking levels it offered in its last session: id and name.
    #[serde(default)]
    pub efforts: Vec<(String, String)>,
    /// The model it starts with when none is asked for.
    #[serde(default)]
    pub model: Option<String>,
    /// The thinking level of its last new session.
    #[serde(default)]
    pub effort: Option<String>,
    pub custom: bool,
}

/// Whether the team rests now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RestState {
    pub resting: bool,
    /// When that changes next; none is never.
    pub until: Option<Timestamp>,
    /// The owner switched it by hand.
    pub manual: bool,
}
