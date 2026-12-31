use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// Everything the owner can change, stored as `settings.json`. A missing
/// field has its default.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub owner: Owner,
    pub autonomy: Autonomy,
    pub members: BTreeMap<String, MemberSettings>,
    /// The runtimes a member without its own order uses, first choice first.
    pub runtime_order: Vec<String>,
    /// Changes to the built-in runtimes and the owner's own, by id.
    pub runtimes: BTreeMap<String, RuntimeSettings>,
    pub accounts: Vec<Account>,
    pub brain: ModelChoice,
    pub judge: JudgeSettings,
    pub rest: RestSettings,
    pub idle: IdleSettings,
    pub routines: BTreeMap<String, Routine>,
    pub runs: RunSettings,
    pub resources: ResourceSettings,
    pub hosts: BTreeMap<String, HostSettings>,
    pub notify: NotifySettings,
    pub gates: GateSettings,
    pub mcp_servers: Vec<McpServer>,
}

impl Settings {
    /// The runtime of a member without its own: the first of the owner's
    /// order, or without one of `installed`, that is installed and not turned
    /// off.
    pub fn default_runtime<'a>(
        &'a self,
        installed: impl IntoIterator<Item = &'a str>,
    ) -> Option<&'a str> {
        let mut installed = installed
            .into_iter()
            .filter(|id| !self.runtimes.get(*id).is_some_and(|own| own.disabled));
        if self.runtime_order.is_empty() {
            return installed.next();
        }
        let installed: Vec<&str> = installed.collect();
        self.runtime_order
            .iter()
            .map(String::as_str)
            .find(|id| installed.contains(id))
    }

    /// The model and thinking level `member` asks of `runtime`; none leaves the
    /// runtime's default. A member's are meant for its first runtime, or for
    /// the default one when it has none: another would not know them.
    pub fn choice_for<'a>(
        &'a self,
        member: &str,
        runtime: &str,
        installed: impl IntoIterator<Item = &'a str>,
    ) -> (Option<&'a str>, Option<&'a str>) {
        let own = self.members.get(member);
        let first = own
            .and_then(|own| own.runtimes.first())
            .map(String::as_str)
            .or_else(|| self.default_runtime(installed));
        let own = own.filter(|_| first == Some(runtime));
        let model = own
            .and_then(|own| own.model.as_deref())
            .or_else(|| self.runtimes.get(runtime)?.model.as_deref());
        (model, own.and_then(|own| own.effort.as_deref()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Owner {
    pub name: String,
    pub github: String,
    pub language: Language,
    /// An IANA name. Rest hours and routines are in this zone on every
    /// machine.
    pub timezone: String,
}

impl Default for Owner {
    fn default() -> Self {
        Self {
            name: String::new(),
            github: String::new(),
            language: Language::Zh,
            timezone: "Asia/Shanghai".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[default]
    Zh,
    En,
}

impl Language {
    /// What a system that is set to `locale` starts in: Chinese for any
    /// Chinese one, else English.
    pub fn of_locale(locale: Option<&str>) -> Self {
        if locale.is_some_and(|tag| tag.starts_with("zh")) {
            Self::Zh
        } else {
            Self::En
        }
    }
}

/// How much the team decides without the owner. Only the owner changes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Autonomy {
    /// Work the owner did not ask for is approved in batches; the judge only
    /// answers in the shadow.
    #[default]
    Onboarding,
    /// The judge settles what precedents settle.
    Assisted,
    Autonomous,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemberSettings {
    pub runtimes: Vec<String>,
    pub model: Option<String>,
    /// How hard it thinks, as its runtime names the level.
    pub effort: Option<String>,
    pub autonomy: Option<Autonomy>,
    pub disabled: bool,
}

/// A CLI that speaks the Agent Client Protocol.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeSettings {
    pub name: Option<String>,
    pub disabled: bool,
    /// Program and arguments; none keeps the built-in launch.
    pub command: Option<Vec<String>>,
    /// Values may name a secret: `${NAME}`.
    pub env: BTreeMap<String, String>,
    pub model: Option<String>,
    /// Values for the config options the agent offers, by their id.
    pub options: BTreeMap<String, String>,
    pub protocol: ProtocolChoice,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolChoice {
    /// Offer v2; an agent that answers v1 or refuses is started again with v1.
    #[default]
    Auto,
    V1,
    V2,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// `[a-z0-9-]`; also the name of its config folder.
    pub id: String,
    pub runtime: String,
    #[serde(default)]
    pub label: String,
    /// Higher is used first.
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub disabled: bool,
    /// Values may name a secret: `${NAME}`.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// None takes the default runtime, its default model and thinking level.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelChoice {
    pub runtime: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JudgeSettings {
    pub enabled: bool,
    #[serde(flatten)]
    pub model: ModelChoice,
}

impl Default for JudgeSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            model: ModelChoice::default(),
        }
    }
}

/// When the team rests: nothing new starts, notifications are held, and one
/// digest tells what happened when it ends. Runs under way finish their turn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RestSettings {
    pub enabled: bool,
    pub windows: Vec<RestWindow>,
    pub except: RestExceptions,
    /// The owner's switch for now, which beats the windows until it ends.
    pub manual: Option<RestOverride>,
}

impl Default for RestSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            windows: vec![RestWindow {
                days: Vec::new(),
                start: "23:00".to_owned(),
                end: "09:00".to_owned(),
            }],
            except: RestExceptions::default(),
            manual: None,
        }
    }
}

