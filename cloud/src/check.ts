// Reads untyped JSON into the wire types. What the daemon cannot deserialize must not reach its inbox: one bad item
// would hold up every item behind it.
import { bad } from "./http";
import {
  ANSWERED_BY,
  EVENT_KINDS,
  PRIORITIES,
  type HostCommand,
  type HubEvent,
  type Look,
  type NewMessage,
  type NewTask,
  type Op,
} from "./types";

export type Fields = Record<string, unknown>;

export const isObject = (value: unknown): value is Fields =>
  typeof value === "object" && value !== null && !Array.isArray(value);

export function object(value: unknown, what: string): Fields {
  if (!isObject(value)) throw bad(`${what} must be an object`);
  return value;
}

export function string(value: unknown, what: string): string {
  if (typeof value !== "string") throw bad(`${what} must be a string`);
  return value;
}

export function filled(value: unknown, what: string): string {
  const text = string(value, what);
  if (!text.trim()) throw bad(`${what} is empty`);
  return text;
}

/** Missing, `null` and `""` are all none. */
export function optional(value: unknown, what: string): string | null {
  return value === undefined || value === null || value === "" ? null : string(value, what);
}

export function look(value: unknown): Look {
  const { type, path } = object(value, "look");
  if (type === "workspace") return { type };
  // A transcript is read over `/mcp`; the app watches the task instead.
  if (type === "folder" || type === "file") return { type, path: string(path, "path") };
  throw bad("a look is at a workspace, a folder or a file");
}

export function hostCommand(value: unknown): HostCommand {
  if (value === "update" || value === "restart") return value;
  throw bad("a machine can be told to update or to restart");
}

export function flag(value: unknown, what: string, fallback = false): boolean {
  if (value === undefined || value === null) return fallback;
  if (typeof value !== "boolean") throw bad(`${what} must be true or false`);
  return value;
}

export function integer(value: unknown, what: string, fallback: number, min = 0, max = 0xffff_ffff): number {
  if (value === undefined || value === null) return fallback;
  if (typeof value !== "number" || !Number.isInteger(value) || value < min || value > max)
    throw bad(`${what} must be a whole number from ${min} to ${max}`);
  return value;
}

export function strings(value: unknown, what: string): string[] {
  if (value === undefined || value === null) return [];
  if (!Array.isArray(value) || value.some((item) => typeof item !== "string"))
    throw bad(`${what} must be a list of strings`);
  return value as string[];
}

export function oneOf<T extends string>(value: unknown, choices: readonly T[], what: string, fallback?: T): T {
  if ((value === undefined || value === null) && fallback !== undefined) return fallback;
  if (!choices.includes(value as T)) throw bad(`${what} must be one of ${choices.join(", ")}`);
  return value as T;
}

export const MAX_ATTACHMENTS = 10;

export function attachments(value: unknown): string[] {
  const list = strings(value, "attachments");
  if (list.length > MAX_ATTACHMENTS) throw bad(`at most ${MAX_ATTACHMENTS} attachments`);
  if (list.some((path) => !/^\/media\/[\w-][\w.-]*$/.test(path))) throw bad("an attachment is a path under /media/");
  return list;
}

export function newMessage(value: unknown): NewMessage {
  const o = object(value, "the message");
  const message: NewMessage = {
    text: o.text === undefined ? "" : string(o.text, "text"),
    client_id: optional(o.client_id, "client_id"),
    reply_to: optional(o.reply_to, "reply_to"),
    project: optional(o.project, "project"),
    thread: flag(o.thread, "thread"),
    attachments: attachments(o.attachments),
  };
  if (message.client_id !== null && message.client_id.length > 128) throw bad("client_id is too long");
  if (!message.text.trim() && !message.attachments.length) throw bad("the message is empty");
  return message;
}

function newTask(o: Fields): NewTask {
  const task: NewTask = {
    title: o.title === undefined ? "" : string(o.title, "title"),
    details: o.details === undefined ? "" : string(o.details, "details"),
    project: optional(o.project, "project"),
    repo: optional(o.repo, "repo"),
    member: optional(o.member, "member"),
    runtime: optional(o.runtime, "runtime"),
    priority: oneOf(o.priority, PRIORITIES, "priority", "normal"),
    follows: optional(o.follows, "follows"),
    attachments: attachments(o.attachments),
  };
  if (!task.title.trim() && !task.details.trim()) throw bad("a task needs a title or details");
  return task;
}

export function op(value: unknown): Op {
  const o = object(value, "the op");
  const id = () => filled(o.id, "id");
  switch (o.op) {
    case "create_task":
      return { op: "create_task", ...newTask(o) };
    case "amend_task":
      return { op: "amend_task", id: id(), text: filled(o.text, "text") };
    case "cancel_task":
      return { op: "cancel_task", id: id(), done: flag(o.done, "done") };
    case "retry_task":
      return { op: "retry_task", id: id() };
    case "approve_task":
      return { op: "approve_task", id: id() };
    case "set_priority":
      return { op: "set_priority", id: id(), priority: oneOf(o.priority, PRIORITIES, "priority") };
    case "move_task":
      return { op: "move_task", id: id(), project: optional(o.project, "project") };
    case "reassign":
      return {
        op: "reassign",
        id: id(),
        member: optional(o.member, "member"),
        host: optional(o.host, "host"),
        runtime: optional(o.runtime, "runtime"),
        model: optional(o.model, "model"),
        effort: optional(o.effort, "effort"),
      };
    case "answer_decision":
      return { op: "answer_decision", id: id(), answer: filled(o.answer, "answer") };
    case "ignore_decision":
      return { op: "ignore_decision", id: id() };
    case "remember":
      return { op: "remember", file: filled(o.file, "file"), text: filled(o.text, "text") };
    case "edit_memory":
      return {
        op: "edit_memory",
        file: filled(o.file, "file"),
        matching: filled(o.matching, "matching"),
        text: optional(o.text, "text"),
      };
    case "save_member": {
      const member = id();
      if (!/^[a-z0-9]+(-[a-z0-9]+)*$/.test(member)) throw bad("a member's id is lowercase letters, digits and dashes");
      return {
        op: "save_member",
        id: member,
        name: string(o.name, "name"),
        about: string(o.about, "about"),
        profile: string(o.profile, "profile"),
      };
    }
    case "run_routine":
      return { op: "run_routine", name: filled(o.name, "name") };
    default:
      throw bad("unknown op");
  }
}

/** An event a machine posts, with the fields this version knows. */
export function hubEvent(value: unknown): HubEvent {
  const o = object(value, "an event");
  const event: HubEvent = {
    id: filled(o.id, "id"),
    ts: filled(o.ts, "ts"),
    from: filled(o.from, "from"),
    kind: oneOf(o.kind, EVENT_KINDS, "kind"),
    text: string(o.text, "text"),
  };
  for (const key of ["client_id", "ref", "project", "recommendation", "withdrawn"] as const) {
    const text = optional(o[key], key);
    if (text !== null) event[key] = text;
  }
  if (flag(o.thread, "thread")) event.thread = true;
  for (const key of ["options", "attachments"] as const) {
    const list = strings(o[key], key);
    if (list.length) event[key] = list;
  }
  if (o.answered !== undefined && o.answered !== null) {
    const a = object(o.answered, "answered");
    event.answered = { by: oneOf(a.by, ANSWERED_BY, "answered.by"), answer: string(a.answer, "answered.answer") };
    const reason = optional(a.reason, "answered.reason");
    if (reason !== null) event.answered.reason = reason;
  }
  return event;
}
