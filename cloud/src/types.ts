// The wire types of `crates/niuma-core/src/model`, with the same JSON; change both together.
// A field with `?` is left out when empty (`skip_serializing_if`), one with `| null` is always written.

/** RFC 3339, as jiff writes it. */
export type Timestamp = string;

// event.rs

export const EVENT_KINDS = [
  "notice",
  "result",
  "decision",
  "menu",
  "proposals",
  "login",
  "digest",
  "owner",
  "system",
] as const;
export type EventKind = (typeof EVENT_KINDS)[number];

export interface HubEvent {
  id: string;
  client_id?: string;
  ts: Timestamp;
  from: string;
  kind: EventKind;
  text: string;
  ref?: string;
  project?: string;
  thread?: boolean;
  options?: string[];
  recommendation?: string;
  attachments?: string[];
  withdrawn?: string;
  answered?: Answered;
}

export const ANSWERED_BY = ["owner", "judge", "guest", "system"] as const;

export interface Answered {
  by: (typeof ANSWERED_BY)[number];
  answer: string;
  reason?: string;
}

export type LiveEntry = { id: string; ts: Timestamp } & LiveBlock;

export type LiveBlock =
  | { type: "prompt"; text: string }
  | { type: "message"; text: string }
  | { type: "thought"; text: string }
  | { type: "tool"; title: string; kind: string; status: ToolStatus; output: string; locations?: string[] }
  | { type: "plan"; items: PlanItem[] }
  | { type: "notice"; text: string };

export type ToolStatus = "pending" | "running" | "done" | "failed" | "cancelled";

export interface PlanItem {
  text: string;
  state: PlanState;
}

export type PlanState = "todo" | "active" | "done";

export interface LiveFrame {
  task: string;
  host: string;
  reset: boolean;
  entries: LiveEntry[];
}

export type OwnerFrame =
  | { type: "event"; data: HubEvent }
  | { type: "status"; data: Status }
  | { type: "live"; data: LiveFrame }
  | { type: "settings_changed" }
  | { type: "delivery"; data: DeliveryView };

export type ClientFrame = { type: "watch"; tasks: string[] };

export type HostFrame =
  | { type: "inbox" }
  | { type: "files" }
  | { type: "watch"; tasks: string[] }
  | { type: "look"; id: string; task: string; look: Look }
  | { type: "command"; id: string; command: HostCommand };

// workspace.rs; a machine's answer, `Seen`, passes through unread

export type Look =
  | { type: "workspace" }
  | { type: "folder"; path: string }
  | { type: "file"; path: string }
  | { type: "transcript"; after: string | null; limit: number; detail: boolean };

// op.rs

export type Op =
  | ({ op: "create_task" } & NewTask)
  | { op: "amend_task"; id: string; text: string }
  | { op: "cancel_task"; id: string; done: boolean }
  | { op: "retry_task"; id: string }
  | { op: "approve_task"; id: string }
  | { op: "set_priority"; id: string; priority: Priority }
  | { op: "move_task"; id: string; project: string | null }
  | {
      op: "reassign";
      id: string;
      member: string | null;
      host: string | null;
      runtime: string | null;
      model: string | null;
      effort: string | null;
    }
  | { op: "answer_decision"; id: string; answer: string }
  | { op: "ignore_decision"; id: string }
  | { op: "remember"; file: string; text: string }
  | { op: "edit_memory"; file: string; matching: string; text: string | null }
  | { op: "save_member"; id: string; name: string; about: string; profile: string }
  | { op: "run_routine"; name: string };

export interface NewTask {
  title: string;
  details: string;
  project: string | null;
  repo: string | null;
  member: string | null;
  runtime: string | null;
  priority: Priority;
  follows: string | null;
  attachments: string[];
}

export interface NewMessage {
  text: string;
  client_id: string | null;
  reply_to: string | null;
  project: string | null;
  thread: boolean;
  attachments: string[];
}

export type InboxItem = { seq: number } & InboxKind;