/// `start` is inside, `end` is not. An `end` at or before `start` is on the
/// next day, and `days` names the day it starts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestWindow {
    /// ISO weekdays, 1 is Monday; empty is every day.
    #[serde(default)]
    pub days: Vec<u8>,
    /// `HH:MM`.
    pub start: String,
    pub end: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RestExceptions {
    /// Tasks the owner created with priority `urgent`.
    pub owner_urgent: bool,
    /// The chat answers and creates tasks, which wait.
    pub chat: bool,
    /// Webhook tasks with priority `urgent`.
    pub webhook_urgent: bool,
}

impl Default for RestExceptions {
    fn default() -> Self {
        Self {
            owner_urgent: true,
            chat: true,
            webhook_urgent: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestOverride {
    pub mode: RestMode,
    pub until: Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestMode {
    Rest,
    Work,
}

/// What the team does when the queue is empty.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IdleSettings {
    pub mode: IdleMode,
    pub after_minutes: u32,
    /// Before an unanswered menu is offered again.
    pub cooldown_minutes: u32,
    /// The projects work is looked for in, by slug; empty is every active one.
    pub projects: Vec<String>,
}

impl Default for IdleSettings {
    fn default() -> Self {
        Self {
            mode: IdleMode::Menu,
            after_minutes: 20,
            cooldown_minutes: 180,
            projects: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdleMode {
    Off,
    /// Offer the owner a numbered menu of next work.
    #[default]
    Menu,
    /// Start one to four tasks towards the projects' goals.
    Explore,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Routine {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// `15m`, `2h`, `hourly`, `daily 09:00`, `weekdays 09:00` or
    /// `weekly MON 09:00`.
    pub every: String,
    pub member: String,
    /// Not used by a flow, whose stages have their own.
    #[serde(default)]
    pub prompt: String,
    /// The folder under `flows/` whose script finds the work: each item it
    /// lists becomes a task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow: Option<String>,
    /// The owner approved it once for all: its tasks start at every autonomy
    /// level.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
    #[serde(default)]
    pub disabled: bool,
    /// Only observes, so it runs without approval at every autonomy level.
    #[serde(default)]
    pub readonly: bool,
    #[serde(default)]
    pub heavy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunSettings {
    pub timeout_minutes: u32,
    /// Kept at the end of a long run to save its state for the next one.
    pub checkpoint_minutes: u32,
    /// No update from the agent for this long ends the run.
    pub stall_minutes: u32,
    pub max_attempts: u32,
    pub max_followup_depth: u32,
    /// Prompts to a session that ended its turn without a result.
    pub reminders: u32,
}

impl Default for RunSettings {
    fn default() -> Self {
        Self {
            timeout_minutes: 90,
            checkpoint_minutes: 10,
            stall_minutes: 20,
            max_attempts: 3,
            max_followup_depth: 4,
            reminders: 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceSettings {
    pub disk_min_gb: f64,
    pub disk_hard_min_gb: f64,
    pub mem_min_pct: f64,
    pub mem_low_pct: f64,
    pub mem_per_agent_gb: f64,
    pub load_mid: f64,
    pub load_high: f64,
    pub heavy_max_load: f64,
    /// Agents at most while the owner uses the machine; none is half the
    /// cores within memory.
    pub owner_parallel: Option<u32>,
}

impl Default for ResourceSettings {
    fn default() -> Self {
        Self {
            disk_min_gb: 30.0,
            disk_hard_min_gb: 5.0,
            mem_min_pct: 10.0,
            mem_low_pct: 20.0,
            mem_per_agent_gb: 6.0,
            load_mid: 0.7,
            load_high: 0.9,
            heavy_max_load: 0.5,
            owner_parallel: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostSettings {
    /// None is a third of the cores within memory; 0 starts nothing.
    pub max_parallel: Option<u32>,
    /// Machines with a higher value take tasks first.
    pub priority: i32,
    pub tags: Vec<String>,
    /// The letter in the ids this machine gives (`T-M0001`), unique among
    /// the machines; the primary has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_tag: Option<char>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifySettings {
    pub decisions: bool,
    pub results: bool,
    pub logins: bool,
}

impl Default for NotifySettings {
    fn default() -> Self {
        Self {
            decisions: true,
            results: true,
            logins: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GateSettings {
    /// More commands to refuse, such as `kubectl delete`. An answer of the
    /// owner does not unlock these.
    pub extra: Vec<String>,
}

/// An MCP server every run gets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServer {
    pub name: String,
    #[serde(default)]
    pub disabled: bool,
    #[serde(flatten)]
    pub transport: McpTransport,
}

/// Values of `env` and `headers` may name a secret: `${NAME}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransport {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}