export type InboxKind =
  | { type: "message"; data: HubEvent }
  | { type: "op"; data: Op }
  | { type: "delivery"; data: Delivery }
  | { type: "guest"; data: GuestRequest };

// guest.rs

/** What a guest wants done; the primary answers with an event whose `client_id` is `guest:<id>:done` or `:failed`. */
export type GuestRequest = { id: string; guest: string; start: boolean } & GuestAct;

export type GuestAct =
  | ({ act: "create_task" } & NewTask)
  | { act: "message_task"; task: string; text: string }
  | { act: "cancel_task"; task: string }
  | { act: "answer_decision"; card: string; answer: string }
  | { act: "ask"; text: string; task: string | null };

// project.rs

export interface Project {
  slug: string;
  name: string;
  goal: string;
  color: number;
  repos: string[];
  folders: Record<string, string>;
  member?: string;
  runtimes: string[];
  checks: string[];
  webhooks: WebhookPolicy;
  rest?: RestSettings;
  max_parallel?: number;
  order: number;
  archived: boolean;
  created: Timestamp;
}

export interface WebhookPolicy {
  enabled: boolean;
  issues: boolean;
  reviews: boolean;
  follow_ups: boolean;
  ci: boolean;
  labels: string[];
  public: PublicPolicy;
}

export type PublicPolicy = "ignore" | "propose" | "run";

// settings.rs

export interface Settings {
  owner: Owner;
  autonomy: Autonomy;
  members: Record<string, MemberSettings>;
  runtime_order: string[];
  runtimes: Record<string, RuntimeSettings>;
  accounts: Account[];
  brain: ModelChoice;
  judge: JudgeSettings;
  rest: RestSettings;
  idle: IdleSettings;
  routines: Record<string, Routine>;
  runs: RunSettings;
  resources: ResourceSettings;
  hosts: Record<string, HostSettings>;
  notify: NotifySettings;
  gates: GateSettings;
  mcp_servers: McpServer[];
}

export interface Owner {
  name: string;
  github: string;
  language: Language;
  timezone: string;
}

export type Language = "zh" | "en";

export type Autonomy = "onboarding" | "assisted" | "autonomous";

export interface MemberSettings {
  runtimes: string[];
  model: string | null;
  effort: string | null;
  autonomy: Autonomy | null;
  disabled: boolean;
}

export interface RuntimeSettings {
  name: string | null;
  disabled: boolean;
  command: string[] | null;
  env: Record<string, string>;
  model: string | null;
  options: Record<string, string>;
  protocol: ProtocolChoice;
}

export type ProtocolChoice = "auto" | "v1" | "v2";

export interface Account {
  id: string;
  runtime: string;
  label: string;
  priority: number;
  disabled: boolean;
  env: Record<string, string>;
}

export interface ModelChoice {
  runtime: string | null;
  model: string | null;
  effort: string | null;
}

export type JudgeSettings = { enabled: boolean } & ModelChoice;

export interface RestSettings {
  enabled: boolean;
  windows: RestWindow[];
  except: RestExceptions;
  manual: RestOverride | null;
}

export interface RestWindow {
  days: number[];
  start: string;
  end: string;
}

export interface RestExceptions {
  owner_urgent: boolean;
  chat: boolean;
  webhook_urgent: boolean;
}

export interface RestOverride {
  mode: RestMode;
  until: Timestamp;
}

export type RestMode = "rest" | "work";

export interface IdleSettings {
  mode: IdleMode;
  after_minutes: number;
  cooldown_minutes: number;
  projects: string[];
}

export type IdleMode = "off" | "menu" | "explore";

export interface Routine {
  project?: string;
  every: string;
  member: string;
  prompt: string;
  flow?: string;
  auto?: boolean;
  disabled: boolean;
  readonly: boolean;
  heavy: boolean;
}

export interface RunSettings {
  timeout_minutes: number;
  checkpoint_minutes: number;
  stall_minutes: number;
  max_attempts: number;
  max_followup_depth: number;
  reminders: number;
}

export interface ResourceSettings {
  disk_min_gb: number;
  disk_hard_min_gb: number;
  mem_min_pct: number;
  mem_low_pct: number;
  mem_per_agent_gb: number;
  load_mid: number;
  load_high: number;
  heavy_max_load: number;
  owner_parallel: number | null;
}

export interface HostSettings {
  max_parallel: number | null;
  priority: number;
  tags: string[];
  id_tag?: string;
}

export interface NotifySettings {
  decisions: boolean;
  results: boolean;
  logins: boolean;
}

export interface GateSettings {
  extra: string[];
}

export type McpServer = { name: string; disabled: boolean } & McpTransport;

export type McpTransport =
  | { type: "stdio"; command: string; args: string[]; env: Record<string, string> }
  | { type: "http"; url: string; headers: Record<string, string> };

// status.rs

export interface Status {
  tasks: TaskView[];
  decisions: DecisionView[];
  hosts: HostView[];
  members: MemberView[];
  runtimes: RuntimeView[];
  rest: RestState;
  project_rest: Record<string, RestState>;
}

export interface TaskView {
  id: string;
  title: string;
  state: TaskState;
  project: string | null;
  member: string;
  source: Source;
  priority: Priority;
  repo: string | null;
  thread_key: string | null;
  branch?: string;
  host: string | null;
  runtime: string | null;
  model: string | null;
  effort: string | null;
  decision: string | null;
  parent: string | null;
  summary: string | null;
  wait: Wait | null;
  hold: Hold | null;
  activity: Activity | null;
  created: Timestamp;
  updated: Timestamp;
  started: Timestamp | null;
  finished: Timestamp | null;
}

export type Hold =
  | { reason: "rest"; until: Timestamp }
  | { reason: "no_host"; needs: string[] }
  | { reason: "no_account"; until: Timestamp | null }
  | { reason: "retry"; until: Timestamp }
  | { reason: "archived" }
  | { reason: "planning" };

export interface Activity {
  at: Timestamp;
  step: string;
  steps: number;
  plan?: PlanItem[];
}

export type TaskDetail = TaskView & {
  body: string;
  events: HubEvent[];
  children: TaskView[];
};

export interface DecisionView {
  id: string;
  kind: DecisionKind;
  project: string | null;
  task: string | null;
  member: string;
  question: string;
  body: string;
  options: string[];
  recommendation: string | null;
  attachments: string[];
  created: Timestamp;
}

export type Upkeep =
  | { state: "ready" }
  | { state: "updating" }
  | { state: "restarting" }
  | { state: "failed"; message: string }
  | { state: "deploying" }
  | { state: "deploy_failed"; message: string };

/** A machine's answer, `Commanded`, passes through unread. */
export type HostCommand = "update" | "restart";

export interface HostView {
  name: string;
  primary: boolean;
  seen: Timestamp;
  os: string;
  arch: string;
  version: string;
  upkeep?: Upkeep;
  caps: string[];
  load: HostLoad;
  running: string[];
  max_parallel: number;
  accounts: AccountView[];
  runtimes: string[];
  activity: Record<string, Activity>;
}

export interface HostLoad {
  cores: number;
  cpu: number;
  mem_free_pct: number;
  disk_free_gb: number;
  owner_active: boolean;
}

export interface AccountView {
  id: string;
  runtime: string;
  label: string;
  state: AccountState;
  until: Timestamp | null;
}

export type AccountState = "ok" | "cooldown" | "needs_login" | "off";

export interface MemberView {
  id: string;
  name: string;
  about: string;
  runtimes: string[];
  model: string | null;
  autonomy: Autonomy;
}

export interface RuntimeView {
  id: string;
  name: string;
  hosts: string[];
  protocol: number | null;
  version: string | null;
  models: [string, string][];
  efforts: [string, string][];
  model: string | null;
  effort: string | null;
  custom: boolean;
}

export interface RestState {
  resting: boolean;
  until: Timestamp | null;
  manual: boolean;
}

// task.rs

export const TASK_STATES = [
  "proposed",
  "inbox",
  "active",
  "waiting",
  "blocked",
  "done",
  "failed",
  "rejected",
] as const;
export type TaskState = (typeof TASK_STATES)[number];

/** The states where nothing more happens unless someone asks for it. */
export const CLOSED_STATES: readonly TaskState[] = ["done", "failed", "rejected"];

export const PRIORITIES = ["urgent", "high", "normal", "low"] as const;
export type Priority = (typeof PRIORITIES)[number];

/** `owner`, `idle`, `system`, `routine:<name>`, `followup:<task>` or `webhook:<kind>`. */
export type Source = string;

export type Trust = "owner" | "member" | "public";

export interface SessionRef {
  runtime: string;
  id: string;
  host: string;
  cwd: string;
}

/** Fields this version does not know are kept, as `extra` does in Rust. */
export interface TaskMeta {
  id: string;
  title: string;
  project?: string;
  member: string;
  source: Source;
  trust: Trust;
  priority: Priority;
  created: Timestamp;
  updated: Timestamp;
  repo?: string;
  thread_key?: string;
  branch?: string;
  runtime?: string;
  host?: string;
  requires?: string[];
  heavy?: boolean;
  depth?: number;
  parent?: string;
  children?: string[];
  follows?: string;
  decision?: string;
  gate_override?: string;
  claimed_by?: string;
  started?: Timestamp;
  finished?: Timestamp;
  not_before?: Timestamp;
  wait?: Wait;
  attempt?: number;
  stalls?: number;
  wakes?: number;
  session?: SessionRef;
  model?: string;
  account?: string;
  summary?: string;
  [extra: string]: unknown;
}

export interface Wait {
  reason: WaitReason;
  on: string;
  until?: Timestamp;
  check?: string;
}

export type WaitReason = "time" | "ci" | "person" | "tasks";

export type Task = { state: TaskState; body: string } & TaskMeta;

export type RunStatus = "done" | "needs_decision" | "failed" | "delegated" | "waiting";

export interface RunResult {
  status: RunStatus;
  summary: string;
  question?: string;
  options?: string[];
  recommendation?: string;
  wait?: Wait;
  followups?: Followup[];
  lessons?: string[];
  attachments?: string[];
}

export interface Followup {
  title: string;
  body: string;
  member?: string;
  priority: Priority;
  requires?: string[];
}

export interface DecisionMeta {
  id: string;
  kind: DecisionKind;
  tasks: string[];
  project?: string;
  member: string;
  created: Timestamp;
  question: string;
  options?: string[];
  recommendation?: string;
  attachments?: string[];
  held?: boolean;
  shadow?: Verdict;
  answer?: string;
  answered_by?: AnsweredBy;
  answered?: Timestamp;
  agreed?: boolean;
}

export type DecisionKind = "decision" | "menu" | "proposals";

export type AnsweredBy = "owner" | "judge" | "system";

export interface Verdict {
  ruling: Ruling;
  answer: string;
  reason: string;
  cite: string;
}

export type Ruling = "decided" | "sent_back" | "hold";

// webhook.rs

export interface Delivery {
  id: string;
  /** `github`, `forgejo`, or the id of a hook. */
  source: string;
  event: string;
  repo: string | null;
  received: Timestamp;
  /** The hook as it was when the request came; none for a forge. */
  hook?: Hook;
  payload: unknown;
}

export interface DeliveryOutcome {
  id: string;
  state: DeliveryState;
  reason: string | null;
  task: string | null;
}

export type DeliveryState = "queued" | "done" | "skipped" | "failed";

export interface DeliveryView {
  id: string;
  source: string;
  event: string;
  repo: string | null;
  received: Timestamp;
  state: DeliveryState;
  reason: string | null;
  task: string | null;
}

export interface Hook {
  id: string;
  name: string;
  project: string | null;
  member: string | null;
  priority: Priority;
  instructions: string;
  disabled: boolean;
}

export interface HookCreated {
  hook: Hook;
  url: string;
  token: string;
}
